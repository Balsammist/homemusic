"""«Моя волна» (MIXES.md 7): see app/mixes/wave.py."""

from __future__ import annotations

from typing import Annotated
from uuid import NAMESPACE_URL, uuid4, uuid5

from fastapi import APIRouter, Depends, HTTPException, Query, Response
from sqlalchemy import delete, select, text, update
from sqlalchemy.dialects.sqlite import insert
from sqlalchemy.ext.asyncio import AsyncSession

from app.api.schemas import (
    PlayEventsOut,
    WaveNextIn,
    WaveOffer,
    WaveOut,
    WavePresetId,
    WavePresetIn,
    WavePresetOut,
    WaveStartIn,
    WaveTrackOut,
)
from app.auth import current_user
from app.db import get_session, session_scope
from app.library.owned import annotate_tracks
from app.mixes import offer_store, presets, vocal, wave
from app.models import User, VocalLanguageOverride, WavePreset, utcnow

router = APIRouter(prefix="/api/wave", tags=["wave"])

LanguageRef = Annotated[str, Query(max_length=128, pattern=r"^(?:dz|hm|nd|mb):[^\s:]+$|^file:[^\s:]+:[^\s]+$")]
PresetRevisionQuery = Annotated[int, Query(ge=1, le=2147483647)]


@router.get("/presets", response_model=list[WavePresetOut])
async def list_presets(user: User = Depends(current_user),
                       s: AsyncSession = Depends(get_session, scope="function")):
    rows = (await s.scalars(select(WavePreset).where(WavePreset.user_id == user.id)
                            .order_by(WavePreset.name, WavePreset.id))).all()
    return [*presets.BUILTINS.values(), *(presets.from_row(row) for row in rows)]


@router.post("/presets", status_code=201, response_model=WavePresetOut)
async def create_preset(body: WavePresetIn, user: User = Depends(current_user),
                        s: AsyncSession = Depends(get_session, scope="function")):
    row = WavePreset(user_id=user.id, id=uuid4().hex, revision=1, name=body.name,
                     options=body.options.model_dump(mode="json"))
    s.add(row)
    return presets.from_row(row)


def preset_condition(user: User, preset_id: str, revision: int):
    return (WavePreset.user_id == user.id, WavePreset.id == preset_id, WavePreset.revision == revision)


async def preset_write_failed(s: AsyncSession, user_id: int, preset_id: str):
    if preset_id in presets.BUILTINS:
        raise HTTPException(403, "builtin_wave_preset")
    if await s.get(WavePreset, (user_id, preset_id)) is None:
        raise HTTPException(404, "wave_preset_not_found")
    raise HTTPException(409, "wave_preset_changed")


@router.put("/presets/{preset_id}", response_model=WavePresetOut)
async def update_preset(preset_id: WavePresetId, revision: PresetRevisionQuery, body: WavePresetIn,
                        user: User = Depends(current_user),
                        s: AsyncSession = Depends(get_session, scope="function")):
    row = (await s.execute(update(WavePreset).where(*preset_condition(user, preset_id, revision))
                           .values(revision=WavePreset.revision + 1, name=body.name,
                                   options=body.options.model_dump(mode="json")).returning(WavePreset))).scalar_one_or_none()
    if row is None:
        await preset_write_failed(s, user.id, preset_id)
    return presets.from_row(row)


@router.delete("/presets/{preset_id}", status_code=204)
async def delete_preset(preset_id: WavePresetId, revision: PresetRevisionQuery,
                        user: User = Depends(current_user),
                        s: AsyncSession = Depends(get_session, scope="function")):
    result = await s.execute(delete(WavePreset).where(*preset_condition(user, preset_id, revision)))
    if not result.rowcount:
        await preset_write_failed(s, user.id, preset_id)
    return Response(status_code=204)


@router.get("/vocal-language", response_model=vocal.VocalObservation)
async def get_vocal_language(ref: LanguageRef, user: User = Depends(current_user)):
    return (await vocal.observations(user.id, {ref})).get(ref, vocal.UNKNOWN)


