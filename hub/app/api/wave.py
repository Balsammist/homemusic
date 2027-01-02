"""«Моя волна» (MIXES.md 7): see app/mixes/wave.py."""

from __future__ import annotations

from typing import Annotated
from uuid import uuid4

from fastapi import APIRouter, Depends, HTTPException, Query, Response
from sqlalchemy.ext.asyncio import AsyncSession

from app.api import wave_response
from app.api.schemas import PlayEventsOut as PlayEventsOut
from app.api.schemas import WaveOffer as WaveOffer
from app.api.schemas import WaveOut, WaveTrackOut
from app.auth import current_user
from app.db import get_session
from app.library.owned import annotate_tracks
from app.mixes import offer_store, presets, vocal, wave, wave_start
from app.mixes.vocal_models import VocalLabel, VocalObservation
from app.mixes.wave_inputs import WaveNextIn, WavePresetId, WavePresetIn, WavePresetOut, WaveStartIn
from app.models import User

router = APIRouter(prefix="/api/wave", tags=["wave"])

LanguageRef = Annotated[str, Query(max_length=128, pattern=r"^(?:dz|hm|nd|mb):[^\s:]+$|^file:[^\s:]+:[^\s]+$")]
PresetRevisionQuery = Annotated[int, Query(ge=1, le=2147483647)]


@router.get("/presets", response_model=list[WavePresetOut])
async def list_presets(user: User = Depends(current_user),
                       s: AsyncSession = Depends(get_session, scope="function")):
    return await presets.list_for_user(s, user.id)


@router.post("/presets", status_code=201, response_model=WavePresetOut)
async def create_preset(body: WavePresetIn, user: User = Depends(current_user),
                        s: AsyncSession = Depends(get_session, scope="function")):
    return presets.create(s, user.id, uuid4().hex, body)


def _preset_error(reason: presets.WriteFailure) -> HTTPException:
    if reason is presets.WriteFailure.BUILTIN:
        return HTTPException(403, "builtin_wave_preset")
    if reason is presets.WriteFailure.NOT_FOUND:
        return HTTPException(404, "wave_preset_not_found")
    return HTTPException(409, "wave_preset_changed")


@router.put("/presets/{preset_id}", response_model=WavePresetOut)
async def update_preset(preset_id: WavePresetId, revision: PresetRevisionQuery, body: WavePresetIn,
                        user: User = Depends(current_user),
                        s: AsyncSession = Depends(get_session, scope="function")):
    result = await presets.update(s, user.id, preset_id, revision, body)
    if isinstance(result, presets.WriteFailure):
        raise _preset_error(result)
    return result


@router.delete("/presets/{preset_id}", status_code=204)
async def delete_preset(preset_id: WavePresetId, revision: PresetRevisionQuery,
                        user: User = Depends(current_user),
                        s: AsyncSession = Depends(get_session, scope="function")):
    failure = await presets.delete(s, user.id, preset_id, revision)
    if failure is not None:
        raise _preset_error(failure)
    return Response(status_code=204)


@router.get("/vocal-language", response_model=VocalObservation)
async def get_vocal_language(ref: LanguageRef, user: User = Depends(current_user)):
    return (await vocal.observations(user.id, {ref})).get(ref, vocal.UNKNOWN)


@router.put("/vocal-language", response_model=VocalObservation)
async def put_vocal_language(ref: LanguageRef, body: VocalLabel, user: User = Depends(current_user),
                             s: AsyncSession = Depends(get_session, scope="function")):
    return await vocal.save_override(s, user.id, ref, body)


@router.delete("/vocal-language", status_code=204)
async def delete_vocal_language(ref: LanguageRef, user: User = Depends(current_user),
                                s: AsyncSession = Depends(get_session, scope="function")):
    await vocal.delete_override(s, user.id, ref)
    return Response(status_code=204)


async def track_outs(s: AsyncSession, cands: list, user_id: int,
                     observations: dict[str, VocalObservation] | None = None, *,
                     strict_language: bool = False, lock_genre: bool = False) -> list[WaveTrackOut]:
    """The candidates as the API's tracks: the catalog record with the library state, the generator, the sound."""
    annotated = await annotate_tracks(s, [c.track for c in cands if c.track.source not in ("nd", "file")], user_id)
    return wave_response.format_tracks(cands, annotated, observations, strict_language=strict_language, lock_genre=lock_genre)


async def wave_out(s: AsyncSession, b: wave.Batch, user_id: int) -> WaveOut:
    strict_language = b.language_policy is not None and b.language_policy.mode == "strict"
    lock_genre = b.strict_genre or bool(b.mood)
    tracks = await track_outs(s, b.tracks, user_id, b.language_observations,
                              strict_language=strict_language, lock_genre=lock_genre)
    offer_id, request_id = wave_response.attach_offers(b, tracks)
    if tracks and b.taste_model == "v2":
        try:
            candidates = [
                offer_store.OfferCandidate(
                    item_id=track.offer.item_id, ref=track.ref, nd_song_id=track.nd_song_id,
                    artist_key=candidate.artist, **(b.features.get(track.ref) or {"v2_score": candidate.score}),
                ) for track, candidate in zip(tracks, b.tracks, strict=True)
            ]
            await offer_store.record_snapshot(
                user_id=user_id, offer_id=offer_id, session_id=b.session_id, request_id=request_id,
                policy_version=b.ranker_version, strict_filter=strict_language or lock_genre, candidates=candidates,
            )
        except Exception:
            wave.log.exception("wave %s: offer features not recorded", b.session_id)
    return wave_response.render(b, tracks)


@router.post("/start", response_model=WaveOut)
async def start(body: WaveStartIn | None = None, user: User = Depends(current_user),
                s: AsyncSession = Depends(get_session, scope="function")):
    """A new wave with up to five tracks, optionally using a seed as a recommendation anchor."""
    try:
        b = await wave_start.start(s, user, body or WaveStartIn())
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
