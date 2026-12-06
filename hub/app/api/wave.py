"""«Моя волна» (MIXES.md 7): see app/mixes/wave.py."""

from __future__ import annotations

from typing import Annotated

from fastapi import APIRouter, Depends, HTTPException, Query, Response
from sqlalchemy import delete
from sqlalchemy.dialects.sqlite import insert
from sqlalchemy.ext.asyncio import AsyncSession

from app.api.schemas import PlayEventsOut, WaveNextIn, WaveOut, WaveStartIn, WaveTrackOut
from app.auth import current_user
from app.db import get_session
from app.library.owned import annotate_tracks
from app.mixes import vocal, wave
from app.models import User, VocalLanguageOverride, utcnow

router = APIRouter(prefix="/api/wave", tags=["wave"])

LanguageRef = Annotated[str, Query(max_length=128, pattern=r"^(?:dz|hm|nd|mb):[^\s:]+$|^file:[^\s:]+:[^\s]+$")]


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
                     lock_playback: bool = False) -> list[WaveTrackOut]:
    """The candidates as the API's tracks: the catalog record with the library state, the generator, the sound."""
    annotated = await annotate_tracks(s, [c.track for c in cands if c.track.source not in ("nd", "file")], user_id)
    by_ref = {t.ref: t for t in annotated}
    tracks: list[WaveTrackOut] = []
    for c in cands:
        base = by_ref.get(c.track.ref)
        d = base.model_dump() if base is not None else c.track.model_dump()
        if c.nd_song_id:
            d.update(owned=True, nd_song_id=c.nd_song_id, library_track_id=c.library_track_id or d.get("library_track_id"))
        elif lock_playback and base is not None and base.owned:
            # The language was checked against the selected playback ref.
            d.update(owned=False, nd_song_id=None, library_track_id=None)
        g = wave.top_generator(c)
        label = observations.get(c.track.ref) if observations else None
        tracks.append(WaveTrackOut(**d, generator=g, generator_title=wave.generator_title(g), familiar=c.familiar,
                                   sim=c.sim, vocal_language=label,
                                   vocal_language_ref=wave.playback_ref(c) if lock_playback else None))
    return tracks


async def wave_out(s: AsyncSession, b: wave.Batch, user_id: int) -> WaveOut:
    tracks = await track_outs(s, b.tracks, user_id, b.language_observations,
                              lock_playback=b.language_policy is not None and b.language_policy.mode == "strict")
    recorded = None
    if b.recorded is not None:
        r = b.recorded
        recorded = PlayEventsOut(accepted=r.accepted, duplicates=r.duplicates, rejected=r.rejected)
    return WaveOut(session_id=b.session_id, title=b.title, mode=b.mode,  # type: ignore[arg-type]
                   seed=b.seed, tracks=tracks, pending=b.pending, recorded=recorded,
                   language_policy=b.language_policy, mood=b.mood, deficit=b.deficit)


@router.post("/start", response_model=WaveOut)
async def start(body: WaveStartIn | None = None, user: User = Depends(current_user),
                s: AsyncSession = Depends(get_session, scope="function")):
    """A new wave with up to five tracks, optionally using a seed as a recommendation anchor."""
    body = body or WaveStartIn()
    request = body.model_dump(mode="json", exclude_none=True)
    if "seed_as_anchor" not in body.model_fields_set:
        request.pop("seed_as_anchor")
    try:
        b = await wave.start(user, body.seed.model_dump(exclude_none=True) if body.seed else None, body.mode,
                             origin=body.origin, client=body.client, restart_of=body.restart_of,
                             request=request, language_policy=body.language_policy, mood=body.mood,
                             seed_as_anchor=body.seed_as_anchor)
    except wave.WaveError as e:
        raise HTTPException(e.status, str(e)) from e
    return await wave_out(s, b, user.id)


@router.post("/{session_id}/next", response_model=WaveOut)
async def next_(session_id: str, body: WaveNextIn, user: User = Depends(current_user),
                s: AsyncSession = Depends(get_session, scope="function")):
    """The events since the last call; the next 5 tracks, picked again with them (they replace `queued`)."""
    try:
        b = await wave.next_batch(user, session_id, body.played, body.queued, append=body.append)
    except wave.WaveError as e:
        raise HTTPException(e.status, str(e)) from e
    return await wave_out(s, b, user.id)
