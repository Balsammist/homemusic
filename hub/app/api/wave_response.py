"""Format a wave from the selected candidates and their library annotations, without I/O."""

from uuid import NAMESPACE_URL, uuid5

from app.api.schemas import PlayEventsOut, TrackOut, WaveOffer, WaveOut, WaveTrackOut
from app.mixes import build, wave
from app.mixes.vocal_models import VocalObservation


def format_tracks(cands: list[build.Cand], annotated: list[TrackOut], observations: dict[str, VocalObservation] | None,
           *, strict_language: bool, lock_genre: bool) -> list[WaveTrackOut]:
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


def attach_offers(b: wave.Batch, tracks: list[WaveTrackOut]) -> tuple[str, str]:
    offer_id = f"{b.session_id}:{b.buffer_revision}"
    request_id = b.request_id or offer_id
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
        track.offer = WaveOffer(request_id=request_id, offer_id=offer_id,
                                item_id=uuid5(NAMESPACE_URL, f"{offer_id}:{track.ref}").hex,
                                session_id=b.session_id, preset_id=b.preset_id, preset_revision=b.preset_revision,
                                recommendation_source=track.generator, ranker_version=b.ranker_version,
                                model_version=b.taste_model, buffer_revision=b.buffer_revision, explanation=reasons)
    return offer_id, request_id


def render(b: wave.Batch, tracks: list[WaveTrackOut]) -> WaveOut:
    recorded = None
    if b.recorded is not None:
        r = b.recorded
        recorded = PlayEventsOut(accepted=r.accepted, duplicates=r.duplicates, rejected=r.rejected)
    return WaveOut(session_id=b.session_id, title=b.title, mode=b.mode,  # type: ignore[arg-type]
                   seed=b.seed, tracks=tracks, pending=b.pending, recorded=recorded,
                   language_policy=b.language_policy, mood=b.mood, deficit=b.deficit,
                   buffer_revision=b.buffer_revision, preset_id=b.preset_id, preset_revision=b.preset_revision)