@router.put("/vocal-language", response_model=vocal.VocalObservation)
async def put_vocal_language(ref: LanguageRef, body: vocal.VocalLabel, user: User = Depends(current_user),
                             s: AsyncSession = Depends(get_session, scope="function")):
    stmt = insert(VocalLanguageOverride).values(user_id=user.id, ref=ref, status=body.status,
                                                languages=body.vocal_languages, updated_at=utcnow())
    await s.execute(stmt.on_conflict_do_update(
        index_elements=[VocalLanguageOverride.user_id, VocalLanguageOverride.ref],
        set_={key: getattr(stmt.excluded, key) for key in ("status", "languages", "updated_at")},
    ))
    return vocal.manual_observation(body)


@router.delete("/vocal-language", status_code=204)
async def delete_vocal_language(ref: LanguageRef, user: User = Depends(current_user),
                                s: AsyncSession = Depends(get_session, scope="function")):
    await s.execute(delete(VocalLanguageOverride).where(
        VocalLanguageOverride.user_id == user.id, VocalLanguageOverride.ref == ref))
    return Response(status_code=204)


async def track_outs(s: AsyncSession, cands: list, user_id: int,
                     observations: dict[str, vocal.VocalObservation] | None = None, *,
                     strict_language: bool = False, lock_genre: bool = False) -> list[WaveTrackOut]:
    """The candidates as the API's tracks: the catalog record with the library state, the generator, the sound."""
    annotated = await annotate_tracks(s, [c.track for c in cands if c.track.source not in ("nd", "file")], user_id)
    by_ref = {t.ref: t for t in annotated}
    tracks: list[WaveTrackOut] = []
    for c in cands:
        base = by_ref.get(c.track.ref)
        d = base.model_dump() if base is not None else c.track.model_dump()
        if c.nd_song_id:
            d.update(owned=True, nd_song_id=c.nd_song_id, library_track_id=c.library_track_id or d.get("library_track_id"))
        elif (strict_language or lock_genre) and base is not None and base.owned:
            # The language was checked against the selected playback ref.
            d.update(owned=False, nd_song_id=None, library_track_id=None)
        g = wave.top_generator(c)
        label = observations.get(c.track.ref) if observations else None
        tracks.append(WaveTrackOut(**d, generator=g, generator_title=wave.generator_title(g), familiar=c.familiar,
                                   sim=c.sim, vocal_language=label,
                                   vocal_language_ref=wave.playback_ref(c) if strict_language else None,
                                   wave_playback_ref=wave.playback_ref(c) if strict_language or lock_genre else None))
    return tracks


