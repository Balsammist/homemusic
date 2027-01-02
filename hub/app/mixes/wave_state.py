"""Persisted wave state, legacy JSON and recording identity across catalog versions."""

from __future__ import annotations

from dataclasses import dataclass, field
from typing import Any

from app.catalog.models import CatalogTrack
from app.catalog.musicbrainz import normalize_isrc
from app.matching.normalize import fingerprint
from app.mixes import build
from app.mixes.vocal_models import LanguagePolicy, VocalObservation
from app.mixes.wave_inputs import WaveMood, WaveTuning


def playback_ref(candidate: build.Cand) -> str:
    return f"nd:{candidate.nd_song_id}" if candidate.nd_song_id else candidate.track.ref


def cand_json(c: build.Cand) -> dict[str, Any]:
    return {"track": c.track.model_dump(mode="json"), "mood_evidence": c.mood_evidence, "gens": c.gens, "familiar": c.familiar,
            "nd_song_id": c.nd_song_id, "library_track_id": c.library_track_id, "sim": c.sim, "score": c.score}


def cand_of(d: dict[str, Any]) -> build.Cand:
    return build.Cand(track=CatalogTrack.model_validate(d["track"]), mood_evidence=d.get("mood_evidence"), gens=dict(d.get("gens") or {}),
                      familiar=bool(d.get("familiar")), nd_song_id=d.get("nd_song_id"),
                      library_track_id=d.get("library_track_id"), sim=d.get("sim"), score=d.get("score", 0.0))


def fp_of(c: build.Cand) -> str:
    return fingerprint(c.track.artist, c.track.title)


@dataclass
class Played:
    """A track of the session that started playing (the latest `HISTORY_MAX`)."""

    ref: str
    nd_song_id: str | None
    key: str  # the vector key
    artist: str  # artist key
    familiar: bool
    kind: str = "start"  # start/skip/finish (how it ended), like on top
    position_s: float | None = None
    track: dict[str, Any] | None = None  # the catalog track (the radio of a liked one, the download)
    playback_id: str | None = None


