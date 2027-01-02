"""Apply selected tracks to the wave buffer and build a response from the resulting state."""

from __future__ import annotations

from dataclasses import dataclass, field
from typing import Any

from app.mixes import build, moods, vocal
from app.mixes.wave_inputs import WaveMood
from app.mixes.wave_rank import ARTIST_GAP, BATCH, positive_center
from app.mixes.wave_state import State


def title_of(seed: dict[str, Any] | None) -> str:
    if not seed:
        return "Моя волна"
    return f"Волна по треку «{seed.get('title')}»" if seed.get("ref") else f"Волна: {seed.get('artist')}"


@dataclass
class Batch:
    session_id: str
    title: str
    mode: str
    seed: dict[str, Any] | None
    tracks: list[build.Cand]
    pending: bool  # sources still answering in the background
    recorded: Any = None
    language_policy: vocal.LanguagePolicy | None = None
    language_observations: dict[str, vocal.VocalObservation] = field(default_factory=dict)
    deficit: str | None = None
    mood: WaveMood | None = None
    buffer_revision: int = 1
    preset_id: str | None = None
    preset_revision: int | None = None
    ranker_version: str = "v1"
    request_id: str | None = None
    strict_genre: bool = False
    features: dict[str, dict[str, float | None]] = field(default_factory=dict)
    taste_model: str = "v1"


def clear_language(label: vocal.VocalObservation) -> str | None:
    if label.language_confidence >= vocal.MIN_CONFIDENCE and len(label.vocal_languages) == 1:
        return label.vocal_languages[0]
    return None


def apply_delivery(st: State, tracks: list[build.Cand], vectors: dict[str, list[float]],
                   labels: dict[str, vocal.VocalObservation], genre_matches: dict[str, float],
                   preceding: tuple[str, ...], *, append: bool, advance: bool, request_id: str | None) -> None:
    """Update the queue and retry metadata together before the caller persists the state."""
    policy = st.language_policy
    session_center = positive_center(st, vectors)
    language_targets = set(policy.languages or ([st.language_anchor] if st.language_anchor else [])) if policy else set()
    recent_artists = [track.artist for track in st.played[-ARTIST_GAP:]] + list(preceding[-ARTIST_GAP:])
    st.last_features = {}
    for candidate in tracks:
        ref = candidate.track.ref
        language = clear_language(labels.get(ref, vocal.UNKNOWN))
        similarity = (max(-1., min(1., build._cos(vectors[candidate.key], session_center)))
                      if session_center is not None and candidate.key in vectors else None)
        st.last_features[ref] = {
            "v2_score": candidate.score, "facet_similarity": candidate.sim, "session_similarity": similarity,
            "language_match": float(language in language_targets) if language and language_targets else None,
            "genre_match": genre_matches.get(ref),
            "artist_fatigue": min(1., (recent_artists.count(candidate.artist) + st.skips.get(candidate.artist, 0)) / 3),
        }
    if not append:
        for ref in list(st.out):
            st.pool[ref] = st.out.pop(ref)
    for c in tracks:
        st.pool.pop(c.track.ref, None)
        st.out[c.track.ref] = c
    if policy is not None:
        st.offered_languages = {ref: st.offered_languages[ref] for ref in st.out
                                if append and ref in st.offered_languages}
        st.offered_languages.update((c.track.ref, labels[c.track.ref]) for c in tracks)
    if advance:
        st.buffer_revision += 1
        st.last_request_id = request_id
        st.last_delivery = [c.track.ref for c in tracks] if request_id else []


def make_batch(sid: str, st: State, mode: str, seed: dict[str, Any] | None, tracks: list[build.Cand],
               recorded: Any, *, pending: bool, language_candidates: bool, continuous: bool) -> Batch:
    """Describe only this delivery, including when a client retries a previous request."""
    policy = st.language_policy
    observations = {c.track.ref: st.offered_languages[c.track.ref] for c in tracks
                    if c.track.ref in st.offered_languages}
    deficit = None
    strict_genre = bool(st.tuning and st.tuning.strict_genre)
    if not pending and len(tracks) < BATCH:
        if not tracks and language_candidates:
            deficit = "language_candidates_exhausted"
        elif st.mood:
            deficit = "mood_candidates_exhausted"
        elif strict_genre:
            deficit = "genre_candidates_exhausted"
        elif st.strict_language:
            deficit = "language_candidates_exhausted"
    rule_version = "v3-wave-1" if st.tuning or st.preset_id or policy or st.mood else st.taste_model
    if st.mood:
        rule_version = moods.VERSION
    if continuous:
        rule_version += "-continuous"
    return Batch(
        session_id=sid, title=title_of(seed), mode=mode, seed=seed, tracks=tracks, pending=pending,
        recorded=recorded, language_policy=policy, language_observations=observations, deficit=deficit,
        mood=st.mood, buffer_revision=st.buffer_revision, preset_id=st.preset_id, preset_revision=st.preset_revision,
        ranker_version=rule_version, request_id=st.last_request_id, strict_genre=strict_genre,
        features={c.track.ref: st.last_features.get(c.track.ref, {}) for c in tracks}, taste_model=st.taste_model,
    )