async def wave_out(s: AsyncSession, b: wave.Batch, user_id: int) -> WaveOut:
    tracks = await track_outs(s, b.tracks, user_id, b.language_observations,
                              strict_language=b.language_policy is not None and b.language_policy.mode == "strict",
                              lock_genre=b.strict_genre or bool(b.mood))
    offer_id = f"{b.session_id}:{b.buffer_revision}"
    for track in tracks:
        features = b.features.get(track.ref, {})
        reasons = [track.generator_title]
        if features.get("language_match") == 1 and track.generator != wave.LANGUAGE_LIBRARY:
            reasons.append("Подходит по языку вокала")
        if b.mood:
            reasons.append("Подходит по настроению")
        if features.get("genre_match") == 1:
            reasons.append("Подходит по выбранному жанру")
        if (features.get("session_similarity") or 0.) > 0.35:
            reasons.append("Близко по звучанию к текущей сессии")
        track.offer = WaveOffer(request_id=b.request_id or offer_id, offer_id=offer_id,
                                item_id=uuid5(NAMESPACE_URL, f"{offer_id}:{track.ref}").hex,
                                session_id=b.session_id, preset_id=b.preset_id, preset_revision=b.preset_revision,
                                recommendation_source=track.generator, ranker_version=b.ranker_version,
                                model_version=b.taste_model, buffer_revision=b.buffer_revision, explanation=reasons)
    if tracks and b.taste_model == "v2":
        try:
            # Write from a fresh SQLite snapshot after the catalog reads. Background
            # language evidence can commit while this response is being assembled.
            async with session_scope() as offers:
                await offers.execute(text("BEGIN IMMEDIATE"))
                await offer_store.remember(offers, user_id=user_id, offer_id=offer_id, session_id=b.session_id,
                                           request_id=tracks[0].offer.request_id, policy_version=b.ranker_version,
                                           strict_filter=b.strict_genre or bool(b.mood) or bool(
                                               b.language_policy and b.language_policy.mode == "strict"),
                                           candidates=[
                                               offer_store.OfferCandidate(
                                                   item_id=track.offer.item_id, ref=track.ref, nd_song_id=track.nd_song_id,
                                                   artist_key=candidate.artist,
                                                   **(b.features.get(track.ref) or {"v2_score": candidate.score}),
                                               ) for track, candidate in zip(tracks, b.tracks, strict=True)
                                           ])
        except Exception:
            wave.log.exception("wave %s: offer features not recorded", b.session_id)
    recorded = None
    if b.recorded is not None:
        r = b.recorded
        recorded = PlayEventsOut(accepted=r.accepted, duplicates=r.duplicates, rejected=r.rejected)
    return WaveOut(session_id=b.session_id, title=b.title, mode=b.mode,  # type: ignore[arg-type]
                   seed=b.seed, tracks=tracks, pending=b.pending, recorded=recorded,
                   language_policy=b.language_policy, mood=b.mood, deficit=b.deficit,
                   buffer_revision=b.buffer_revision, preset_id=b.preset_id, preset_revision=b.preset_revision)


@router.post("/start", response_model=WaveOut)
async def start(body: WaveStartIn | None = None, user: User = Depends(current_user),
                s: AsyncSession = Depends(get_session, scope="function")):
    """A new wave with up to five tracks, optionally using a seed as a recommendation anchor."""
    body = body or WaveStartIn()
    request = body.model_dump(mode="json", exclude_none=True)
    if "seed_as_anchor" not in body.model_fields_set:
        request.pop("seed_as_anchor")
    options = body
    preset = None
    if body.preset_id is not None and body.origin != "search":
        preset = await presets.get(s, user.id, body.preset_id)
        if preset is None:
            raise HTTPException(404, "wave_preset_not_found")
        if body.preset_revision is not None and body.preset_revision != preset.revision:
            raise HTTPException(409, "wave_preset_changed")
        options = preset.options
    try:
        b = await wave.start(user, options.seed.model_dump(exclude_none=True) if options.seed else None, options.mode,
                             origin=body.origin, client=body.client, restart_of=body.restart_of,
                             request=request, language_policy=options.language_policy, mood=options.mood,
                             seed_as_anchor=options.seed_as_anchor, preset_id=preset.id if preset else None,
                             preset_revision=preset.revision if preset else None, tuning=options.tuning)
    except wave.WaveError as e:
        raise HTTPException(e.status, str(e)) from e
    return await wave_out(s, b, user.id)


@router.post("/{session_id}/next", response_model=WaveOut)
async def next_(session_id: str, body: WaveNextIn, user: User = Depends(current_user),
                s: AsyncSession = Depends(get_session, scope="function")):
    """The events since the last call; the next 5 tracks, picked again with them (they replace `queued`)."""
    try:
        b = await wave.next_batch(user, session_id, body.played, body.queued, append=body.append,
                                  buffer_revision=body.buffer_revision, request_id=body.request_id)
    except wave.WaveError as e:
        raise HTTPException(e.status, str(e)) from e
    return await wave_out(s, b, user.id)


@router.post("/{session_id}/retire", status_code=204)
async def retire(session_id: str, user: User = Depends(current_user)):
    try:
        await wave.retire(user, session_id)
    except wave.WaveError as e:
        raise HTTPException(e.status, str(e)) from e
    return Response(status_code=204)