@dataclass
class State:
    version: int = 2
    buffer_revision: int = 1
    last_request_id: str | None = None
    last_delivery: list[str] = field(default_factory=list)
    last_features: dict[str, dict[str, float | None]] = field(default_factory=dict)
    retired: bool = False
    preset_id: str | None = None
    preset_revision: int | None = None
    taste_model: str = "v1"  # Old JSON without a version always stays v1, regardless of current config.
    seen: set[str] = field(default_factory=set)
    signals: dict[str, dict[str, Any]] = field(default_factory=dict)
    positive_weights: dict[str, float] = field(default_factory=dict)
    space: dict[str, Any] | None = None
    pool: dict[str, build.Cand] = field(default_factory=dict)  # by ref: not handed out
    out: dict[str, build.Cand] = field(default_factory=dict)  # handed out, not started (the client's queue)
    played: list[Played] = field(default_factory=list)
    heard: set[str] = field(default_factory=set)  # session deduplication keys for tracks that started
    skips: dict[str, float] = field(default_factory=dict)  # artist key -> early skips in the session
    pos: list[str] = field(default_factory=list)  # vector keys of the session's likes and finished tracks
    neg: list[str] = field(default_factory=list)  # ... of its early skips and dislikes
    radios: list[str] = field(default_factory=list)  # refs whose session radio was asked
    seeds_used: list[str] = field(default_factory=list)  # taste keys the refill took radios of
    started: int = 0
    started_familiar: int = 0
    downloads: list[str] = field(default_factory=list)  # refs downloaded for the session
    gens: dict[str, Any] = field(default_factory=dict)  # generator -> {tracks, seconds, error?, off?}
    seed_artist: str | None = None  # artist key of a wave by an artist: it plays more often (`SEED_ARTIST_GAP`)
    language_policy: LanguagePolicy | None = None
    language_anchor: str | None = None
    language_choices: list[tuple[str, str]] = field(default_factory=list)
    offered_languages: dict[str, VocalObservation] = field(default_factory=dict)
    mood: WaveMood | None = None
    anchor_key: str | None = None
    tuning: WaveTuning | None = None
    verified_recordings: dict[str, str] = field(default_factory=dict)
    heard_recordings: set[str] = field(default_factory=set)
    recent_recordings: set[str] = field(default_factory=set)
    unique_recordings: bool = False
    search_continuation: bool = False
    artist_frontier: list[str] = field(default_factory=list)
    artist_hints: list[str] = field(default_factory=list)
    expanded_artists: set[str] = field(default_factory=set)

    def dump(self) -> dict[str, Any]:
        data = {"version": self.version, "buffer_revision": self.buffer_revision,
                "last_request_id": self.last_request_id, "last_delivery": self.last_delivery,
                "last_features": self.last_features,
                "retired": self.retired,
                "preset_id": self.preset_id, "preset_revision": self.preset_revision,
                "taste_model": self.taste_model, "seen": sorted(self.seen),
                "signals": self.signals, "positive_weights": self.positive_weights, "space": self.space,
                "pool": [cand_json(c) for c in self.pool.values()], "out": [cand_json(c) for c in self.out.values()],
                "played": [p.__dict__ for p in self.played], "heard": sorted(self.heard), "skips": self.skips,
                "pos": self.pos, "neg": self.neg, "radios": self.radios, "seeds_used": self.seeds_used,
                "started": self.started, "started_familiar": self.started_familiar, "downloads": self.downloads,
                "gens": self.gens, "seed_artist": self.seed_artist, "mood": self.mood, "anchor_key": self.anchor_key}
        if self.language_policy is not None:
            data.update(language_policy=self.language_policy.model_dump(), language_anchor=self.language_anchor,
                        language_choices=self.language_choices,
                        offered_languages={ref: label.model_dump() for ref, label in self.offered_languages.items()})
        if self.tuning is not None:
            data["tuning"] = self.tuning.model_dump()
        if self.verified_recordings:
            data["verified_recordings"] = self.verified_recordings
        if self.unique_recordings:
            data.update(heard_recordings=sorted(self.heard_recordings), recent_recordings=sorted(self.recent_recordings),
                        search_continuation=self.search_continuation,
                        artist_frontier=self.artist_frontier, artist_hints=self.artist_hints,
                        expanded_artists=sorted(self.expanded_artists))
        return data

    @classmethod
    def load(cls, d: dict[str, Any]) -> State:
        st = cls(version=int(d.get("version") or 1), buffer_revision=int(d.get("buffer_revision") or 1),
                 last_request_id=d.get("last_request_id"), last_delivery=d.get("last_delivery") or [],
                 last_features=d.get("last_features") or {},
                 retired=bool(d.get("retired")),
                 preset_id=d.get("preset_id"), preset_revision=d.get("preset_revision"),
                 taste_model="v2" if d.get("version") and
                 d.get("taste_model") == "v2" else "v1", seen=set(d.get("seen") or []),
                 signals=dict(d.get("signals") or {}), positive_weights=dict(d.get("positive_weights") or {}),
                 space=d.get("space"), skips=dict(d.get("skips") or {}),
                 pos=list(d.get("pos") or []), neg=list(d.get("neg") or []),
                 radios=list(d.get("radios") or []), seeds_used=list(d.get("seeds_used") or []),
                 started=int(d.get("started") or 0), started_familiar=int(d.get("started_familiar") or 0),
                 downloads=list(d.get("downloads") or []), gens=dict(d.get("gens") or {}),
                 heard=set(d.get("heard") or []), seed_artist=d.get("seed_artist"), mood=d.get("mood"),
                 anchor_key=d.get("anchor_key"))
        st.pool = {c.track.ref: c for c in map(cand_of, d.get("pool") or [])}
        st.out = {c.track.ref: c for c in map(cand_of, d.get("out") or [])}
        st.played = [Played(**p) for p in d.get("played") or []]
        if policy := d.get("language_policy"):
            st.language_policy = LanguagePolicy.model_validate(policy)
            st.language_anchor = d.get("language_anchor")
            st.language_choices = [tuple(pair) for pair in d.get("language_choices") or []]
            st.offered_languages = {ref: VocalObservation.model_validate(label)
                                    for ref, label in (d.get("offered_languages") or {}).items() if ref in st.out}
        if tuning := d.get("tuning"):
            st.tuning = WaveTuning.model_validate(tuning)
        st.verified_recordings = dict(d.get("verified_recordings") or {})
        st.unique_recordings = "heard_recordings" in d
        st.heard_recordings = set(d.get("heard_recordings") or [])
        st.recent_recordings = set(d.get("recent_recordings") or [])
        st.search_continuation = bool(d.get("search_continuation"))
        st.artist_frontier = list(d.get("artist_frontier") or [])
        st.artist_hints = list(d.get("artist_hints") or [])
        st.expanded_artists = set(d.get("expanded_artists") or [])
        return st

    @property
    def strict_language(self) -> bool:
        return self.language_policy is not None and self.language_policy.mode == "strict"

    @property
    def strict_filters(self) -> bool:
        return self.mood is not None or self.strict_language or bool(self.tuning and self.tuning.strict_genre)

    @property
    def repeat_days(self) -> int | None:
        if self.tuning and self.tuning.repeat_days is not None:
            return self.tuning.repeat_days
        return None if self.taste_model == "v2" else build.RECENT_DAYS

    @property
    def preserve_recordings(self) -> bool:
        return self.mood is not None or self.strict_language or self.tuning is not None or self.preset_id is not None

    def selection_key(self, candidate: build.Cand) -> str:
        playback = playback_ref(candidate)
        if self.strict_language:
            return playback
        if self.preserve_recordings:
            mbid = self.verified_recordings.get(playback) or self.verified_recordings.get(candidate.track.ref)
            return f"mb:{mbid}" if mbid else playback
        return fp_of(candidate)

    def recording_keys(self, candidate: build.Cand) -> set[str]:
        # Keep exact language evidence per playable version, but deduplicate the queue
        # across catalog IDs, reissues and library aliases.
        keys = {f"song:{fp_of(candidate)}"}
        if isrc := normalize_isrc(candidate.track.isrc):
            keys.add(f"isrc:{isrc}")
        for ref in (candidate.track.ref, playback_ref(candidate)):
            if mbid := self.verified_recordings.get(ref):
                keys.add(f"mb:{mbid}")
        return keys

    def mark_heard(self, candidate: build.Cand) -> None:
        self.heard.add(self.selection_key(candidate))
        if self.strict_language or self.unique_recordings:
            self.heard.update({candidate.track.ref, playback_ref(candidate)})
        if self.unique_recordings:
            self.heard_recordings.update(self.recording_keys(candidate))
