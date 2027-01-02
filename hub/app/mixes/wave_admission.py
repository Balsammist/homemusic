"""Wave admission rules. The caller supplies catalog evidence and owns session I/O."""

from __future__ import annotations

from dataclasses import dataclass, field

from app.catalog.models import CatalogTrack
from app.config import MixesCfg
from app.mixes import build, genres, moods, vocal
from app.mixes.taste import EARLY_SKIP_S, Profile
from app.mixes.taste_math import V2Profile
from app.mixes.wave_rank import disliked
from app.mixes.wave_state import State, fp_of, playback_ref

MOOD_ROTATION = "mood_rotation"
MOOD_ROTATION_GAP = 4


def prune(st: State, profile: V2Profile, cfg: MixesCfg) -> None:
    for pool in (st.pool, st.out):
        for ref, c in list(pool.items()):
            if not build.keep(c, profile, cfg, repeat_days=st.repeat_days):
                del pool[ref]


def mood_rotation(st: State, profile: Profile | None, excluded: set[str], cfg: MixesCfg) -> list[build.Cand]:
    """After fresh discovery runs short, offer previously played matches with space between repeats."""
    if st.mood not in genres.MOOD_TITLES or st.repeat_days not in (None, 0, build.RECENT_DAYS):
        return []
    unavailable = set(st.recent_recordings)
    skipped = [played for played in st.played if played.kind == "skip"
               and (played.position_s or 0) < EARLY_SKIP_S]
    for played in [*st.played[-MOOD_ROTATION_GAP:], *skipped]:
        if played.track:
            track = CatalogTrack.model_validate(played.track)
            unavailable.update(st.recording_keys(build.Cand(track, {}, nd_song_id=played.nd_song_id)))
    for c in st.out.values():
        unavailable.update(st.recording_keys(c))
    assert profile is not None
    options = []
    for rank, played in enumerate(st.played[:-MOOD_ROTATION_GAP]):
        if not played.track or played.ref in excluded or played.ref in st.pool or played.ref == st.anchor_key:
            continue
        c = build.Cand(CatalogTrack.model_validate(played.track), {MOOD_ROTATION: rank},
                       familiar=played.familiar, score=-float(rank), nd_song_id=played.nd_song_id)
        keys = st.recording_keys(c)
        # V1 tracks starts as plays, so its rotation relies on the gap above.
        rest = st.repeat_days if isinstance(profile, V2Profile) else 0
        if keys.isdisjoint(unavailable) and build.keep(c, profile, cfg, repeat_days=rest):
            unavailable.update(keys)
            options.append(c)
    return options


@dataclass
class Selection:
    candidates: list[build.Cand]
    rotation: list[build.Cand]
    excluded: set[str]
    first: build.Cand | None
    labels: dict[str, vocal.VocalObservation] = field(default_factory=dict)
    genre_matches: dict[str, float] = field(default_factory=dict)
    preferences: dict[str, float] = field(default_factory=dict)

    def tagged(self) -> list[build.Cand]:
        return self.candidates if self.first is None else [*self.candidates, self.first]

    def eligible(self) -> list[build.Cand]:
        return [c for c in self.candidates if c.track.ref not in self.excluded]

    def verified_ahead(self, st: State, profile: Profile, queued: set[str], append: bool) -> int:
        available = {fp_of(c) for c in self.eligible() if not disliked(c, profile)}
        if append:
            available.update(fp_of(st.out[ref]) for ref in queued if ref in st.out)
        return len(available)


def prepare(st: State, profile: Profile, cfg: MixesCfg, first: build.Cand | None,
            excluded: set[str], *, append: bool, advance: bool) -> Selection:
    excluded = set(excluded)
    # Persist the complete handed-out buffer: requests may contain only its last
    # bounded slice, and a session restart must not hand out its earlier positions.
    if append:
        excluded.update(st.out)
    if append and st.preserve_recordings:
        buffered = {st.selection_key(candidate) for candidate in st.out.values()}
        excluded |= {ref for ref, candidate in st.pool.items() if st.selection_key(candidate) in buffered}
    if st.unique_recordings:
        unavailable = st.heard_recordings | st.recent_recordings
        if append:
            unavailable.update(key for c in st.out.values() for key in st.recording_keys(c))
        excluded |= {ref for source in (st.pool, st.out) for ref, c in source.items()
                     if MOOD_ROTATION not in c.gens and not unavailable.isdisjoint(st.recording_keys(c))}
    candidates = [c for source in (st.out, st.pool) for ref, c in source.items() if ref not in excluded]
    rotation = mood_rotation(st, profile, excluded, cfg) if append or advance else []
    candidates.extend(rotation)
    return Selection(candidates, rotation, excluded, first)


def apply_language(selection: Selection, policy: vocal.LanguagePolicy,
                   observations: dict[str, vocal.VocalObservation]) -> set[str]:
    # A rejected seed must not enter the mood and genre lookups.
    selection.labels = {c.track.ref: observations.get(playback_ref(c), vocal.UNKNOWN) for c in selection.tagged()}
    rejected = {ref for ref, label in selection.labels.items() if not policy.accepts(label)}
    if selection.first is not None and selection.first.track.ref in rejected:
        selection.first = None
    return rejected


def apply_evidence(st: State, profile: Profile, selection: Selection, language_rejected: set[str],
                   tags: dict[str, set[str]], assessments: dict[str, moods.Assessment]) -> set[str] | None:
    """Return language rescan candidates, or None when no rescan tracking is needed."""
    excluded = selection.excluded
    first = selection.first
    preferences = selection.preferences
    tagged = selection.tagged()
    tuning = st.tuning
    policy = st.language_policy
    if st.mood:
        rejected = {ref for ref, result in assessments.items() if not result.accepts(st.mood)}
        excluded |= rejected
        if first and first.track.ref in rejected:
            first = None
        for c in tagged:
            result = assessments[c.track.ref]
            c.mood_evidence = result.details()
            if c.track.ref not in rejected:
                reason, bonus = moods.affinity(c, profile)
                preferences[c.track.ref] = bonus
                c.mood_evidence.update(affinity=reason, bonus=bonus)
    genre_matches = selection.genre_matches
    if tuning and tuning.genres:
        wanted = {genres.normalize(genre) for genre in tuning.genres}
        for c in tagged:
            known = genres.expand(tags.get(playback_ref(c), set()))
            if known:
                genre_matches[c.track.ref] = float(bool(wanted & known))
            if genre_matches.get(c.track.ref):
                preferences[c.track.ref] = preferences.get(c.track.ref, 0) + 0.6
            elif tuning.strict_genre:
                excluded |= {c.track.ref}
                if c is first:
                    first = None
    eligible = None
    if st.strict_language and (st.mood or (tuning and tuning.strict_genre)):
        eligible = language_rejected - excluded
    excluded |= language_rejected
    if policy is not None and policy.mode == "auto":
        preferred = policy.languages[0] if policy.languages else st.language_anchor
        for ref, label in selection.labels.items():
            if preferred in label.vocal_languages:
                preferences[ref] = preferences.get(ref, 0) + vocal.AUTO_BONUS * label.language_confidence
    if any(c.track.ref not in excluded and MOOD_ROTATION not in c.gens
           and not disliked(c, profile) for c in selection.candidates):
        excluded |= {c.track.ref for c in selection.rotation}
    selection.first = first
    return eligible
