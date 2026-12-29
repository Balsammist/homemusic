"""«Моя волна» (MIXES.md 7): an endless stream for the user's taste, handed out 5 tracks at a time and picked again
after every action.

- A session (`WaveSession`) keeps a pool of candidates made by the generators of «Микс дня» (`app.mixes.build`:
  the same sources, filters and score), the tracks handed out and not started yet, the last 50 played, and the
  session's own skips and likes. Started from a track or an artist («Волна по треку») the pool comes from that
  seed's radios and the seed plays first; without one — from the taste profile, as a mix. A wave by a Navidrome
  artist (the app's «Радиостанции») adds the artist's library songs to its Deezer radios; its artist plays once in 3.
- Every `next` brings the events since the previous one and picks again: an early skip (< 30 s) or «Не нравится»
  lowers the artist and what sounds like the track (the embedder's vectors); a ♥ or a track played to its end adds
  its YouTube Music radio to the pool (`session_radio`) and raises what sounds like it. An artist plays at most once
  in 8 tracks; the mode keeps the familiar share of a mix.
- The tracks the client still has ahead (`queued`) are picked again with the rest: the answer replaces them.
- Sources answer at their own pace: a request waits for them `wave_wait_s`, what comes later joins the pool in the
  background (one lock per session). A pool running low is refilled from the radios of the next seeds.
- Tracks play as a stream from the Hub (their files are prefetched); one played to its end is downloaded quietly,
  as an economy import downloads a track once listened to (a ♥ downloads it anyway: the clients' ♥).
- For the admin's analytics (INSIGHTS.md 6.2–6.4) a session keeps where and by what client it was started, and every
  track handed out goes to `wave_items`; a session not asked for `KEEP` has its heavy state cleared to a summary,
  the row stays. The wave itself never reads any of it.
"""

from __future__ import annotations

import asyncio
import logging
import math
import random
import time
import uuid
from collections.abc import Awaitable, Callable
from dataclasses import dataclass, field
from datetime import datetime, timedelta
from typing import Any

from sqlalchemy import and_, func, or_, select, update
from sqlalchemy.dialects.sqlite import insert as sqlite_insert
from sqlalchemy.ext.asyncio import AsyncSession

from app.api.schemas import RECOMMENDATION_EVENT_KINDS, WaveMood, WaveTuning
from app.catalog.models import CatalogTrack, split_ref
from app.catalog.musicbrainz import normalize_isrc
from app.catalog.recordings import identities
from app.config import get_settings
from app.db import session_scope
from app.jobs.queue import enqueue, notify
from app.library.owned import ACTIVE_STATUSES
from app.matching.normalize import fingerprint, has_cyrillic
from app.mixes import build, embedder, feedback, genres, moods, sources, vocal
from app.mixes.resolve import catalog_track, library_track
from app.mixes.taste import EARLY_SKIP_S, Profile, TasteTrack, artist_key, build_profile, skip_weight
from app.mixes.taste_math import V2Profile, recommended, saturation, self_selected
from app.mixes.taste_snapshot import TasteEvent
from app.models import DownloadBatch, DownloadItem, PlayEvent, Track, User, WaveItem, WaveSession, utcnow
from app.services import svc

log = logging.getLogger(__name__)

PLAY_KINDS = ("start", "skip", "finish")

BATCH = 5
HISTORY_MAX = 50
ARTIST_GAP = 8  # an artist at most once in this many tracks
SEED_ARTIST_GAP = 3  # ... the artist a wave started from: at most once in this many
POOL_LOW = 25  # fewer candidates left: the pool is refilled in the background
MOOD_ROTATION = "mood_rotation"
MOOD_ROTATION_GAP = 4
SIGNALS_MAX = 10  # the session's latest likes / skips its sound centers are made of
SKIP_ARTIST_PENALTY = 0.6  # per early skip of the artist in this session
SOUND_WEIGHT = 1.0  # × (closeness to the session's likes − to its skips)
CONTINUITY_WEIGHT = 0.20  # modest measured sound continuity, below queued retention bonus
ANCHOR_WEIGHT = 0.45
# Search context can break close ties even when audio vectors are unavailable.
# Both bonuses stay below a queued item or an early skip.
SEARCH_ARTIST_BONUS = 0.18
SEARCH_RELATED_BONUS = 0.08
QUEUED_BONUS = 0.3  # a track the client has queued already is not swapped for a hair better one
SESSION_RADIO = "session_radio"
ARTIST_SONGS = "artist_songs"
LANGUAGE_LIBRARY = "language_library"
GENRE_LIBRARY = "genre_library"
RELATED_ARTISTS = "wave_related_artists"
WAVE_AHEAD = 15
ARTIST_SONGS_MAX = 60  # the seed artist's library songs put in the pool
ARTIST_ALBUMS_MAX = 30  # ... read from this many of their albums
SESSION_WEIGHTS = {"seed": 10.0, SESSION_RADIO: 1.2, ARTIST_SONGS: 1.2}
TITLES = {"seed": "С чего началась волна", SESSION_RADIO: "Похоже на понравившееся",
          MOOD_ROTATION: "Проверенное настроение из этой волны",
          ARTIST_SONGS: "Песни исполнителя", LANGUAGE_LIBRARY: "Подходит по языку вокала",
          GENRE_LIBRARY: "Подходит по жанру", RELATED_ARTISTS: "Похожие исполнители"}
IDLE = timedelta(hours=24)  # a session not asked for this long is over
KEEP = timedelta(days=7)  # ... and this long: its state is cleared to a summary (`CLEARED_KEYS`), the row stays
CLEARED_KEYS = ("version", "taste_model", "gens", "started", "started_familiar", "skips", "seeds_used", "downloads")
EMBED_NEW = 60  # new candidates without a vector whose previews go to the embedder per refill
VECTORS_TOP = 80  # best candidates whose vectors are asked for the session's sound centers
ASK_AGAIN_S = 60  # a vector the embedder did not have is asked again after this
REFILL_SEEDS = 3


class WaveError(Exception):
    def __init__(self, status: int, message: str):
        super().__init__(message)
        self.status = status


# --- state --------------------------------------------------------------------------------------------------------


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
    language_policy: vocal.LanguagePolicy | None = None
    language_anchor: str | None = None
    language_choices: list[tuple[str, str]] = field(default_factory=list)
    offered_languages: dict[str, vocal.VocalObservation] = field(default_factory=dict)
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
            st.language_policy = vocal.LanguagePolicy.model_validate(policy)
            st.language_anchor = d.get("language_anchor")
            st.language_choices = [tuple(pair) for pair in d.get("language_choices") or []]
            st.offered_languages = {ref: vocal.VocalObservation.model_validate(label)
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
    def repeat_days(self) -> int:
        return self.tuning.repeat_days if self.tuning else build.RECENT_DAYS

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


@dataclass
class Runtime:
    """What a session keeps in memory besides its row: the profile, the vectors asked, the lock, its tasks."""

    user_id: int
    mode: str
    state: State
    profile: Profile | None = None
    profile_event_id: int = 0
    profile_until: float = 0.
    vectors: dict[str, list[float]] = field(default_factory=dict)
    vector_signature: tuple | None = None
    vector_until: float = 0.
    asked: dict[str, float] = field(default_factory=dict)  # key -> when it was asked (monotonic)
    lock: asyncio.Lock = field(default_factory=asyncio.Lock)
    tasks: set[asyncio.Task] = field(default_factory=set)
    analysis_task: asyncio.Task | None = None
    refilling: bool = False
    strict_short: bool = True
    verified_ahead: int = 0
    language_scan_done: bool = False
    language_task: asyncio.Task | None = None
    artist_task: asyncio.Task | None = None
    mood_task: asyncio.Task | None = None
    next_mood_catalog: float = 0.
    mood_metadata_checked: set[str] = field(default_factory=set)
    # a session of another kind (the smart shuffle, app.mixes.smart) keeps its state in its own row, and a track
    # played to its end is not downloaded for it
    save: Callable[[str, Runtime], Awaitable[None]] | None = None
    download_finished: bool = True
    blocked: Callable[[build.Cand], bool] | None = None  # candidates the session never takes (its own songs...)


_rt: dict[str, Runtime] = {}


async def _save(sid: str, rt: Runtime, *, tracks: list[build.Cand] | None = None,
                values: dict[str, float] | None = None) -> None:
    async with session_scope() as s:
        row = await s.get(WaveSession, sid)
        if row is not None:
            row.state_json, row.updated_at = rt.state.dump(), utcnow()
            if tracks:
                # Flush durable queue state before the optional analytics savepoint.
                await s.flush()
                try:
                    async with s.begin_nested():
                        await save_items(s, sid, rt.user_id, tracks, values or {})
                except Exception:
                    log.exception("wave %s: handed out tracks not recorded", sid)


async def _recent_wave_recordings(db: AsyncSession, user_id: int, repeat_days: int) -> set[str]:
    if not repeat_days:
        return set()
    plays = (select(PlayEvent.context, PlayEvent.ref, PlayEvent.nd_song_id)
             .where(PlayEvent.user_id == user_id, PlayEvent.ts >= utcnow() - timedelta(days=repeat_days),
                    PlayEvent.ts <= utcnow(), PlayEvent.context.like("wave:%"), PlayEvent.kind.in_(PLAY_KINDS))
             .distinct().subquery())
    recent = await db.execute(select(WaveItem.artist, WaveItem.title).join(
        plays, and_(plays.c.context == "wave:" + WaveItem.session_id,
                    or_(plays.c.ref == WaveItem.ref, plays.c.nd_song_id == WaveItem.nd_song_id)),
    ).where(WaveItem.user_id == user_id).distinct())
    return {f"song:{fingerprint(artist, title)}" for artist, title in recent if artist and title}


async def _runtime(sid: str, user: User) -> Runtime:
    rt = _rt.get(sid)
    if rt is None:
        async with session_scope() as s:
            row = await s.get(WaveSession, sid)
            if row is None or row.user_id != user.id or row.updated_at < utcnow() - IDLE:
                raise WaveError(404, "Волна закончилась: запустите новую")
            rt = Runtime(user_id=user.id, mode=row.mode, state=State.load(row.state_json or {}))
            st = rt.state
            if "recent_recordings" not in (row.state_json or {}):
                st.recent_recordings = await _recent_wave_recordings(s, user.id, st.repeat_days)
            if not st.unique_recordings:
                st.unique_recordings = True
                st.search_continuation = row.origin == "search"
                for played in st.played:
                    if played.track:
                        st.mark_heard(build.Cand(track=CatalogTrack.model_validate(played.track),
                                                 nd_song_id=played.nd_song_id))
                if st.heard:
                    items = await s.execute(select(WaveItem.ref, WaveItem.nd_song_id, WaveItem.artist, WaveItem.title)
                                            .where(WaveItem.session_id == sid))
                    for ref, nd, artist, title in items:
                        if ref in st.heard or f"nd:{nd}" in st.heard or fingerprint(artist, title) in st.heard:
                            st.heard_recordings.add(f"song:{fingerprint(artist, title)}")
            if "seen" not in (row.state_json or {}):
                # Legacy state has no event ledger. Preserve its already-saved learning
                # rather than applying the old journal again when an offline client retries.
                rt.state.seen.update((await s.execute(select(PlayEvent.event_id).where(
                    PlayEvent.user_id == user.id, PlayEvent.context == f"wave:{sid}",
                    PlayEvent.received_at <= row.updated_at))).scalars())
        rt = _rt.setdefault(sid, rt)
    elif rt.user_id != user.id:
        raise WaveError(404, "Волна закончилась: запустите новую")
    return rt


async def _profile(rt: Runtime, user: User) -> Profile:
    async with session_scope() as s:
        if rt.state.taste_model == "v2":
            latest = await s.scalar(select(func.max(PlayEvent.id)).where(
                PlayEvent.user_id == user.id,
                PlayEvent.kind.not_in(("progress", "error", "interrupted", *RECOMMENDATION_EVENT_KINDS)),
            )) or 0
            if rt.profile and rt.profile_event_id == latest and time.monotonic() < rt.profile_until:
                return rt.profile
            rt.profile_event_id = latest
        rt.profile = await build_profile(s, user, model=rt.state.taste_model)
        rt.profile_until = time.monotonic() + 4
    if isinstance(rt.profile, V2Profile):
        from app.mixes.taste_select import prepare
        await prepare(rt.profile)
    return rt.profile


# --- generators ---------------------------------------------------------------------------------------------------


def taste_of(t: CatalogTrack) -> TasteTrack:
    return TasteTrack(key=t.ref, ref=t.ref, artist=t.artist, title=t.title, duration_s=t.duration_s, track=t)


async def artist_radio(artist_ref: str) -> list[CatalogTrack]:
    if svc.deezer is None:
        raise build.Off("Deezer")
    return await svc.deezer.get_artist_radio(split_ref(artist_ref)[1])


async def radio_of(t: CatalogTrack) -> list[CatalogTrack]:
    """YouTube Music's radio of a track the user liked or played to its end in this session."""
    return await build._by_seeds([taste_of(t)], lambda x: sources.ytm_radio(x.artist, x.title), "ytm")


def generators(p: Profile, seed: CatalogTrack | None, seed_artist: dict[str, Any] | None,
               seeds: list[TasteTrack]) -> dict[str, build.Gen]:
    """The sources of a new session's pool: the seed's radios, or the mix's generators for the profile."""
    if seed is not None:
        gens = build.generators(p, [taste_of(seed)])
        out = {k: gens[k] for k in ("ytm_radio", "lastfm_similar", "yandex_similar")}
        async def seed_radio() -> list[CatalogTrack]:
            ref = seed.artist_ref or await build.artist_by_name(seed.artist)
            return await artist_radio(ref) if ref and ref.startswith("dz:") else []

        out["deezer_radio"] = seed_radio
        return out
    if seed_artist is not None:
        ref = seed_artist.get("ref")
        songs: list[CatalogTrack] = list(seed_artist.get("songs") or [])

        async def top() -> list[CatalogTrack]:
            if svc.deezer is None:
                raise build.Off("Deezer")
            return await svc.deezer.get_artist_top(split_ref(ref)[1], limit=10)

        async def own() -> list[CatalogTrack]:
            return random.sample(songs, len(songs))

        async def radios() -> list[CatalogTrack]:
            tracks = (await top())[:2] if ref else random.sample(songs, min(2, len(songs)))
            return await build._by_seeds([taste_of(t) for t in tracks],
                                         lambda x: sources.ytm_radio(x.artist, x.title), "ytm")

        out = {"deezer_radio": lambda: artist_radio(ref), "favorites": top} if ref else {}
        if songs:
            out[ARTIST_SONGS] = own
        return {**out, "ytm_radio": radios}
    return build.generators(p, seeds)


def _refill_sources(gens: dict[str, build.Gen], strict: bool) -> dict[str, build.Gen]:
    names = ("ytm_radio", "lastfm_similar", "yandex_similar") if strict else ("ytm_radio", "lastfm_similar")
    return {name: gens[name] for name in names if name in gens}


def refill_generators(p: Profile, st: State) -> dict[str, build.Gen]:
    """More of the pool: the radios of the next profile seeds the session has not used (round and round)."""
    cfg = get_settings().cfg.mixes
    pool = [t for t in p.seeds(cfg.seeds * 4) if t.key not in st.seeds_used]
    if not pool and not st.strict_filters:
        st.seeds_used.clear()
        pool = p.seeds(cfg.seeds * 4)
    seeds = pool[:REFILL_SEEDS]
    st.seeds_used += [t.key for t in seeds]
    if not seeds:
        return {}
    gens = build.generators(p, seeds)
    return _refill_sources(gens, st.strict_language)


# --- the pool -----------------------------------------------------------------------------------------------------


def weights() -> dict[str, float]:
    return {**get_settings().cfg.mixes.weights, **SESSION_WEIGHTS}


async def absorb(rt: Runtime, results: list[build.GenResult]) -> int:
    """New candidates into the pool: one per song (a song already there adds the generator), library songs marked,
    the mix's filters, its score with the closeness to the taste by sound. Returns how many were added."""
    p = rt.profile
    assert p is not None
    st = rt.state
    for r in results:
        g = st.gens.setdefault(r.name, {"tracks": 0, "seconds": 0.0})
        g["tracks"] += len(r.tracks)
        g["seconds"] = round(g["seconds"] + r.seconds, 2)
        if r.error:
            g["error"], g["off"] = r.error, r.off
    merged = build.merge(results, exact_refs=st.preserve_recordings)
    if not merged:
        return 0
    started = time.perf_counter()
    if st.preserve_recordings:
        await build.link_library(merged)
    if st.unique_recordings or (st.preserve_recordings and not st.strict_language):
        refs = {ref for candidate in merged.values() for ref in (candidate.track.ref, playback_ref(candidate))}
        async with session_scope() as session:
            st.verified_recordings.update(await identities(session, refs))
        st.verified_recordings = dict(list(st.verified_recordings.items())[-4096:])
    by_key = {st.selection_key(c): c for c in st.pool.values()}
    known = st.heard | {st.selection_key(c) for c in st.out.values()}
    fresh: dict[str, build.Cand] = {}
    for c in merged.values():
        key = st.selection_key(c)
        if (have := by_key.get(key) or st.pool.get(c.track.ref)) is not None:
            for g, pos in c.gens.items():
                have.gens[g] = min(have.gens.get(g, pos), pos)
            have.score = build.score(have, weights(), p)
        elif key not in known and c.track.ref not in st.out and c.track.ref not in st.heard:
            fresh[c.track.ref] = c
            by_key[key] = c
    if not fresh:
        return 0
    if not st.preserve_recordings:
        await build.link_library(fresh)
    linked = time.perf_counter()
    cfg = get_settings().cfg.mixes
    unavailable = st.heard_recordings | st.recent_recordings
    kept = [
        c for c in fresh.values()
        if (st.anchor_key is None or playback_ref(c) not in st.heard)
        and not (rt.blocked and rt.blocked(c))
        and (not st.unique_recordings or unavailable.isdisjoint(st.recording_keys(c)))
        and build.keep(c, p, cfg, repeat_days=st.repeat_days)
    ]
    if not isinstance(p, V2Profile):
        await _sound(p, kept)
    if kept and st.strict_language:
        rt.language_scan_done = False
    for c in kept:
        c.score = build.score(c, weights(), p)
        st.pool[c.track.ref] = c
    log.debug("wave enrichment fresh=%d kept=%d library_sql_ms=%.2f total_ms=%.2f",
              len(fresh), len(kept), (linked - started) * 1000, (time.perf_counter() - started) * 1000)
    return len(kept)


async def _sound(p: Profile, cands: list[build.Cand]) -> None:
    """`sim` of new candidates (the embedder); the previews of the best ones without a vector are embedded for the
    picks to come (nothing waits for them). The service down — no audio term."""
    if not cands or not embedder.configured():
        return
    try:
        async with embedder.EmbedderClient() as e:
            sim = await e.similarity([c.key for c in cands], p.vector_profile())
            for c in cands:
                c.sim = sim.scores.get(c.key)
            todo = sorted((c for c in cands if c.key in sim.missing and c.track.source == "dz"),
                          key=lambda c: -build.score(c, weights(), p))[:EMBED_NEW]
            urls = await asyncio.gather(*(build._preview(c.track) for c in todo))
            items = [{"key": c.key, "url": u} for c, u in zip(todo, urls, strict=True) if u]
            if items:
                await e.embed(items)
    except embedder.EmbedderDown as e:
        log.info("wave: embedder unavailable: %s", e)


async def _gather(sid: str, rt: Runtime, gens: list[tuple[str, build.Gen]], enough: Callable[[], bool], *,
                  defer: bool = False) -> None:
    """Runs the generators (a name may repeat: the session's radios); waits for them `wave_wait_s` (or until
    `enough`), absorbing each as it answers. Those still running then join the pool in the background. The caller
    holds the session's lock."""
    if not gens:
        return
    tasks = {asyncio.create_task(build.run_generators({n: f})) for n, f in gens}
    deadline = time.monotonic() + get_settings().wave_wait_s
    pending = tasks
    while pending and not defer:
        done, pending = await asyncio.wait(pending, timeout=max(0.0, deadline - time.monotonic()),
                                           return_when=asyncio.FIRST_COMPLETED)
        if not done:
            break
        await absorb(rt, [r for t in done for r in t.result()])
        if enough():
            break
    for t in pending:
        late = asyncio.create_task(_late(sid, rt, t))
        rt.tasks.add(late)
        late.add_done_callback(rt.tasks.discard)


async def _late(sid: str, rt: Runtime, task: asyncio.Task) -> None:
    try:
        results = await task
        async with rt.lock:
            added = await absorb(rt, results)
            await (rt.save or _save)(sid, rt)
        log.info("wave %s: %s joined later (+%s)", sid, [r.name for r in results], added)
    except asyncio.CancelledError:
        task.cancel()
        raise
    except Exception:
        log.exception("wave %s: a late source failed", sid)


def _track_priority(st: State, candidate: build.Cand) -> tuple[bool, bool, float]:
    cyrillic = bool(st.language_policy and {"ru", "uk", "be", "bg"}.intersection(st.language_policy.languages))
    track = candidate.track
    # Script hints only decide what to verify first.
    return (cyrillic and has_cyrillic(track.title), cyrillic and has_cyrillic(track.artist), candidate.score)


def _ranked_discovery_candidates(st: State) -> list[build.Cand]:
    return sorted(st.pool.values(), key=lambda c: _track_priority(st, c), reverse=True)


def _refill_artists(sid: str, rt: Runtime) -> None:
    st = rt.state
    catalog = svc.deezer
    if (catalog is None or rt.artist_task is not None
            or not (st.strict_language or st.search_continuation or st.mood)):
        return
    primary = [*st.artist_frontier, *(c.track.artist_ref for c in _ranked_discovery_candidates(st)),
               *(c.track.artist_ref for c in st.out.values())]
    def next_roots(refs):
        return list(dict.fromkeys(ref for ref in refs if isinstance(ref, str) and ref.startswith("dz:")
                                  and ref[3:].isdecimal() and ref not in st.expanded_artists))[:3]

    roots = next_roots(primary)
    names = st.artist_hints[:3]
    if not roots and not names:
        return

    async def get_artist(ref: str):
        artist_id = split_ref(ref)[1]
        top, related = await asyncio.gather(catalog.get_artist_top(artist_id, limit=8),
                                           catalog.get_artist_related(artist_id), return_exceptions=True)
        return (top if isinstance(top, list) else [], related if isinstance(related, list) else [])

    async def expand() -> None:
        try:
            matched = await asyncio.gather(*(build.artist_by_name(name) for name in names), return_exceptions=True)
            selected = next_roots([*matched, *roots])
            groups = await asyncio.gather(*(get_artist(ref) for ref in selected))
            async with rt.lock:
                del st.artist_hints[:len(names)]
                st.expanded_artists.update(selected)
                related = build._interleave([artists for _, artists in groups])
                if st.strict_language and {"ru", "uk", "be", "bg"}.intersection(st.language_policy.languages):
                    related.sort(key=lambda artist: not has_cyrillic(artist.name))
                frontier = dict.fromkeys([*st.artist_frontier, *(artist.ref for artist in related)])
                st.artist_frontier = [ref for ref in frontier if ref not in st.expanded_artists][:24]
                tracks = build._interleave([top for top, _ in groups])
                await absorb(rt, [build.GenResult(RELATED_ARTISTS, tracks)])
                await _save(sid, rt)
        except Exception:
            log.exception("wave %s: related artists failed", sid)
        finally:
            rt.artist_task = None

    rt.artist_task = asyncio.create_task(expand())
    rt.tasks.add(rt.artist_task)
    rt.artist_task.add_done_callback(rt.tasks.discard)


def _verify_language(rt: Runtime) -> None:
    st = rt.state
    if (not st.strict_language or get_settings().disable_background or rt.language_scan_done
            or rt.language_task is not None or rt.verified_ahead >= WAVE_AHEAD):
        return

    async def verify() -> None:
        try:
            from app.catalog.lyrics_language import verify_candidates

            candidates = [c for c in _ranked_discovery_candidates(st) if c.track.source == "dz"]
            pool_refs = set(st.pool)
            # Alternate artists near the top so one discography cannot take the whole batch.
            by_artist: dict[str, list[build.Cand]] = {}
            for c in candidates:
                by_artist.setdefault(c.artist, []).append(c)
            candidates = build._interleave(list(by_artist.values()))
            checked = await verify_candidates([c.track for c in candidates], rt.user_id,
                                              local_refs={c.track.ref: playback_ref(c) for c in candidates if c.nd_song_id})
            rt.language_scan_done = checked == 0 and pool_refs == st.pool.keys()
        except Exception:
            log.exception("wave: could not verify candidate languages")
            rt.language_scan_done = True
        finally:
            rt.language_task = None

    rt.language_task = asyncio.create_task(verify())
    rt.tasks.add(rt.language_task)
    rt.language_task.add_done_callback(rt.tasks.discard)


def _refill(sid: str, rt: Runtime) -> None:
    """Top up using the current source, and verify strict-language candidates in parallel."""
    if rt.profile is None:
        return
    _refill_artists(sid, rt)
    _verify_language(rt)
    _refill_mood(sid, rt)
    if rt.refilling or rt.state.search_continuation:
        return
    v2 = isinstance(rt.profile, V2Profile)
    profile = rt.profile
    chosen = []
    if v2:
        pool = [t for t in profile.seeds(get_settings().cfg.mixes.seeds * 4) if t.key not in rt.state.seeds_used]
        if not pool and not rt.state.strict_filters:
            rt.state.seeds_used.clear()
            pool = profile.seeds(get_settings().cfg.mixes.seeds * 4)
        chosen = pool[:REFILL_SEEDS]
        rt.state.seeds_used.extend(t.key for t in chosen)
    gens = {} if v2 else refill_generators(rt.profile, rt.state)
    if not gens and not chosen:
        return
    rt.refilling = True

    async def run() -> None:
        try:
            current = gens
            if v2:
                from app.mixes.taste_select import enrich_selected
                enriched = await enrich_selected(profile, chosen)
                current = _refill_sources(build.generators(profile, enriched), rt.state.strict_language) if enriched else {}
            await asyncio.gather(*(_late(sid, rt, asyncio.create_task(build.run_generators({name: source})))
                                   for name, source in current.items()))
        except Exception:
            log.exception("wave %s: refill failed", sid)
        finally:
            rt.refilling = False

    task = asyncio.create_task(run())
    rt.tasks.add(task)
    task.add_done_callback(rt.tasks.discard)


def _refill_mood(sid: str, rt: Runtime) -> None:
    st = rt.state
    catalog = svc.deezer
    musicbrainz = svc.musicbrainz
    if not st.mood or rt.mood_task is not None:
        return
    mood = st.mood
    initial = not rt.next_mood_catalog
    theme = genres.MOOD_PLAYLISTS.get("sad" if mood == "calm_sad" else mood)
    fetch_theme = (theme and callable(getattr(catalog, "playlist_candidates", None))
                   and time.monotonic() >= rt.next_mood_catalog)
    can_verify = (catalog is not None and musicbrainz is not None and sources.lastfm_configured()
                  and not get_settings().disable_background)

    def unseen_catalog_tracks() -> list[CatalogTrack]:
        return [c.track for c in _ranked_discovery_candidates(st)
                if not c.nd_song_id and c.track.source == "dz" and c.track.ref not in rt.mood_metadata_checked
                and not (c.mood_evidence or {}).get("sources")][:6] if can_verify else []

    if not (initial or fetch_theme or unseen_catalog_tracks()):
        return

    async def run() -> None:
        try:
            if initial or fetch_theme:
                rt.next_mood_catalog = time.monotonic() + 180.
                saved = await moods.saved_candidates(rt.user_id, mood) if initial else []
                if saved:
                    async with rt.lock:
                        await absorb(rt, [build.GenResult("mood_library", saved)])
                        await _save(sid, rt)
                if fetch_theme:
                    tracks = await asyncio.wait_for(catalog.playlist_candidates(theme), timeout=6)
                    async with rt.lock:
                        await absorb(rt, [build.GenResult("mood_playlist", tracks)])
                        await _save(sid, rt)
            tracks = unseen_catalog_tracks()
            if tracks:
                from app.catalog.enrich import enrich_one

                slots = asyncio.Semaphore(3)

                async def verify(candidate: CatalogTrack) -> None:
                    rt.mood_metadata_checked.add(candidate.ref)
                    try:
                        async with slots, asyncio.timeout(5):
                            track = candidate if candidate.isrc else await catalog.get_track(candidate.id)
                            await enrich_one(musicbrainz, track, lastfm=True, include_work=False)
                    except Exception as exc:
                        log.debug("Wave mood metadata for %s unavailable: %s", candidate.ref, type(exc).__name__)

                await asyncio.gather(*(verify(candidate) for candidate in tracks))
                async with rt.lock:
                    async with session_scope() as session:
                        verified = await identities(session, {t.ref for t in tracks})
                    st.verified_recordings.update(verified)
                    await _save(sid, rt)
        except Exception as exc:
            log.debug("Wave mood discovery unavailable: %s", type(exc).__name__)
        finally:
            rt.mood_task = None

    rt.mood_task = asyncio.create_task(run())
    rt.tasks.add(rt.mood_task)
    rt.mood_task.add_done_callback(rt.tasks.discard)


# --- picking --------------------------------------------------------------------------------------------------------


def _center(keys: list[str], vectors: dict[str, list[float]]) -> list[float] | None:
    vs = [vectors[k] for k in keys if vectors.get(k)]
    if not vs:
        return None
    c = [sum(x) / len(vs) for x in zip(*vs, strict=False)]
    n = math.sqrt(sum(x * x for x in c)) or 1.0
    return [x / n for x in c]


def _weighted_center(weights: dict[str, float], vectors: dict[str, list[float]]) -> list[float] | None:
    rows = [(vectors[k], weight) for k, weight in weights.items() if k in vectors and weight > 0]
    if not rows:
        return None
    center = [sum(v[i] * weight for v, weight in rows) for i in range(len(rows[0][0]))]
    norm = math.sqrt(sum(x * x for x in center))
    return [x / norm for x in center] if norm > 1e-12 else None


def _session_weights(st: State, profile: V2Profile) -> None:
    from app.favorites import fold
    from app.mixes.taste_snapshot import Subject

    events, by_id, positives, negative, skips = [], {}, {}, [], {}
    for eid, data in sorted(st.signals.items(), key=lambda x: (x[1]["ts"], x[0])):
        values = {k: data[k] for k in TasteEvent.__dataclass_fields__ if k in data}
        values["ts"] = datetime.fromisoformat(values["ts"])
        values["received_at"] = datetime.fromisoformat(values["received_at"])
        e = TasteEvent(**values)
        t = profile.find(ref=e.ref, nd_song_id=e.nd_song_id)
        key = t.key if t else data["key"]
        events.append(e)
        by_id[eid] = key, data["artist"]
    if profile.continuous:
        events = list(feedback.playback_events(events))
    for e in events:
        key, artist = by_id[e.event_id]
        data = st.signals[e.event_id]
        if e.reverts_event_id:
            continue
        if profile.continuous and e.kind in ("skip", "finish"):
            strength = feedback.signal(e, e.duration_s or data.get("length"),
                                       manual=self_selected(e.context), automatic=recommended(e.context))
            for name in list(skips):
                skips[name] *= .8
            if strength < 0:
                skips[artist] = min(2., skips.get(artist, 0.) - strength)
                if strength <= -.5:
                    negative.append(key)
            elif strength > 0:
                positives[key] = positives.get(key, 0) + strength
        elif e.kind == "finish":
            positives[key] = positives.get(key, 0) + 2
        elif e.kind == "skip" and e.position_s is not None:
            if e.position_s < EARLY_SKIP_S:
                negative.append(key)
                skips[data["artist"]] = skips.get(data["artist"], 0) + 1
            else:
                positives[key] = positives.get(key, 0) + skip_weight(e.position_s, e.duration_s or data.get("length"))
    subjects = [Subject(x.target_type, tuple(x.aliases), x.ref, x.nd_id, x.data or {})
                for x in profile.favorite_states.values()]
    for state in fold(events, subjects).values():
        if not state.liked:
            continue
        key, _ = by_id[state.event.event_id]
        current = profile.find(ref=state.ref, nd_song_id=state.nd_id)
        # A fresh global unlike removes only the session like, never finish/late-skip evidence.
        journalled = any(x.target_type == "track" and
                         ((state.ref and x.ref == state.ref) or (state.nd_id and x.nd_id == state.nd_id))
                         for x in profile.favorite_states.values())
        if not journalled or (current and current.liked):
            positives[key] = positives.get(key, 0) + 1
    explicit = {}
    for e in events:
        if e.kind in ("dislike", "undislike"):
            explicit[by_id[e.event_id][0]] = e
    for key, e in explicit.items():
        if e.kind == "dislike":
            negative.append(key)
            artist = by_id[e.event_id][1]
            skips[artist] = skips.get(artist, 0) + 1
    st.positive_weights = {key: saturation(value) for key, value in positives.items() if value > 0}
    st.pos = list(st.positive_weights)[-SIGNALS_MAX:]
    st.positive_weights = {key: st.positive_weights[key] for key in st.pos}
    st.neg = list(dict.fromkeys(reversed(negative)))[:SIGNALS_MAX]
    st.skips = skips


async def _learn_v2(sid: str, rt: Runtime, events: list[PlayEvent]) -> None:
    st, liked = rt.state, []
    assert isinstance(rt.profile, V2Profile)
    for e in events:
        if e.user_id != rt.user_id or not e.event_id or e.event_id in st.seen:
            continue
        # Future/delayed events remain unconsumed until their occurrence time arrives.
        if e.ts > utcnow() or (e.client or "").lower().endswith("-debug"):
            continue
        st.seen.add(e.event_id)
        if (e.target_type or "track") != "track":
            continue
        matched = _match(st, e.ref, e.nd_song_id, e.playback_id)
        if matched is None:
            old = next((d for d in reversed(list(st.signals.values())) if
                        (e.ref and d.get("ref") == e.ref) or
                        (e.nd_song_id and d.get("nd_song_id") == e.nd_song_id)), None)
            if old is None:
                continue
            matched = "signal", Played(old["ref"], old.get("nd_song_id"), old["key"], old["artist"],
                                        bool(old.get("familiar")), track=old.get("track"))
        x = matched[1]
        if isinstance(x, build.Cand):
            x = _start(st, x, e.playback_id) if e.kind in PLAY_KINDS else _as_played(x)
        if e.kind in ("skip", "finish"):
            x.kind, x.position_s = e.kind, e.position_s
        values = {k: getattr(e, k) for k in TasteEvent.__dataclass_fields__}
        values["ts"], values["received_at"] = e.ts.isoformat(), e.received_at.isoformat()
        st.signals[e.event_id] = {**values, "key": x.key, "artist": x.artist,
                                  "length": (x.track or {}).get("duration_s"), "track": x.track,
                                  "familiar": x.familiar}
        if e.kind in ("finish", "like") and not e.reverts_event_id:
            liked.append(x)
            if e.kind == "finish":
                await _download(sid, rt, x)
    _session_weights(st, rt.profile)
    radios = []
    for x in liked:
        if x.ref not in st.radios and x.track:
            st.radios.append(x.ref)
            track = CatalogTrack.model_validate(x.track)
            radios.append((SESSION_RADIO, lambda track=track: radio_of(track)))
    await _gather(sid, rt, radios, lambda: False)


def value(c: build.Cand, st: State, vectors: dict[str, list[float]], pos: list[float] | None,
          neg: list[float] | None, queued: bool = False, maturity: float = 1.0) -> float:
    """The mix's score, minus the session's early skips of the artist, plus closeness by sound to what the session
    liked minus to what it skipped."""
    tuning = st.tuning
    audio = tuning.audio_weight if tuning else 1.0
    session = tuning.session_weight if tuning else 1.0
    v = (c.score + (audio - 1) * build.SIM_WEIGHT * maturity * (c.sim or 0)
         - session * SKIP_ARTIST_PENALTY * st.skips.get(c.artist, 0) + (QUEUED_BONUS if queued else 0.0))
    if st.search_continuation and st.anchor_key and st.seed_artist:
        if c.artist == st.seed_artist:
            v += SEARCH_ARTIST_BONUS
        elif RELATED_ARTISTS in c.gens:
            v += SEARCH_RELATED_BONUS
    vec = vectors.get(c.key)
    if vec is not None:
        if st.anchor_key:
            v += audio * ANCHOR_WEIGHT * max(0.0, build._cos(vec, vectors.get(st.anchor_key)))
        if st.taste_model == "v2":
            nearest = max((max(0.0, build._cos(vec, vectors.get(key))) for key in st.neg), default=0.0)
            v += audio * session * SOUND_WEIGHT * (build._cos(vec, pos) - .5 * nearest)
        else:
            v += audio * session * SOUND_WEIGHT * (build._cos(vec, pos) - build._cos(vec, neg))
    return v


def pick(st: State, p: Profile, mode: str, vectors: dict[str, list[float]], n: int = BATCH,
         queued: set[str] = frozenset(), first: build.Cand | None = None,
         values: dict[str, float] | None = None, excluded: set[str] = frozenset(),
         preceding: tuple[str, ...] = (), previous_key: str | None = None,
         preferences: dict[str, float] | None = None,
         candidates: list[build.Cand] | None = None) -> list[build.Cand]:
    """The next `n`: the best by `value` keeping the mode's familiar share, an artist at most once in `ARTIST_GAP`
    tracks (counting the played ones; the artist of a wave by an artist — once in `SEED_ARTIST_GAP`). If necessary
    the gap gives way, with consecutive tracks by the same artist allowed only in a strict language wave. «Не нравится» set since the candidate came in drops it. `queued` — refs the client has ahead already.
    `values` gets the `value` of every candidate ranked, by ref (the analytics of `wave_items`)."""
    pos = _weighted_center(st.positive_weights, vectors) if st.taste_model == "v2" else _center(st.pos, vectors)
    neg = None if st.taste_model == "v2" else _center(st.neg, vectors)
    if candidates is None:
        candidates = [*st.out.values(), *st.pool.values()]
    pool = [c for c in candidates if c is not first and c.track.ref not in excluded and not _disliked(c, p)]
    maturity = p.maturity if isinstance(p, V2Profile) else 1.0
    vals = {id(c): value(c, st, vectors, pos, neg, c.track.ref in queued, maturity) for c in pool}
    if preferences:
        for c in pool:
            vals[id(c)] += preferences.get(c.track.ref, 0)
    if values is not None:
        values.update((c.track.ref, vals[id(c)]) for c in pool)
    ranked = sorted(pool, key=lambda c: -vals[id(c)])
    if st.unique_recordings:
        keys = {id(c): st.recording_keys(c) for c in pool}
        if first is not None:
            seed_keys = st.recording_keys(first)
            ranked = [c for c in ranked if seed_keys.isdisjoint(keys[id(c)])]
    share = build.MODES.get(mode, build.MODES["normal"])
    tuning = st.tuning
    exact_novelty = tuning is not None and tuning.novelty is not None
    if exact_novelty:
        share = 1 - tuning.novelty
    gap_size = tuning.artist_gap if tuning else ARTIST_GAP
    continuity = CONTINUITY_WEIGHT * (tuning.audio_weight if tuning else 1)
    known_artists = set(p.artists) | set(p.artist_listens) if tuning and tuning.new_artists is not None else set()
    def familiar(candidate):
        if not exact_novelty:
            return candidate.familiar
        return p.known(ref=candidate.track.ref, nd_song_id=candidate.nd_song_id) or p.known(ref=st.selection_key(candidate))
    out: list[build.Cand] = [first] if first is not None else []
    recent = [x.artist for x in st.played] + list(preceding)
    if st.search_continuation and st.anchor_key and st.seed_artist and first is None:
        # The client plays the anchor outside the session. Count it for spacing
        # without recording a synthetic play or changing the user's history.
        recent.insert(0, st.seed_artist)
    previous_key = previous_key or (st.played[-1].key if st.played else None)
    while len(out) < n and ranked:
        anchor = vectors.get(out[-1].key if out else previous_key)
        ranked.sort(key=lambda c: -(vals[id(c)] + continuity *
                    max(0.0, build._cos(vectors.get(c.key), anchor))))
        seq = recent + [c.artist for c in out]
        gap = set(seq[-(gap_size - 1):])
        seed_gap = set(seq[-(min(gap_size, SEED_ARTIST_GAP) - 1):])
        total, fam = st.started + len(out), st.started_familiar + sum(c.familiar for c in out)
        if exact_novelty:
            total, fam = len(out), sum(familiar(candidate) for candidate in out)
        want_fam = fam + 1 <= share * (total + 1) + 0.5
        ok = [c for c in ranked if c.artist not in (seed_gap if c.artist == st.seed_artist else gap)]
        best = None
        if tuning and tuning.new_artists is not None:
            new = sum(c.artist not in known_artists for c in out)
            want_new = new + 1 <= tuning.new_artists * (len(out) + 1) + 0.5
            best = (next((c for c in ok if familiar(c) == want_fam and (c.artist not in known_artists) == want_new), None)
                    or next((c for c in ok if (c.artist not in known_artists) == want_new), None))
        best = (best or next((c for c in ok if familiar(c) == want_fam), None) or (ok[0] if ok else None)
                or next((c for c in ranked if not seq or c.artist != seq[-1]), None))
        if best is None:
            if not (st.strict_filters or st.search_continuation):
                break
            best = ranked[0]
        ranked.remove(best)
        out.append(best)
        if st.unique_recordings:
            played_keys = keys[id(best)]
            ranked = [c for c in ranked if played_keys.isdisjoint(keys[id(c)])]
        elif st.preserve_recordings:
            key = st.selection_key(best)
            ranked = [candidate for candidate in ranked if st.selection_key(candidate) != key]
    return out


def _disliked(c: build.Cand, p: Profile) -> bool:
    t = c.track
    return p.disliked(ref=t.ref if t.source in ("dz", "file") else None, nd_song_id=c.nd_song_id, artist=t.artist,
                      artist_ref=t.artist_ref)


async def _vectors(rt: Runtime, eligible: list[build.Cand] | None = None) -> dict[str, list[float]]:
    """Vectors of the best candidates and of the session's likes and skips (asked once, missing ones again a minute
    later)."""
    st = rt.state
    extra_keys = [*st.pos, *st.neg, *(x.key for x in st.played[-1:])]
    if st.anchor_key:
        extra_keys.append(st.anchor_key)
    if st.taste_model == "v2":
        from app.mixes.taste_select import geometry_scores
        p = rt.profile
        assert isinstance(p, V2Profile)
        candidates = eligible if eligible is not None else [*st.out.values(), *st.pool.values()]
        signature = (rt.profile_until, frozenset((c.track.ref, c.key) for c in candidates), frozenset(extra_keys))
        if rt.vector_signature != signature or time.monotonic() >= rt.vector_until:
            rt.vectors = await geometry_scores(p, candidates, extra_keys, reuse_space=True, vector_limit=VECTORS_TOP)
            rt.vector_signature = signature
            rt.vector_until = time.monotonic() + 4
            st.space = {"model": p.geometry.model, "space_id": p.geometry.space_id,
                        "dim": p.geometry.dim} if p.geometry else None
            for c in candidates:
                c.score = build.score(c, weights(), p)
        if p.geometry:
            _queue_preview_analysis(rt, candidates)
        return rt.vectors
    if not embedder.configured() or not (st.pos or st.neg or st.anchor_key):
        return rt.vectors
    best = sorted([*st.out.values(), *st.pool.values()], key=lambda c: -c.score)[:VECTORS_TOP]
    now = time.monotonic()
    keys = [k for k in dict.fromkeys([*extra_keys, *(c.key for c in best)])
            if k not in rt.vectors and rt.asked.get(k, 0) < now - ASK_AGAIN_S]
    if keys:
        try:
            async with embedder.EmbedderClient() as e:
                rt.vectors.update(await e.vectors(keys))
        except embedder.EmbedderDown as e:
            log.info("wave: no vectors: %s", e)
        for k in keys:
            rt.asked[k] = now
    return rt.vectors


def _queue_preview_analysis(rt: Runtime, candidates: list[build.Cand]) -> None:
    if rt.analysis_task and not rt.analysis_task.done():
        return
    now = time.monotonic()
    rt.asked = {key: timestamp for key, timestamp in rt.asked.items() if now - timestamp < ASK_AGAIN_S}
    todo = sorted((c for c in candidates if c.sim is None and c.track.source == "dz" and c.key not in rt.asked),
                  key=lambda c: -c.score)[:EMBED_NEW]
    if not todo:
        return
    rt.asked.update((c.key, now) for c in todo)

    async def submit():
        semaphore = asyncio.Semaphore(6)

        async def preview(candidate):
            async with semaphore:
                return await build._preview(candidate.track)

        try:
            async with asyncio.timeout(25):
                urls = await asyncio.gather(*(preview(candidate) for candidate in todo))
                items = [{"key": c.key, "url": url} for c, url in zip(todo, urls, strict=True) if url]
                if items:
                    async with embedder.EmbedderClient() as client:
                        await client.embed(items)
        except (embedder.EmbedderDown, TimeoutError):
            log.debug("wave: preview analysis unavailable")

    rt.analysis_task = asyncio.create_task(submit())


# --- the session's events ----------------------------------------------------------------------------------------


def _match(st: State, ref: str | None, nd: str | None,
           playback_id: str | None = None) -> tuple[str, build.Cand | Played] | None:
    """The handed out track an event names (by its ref or Navidrome song; `nd:<song>` refs too)."""
    if ref and ref.startswith("nd:"):
        ref, nd = None, nd or ref[3:]
    if playback_id:
        for x in reversed(st.played):
            if x.playback_id == playback_id and ((ref and x.ref == ref) or (nd and x.nd_song_id == nd)):
                return "played", x
    for c in st.out.values():
        if (ref and c.track.ref == ref) or (nd and c.nd_song_id == nd):
            return "out", c
    for x in reversed(st.played):
        if (ref and x.ref == ref) or (nd and x.nd_song_id == nd):
            return "played", x
    return None


def _start(st: State, c: build.Cand, playback_id: str | None = None) -> Played:
    st.out.pop(c.track.ref, None)
    st.pool.pop(c.track.ref, None)
    x = _as_played(c)
    x.playback_id = playback_id
    st.played = [*st.played, x][-HISTORY_MAX:]
    st.mark_heard(c)
    st.started += 1
    st.started_familiar += c.familiar
    return x


def _signal(keys: list[str], key: str) -> None:
    if key in keys:
        keys.remove(key)
    keys.append(key)
    del keys[:-SIGNALS_MAX]


def _as_played(c: build.Cand) -> Played:
    return Played(ref=c.track.ref, nd_song_id=c.nd_song_id, key=c.key, artist=c.artist, familiar=c.familiar,
                  track=c.track.model_dump(mode="json"))


def clear_language(label: vocal.VocalObservation) -> str | None:
    if label.language_confidence >= vocal.MIN_CONFIDENCE and len(label.vocal_languages) == 1:
        return label.vocal_languages[0]
    return None


async def _learn_language(sid: str, rt: Runtime, events: list[PlayEvent]) -> None:
    st = rt.state
    policy = st.language_policy
    if policy is None or policy.mode != "auto" or policy.languages:
        return
    refs = []
    for event in events:
        if (event.kind not in ("select", "replay") or event.session_id != sid or event.user_id != rt.user_id
                or not event.event_id or event.event_id in st.seen or event.ts > utcnow()):
            continue
        st.seen.add(event.event_id)
        if found := _match(st, event.ref, event.nd_song_id):
            item = found[1]
            refs.append(f"nd:{item.nd_song_id}" if item.nd_song_id else
                        item.ref if isinstance(item, Played) else item.track.ref)
    if not refs:
        return
    labels = await vocal.observations(rt.user_id, set(refs))
    for ref in refs:
        if language := clear_language(labels.get(ref, vocal.UNKNOWN)):
            if st.language_choices and st.language_choices[-1][0] == ref:
                continue
            st.language_choices = [*st.language_choices[-1:], (ref, language)]
            if st.language_anchor is None or [code for _, code in st.language_choices] == [language, language]:
                st.language_anchor = language


async def learn(sid: str, rt: Runtime, events: list[PlayEvent]) -> None:
    """What the session's events say: starts, early skips, likes, tracks played to the end."""
    await _learn_language(sid, rt, events)
    events = [e for e in events if e.kind not in RECOMMENDATION_EVENT_KINDS]
    if rt.state.taste_model == "v2":
        await _learn_v2(sid, rt, events)
        return
    st = rt.state
    liked: list[Played] = []
    for e in events:
        if e.event_id and e.event_id in st.seen:
            continue
        if e.event_id:
            st.seen.add(e.event_id)
        if (e.target_type or "track") != "track" or e.reverts_event_id:
            continue  # Typed subjects and causal rollbacks are journal data, not a track playback signal.
        m = _match(st, e.ref, e.nd_song_id, e.playback_id)
        if m is None:
            continue
        x = m[1]
        if isinstance(x, build.Cand):  # handed out: it starts now (a ♥ of a track ahead doesn't start it)
            x = _start(st, x, e.playback_id) if e.kind in PLAY_KINDS else _as_played(x)
        if e.kind in ("skip", "finish"):
            x.kind, x.position_s = e.kind, e.position_s
        if (e.kind == "skip" and (e.position_s or 0) < EARLY_SKIP_S) or e.kind == "dislike":
            st.skips[x.artist] = st.skips.get(x.artist, 0) + 1
            _signal(st.neg, x.key)
            if x.key in st.pos:
                st.pos.remove(x.key)
        elif e.kind in ("finish", "like"):
            _signal(st.pos, x.key)
            if x.key in st.neg:
                st.neg.remove(x.key)
            liked.append(x)
            if e.kind == "finish":
                await _download(sid, rt, x)
    radios: list[tuple[str, build.Gen]] = []
    for x in liked:
        if x.ref in st.radios or not x.track:
            continue
        st.radios.append(x.ref)
        t = CatalogTrack.model_validate(x.track)
        radios.append((SESSION_RADIO, lambda t=t: radio_of(t)))
    await _gather(sid, rt, radios, lambda: False)


async def _download(sid: str, rt: Runtime, x: Played) -> None:
    """A track played to its end that the library lacks: a quiet download (`query_json.wave`), unless one is under
    way already (the ♥ one, another session's)."""
    from app.jobs.downloads import query_from_track

    st = rt.state
    if not rt.download_finished or x.nd_song_id or not x.track or x.ref in st.downloads or not x.ref.startswith("dz:"):
        return
    st.downloads.append(x.ref)
    t = CatalogTrack.model_validate(x.track)
    async with session_scope() as s:
        active = (await s.execute(select(DownloadItem.id).where(
            DownloadItem.status.in_(ACTIVE_STATUSES),
            func.json_extract(DownloadItem.query_json, "$.meta.track_ref") == x.ref).limit(1))).scalar_one_or_none()
        if active is not None:
            return
        from app.library.owned import find_existing

        if await find_existing(s, artist=t.artist, title=t.title, duration_s=t.duration_s, isrc=t.isrc,
                               deezer_track_id=t.id) is not None:
            return
        row = await s.get(WaveSession, sid)
        if row is None:
            return
        if row.batch_id is None:
            batch = DownloadBatch(user_id=rt.user_id, origin="wave", title="Моя волна")
            s.add(batch)
            await s.flush()
            row.batch_id = batch.id
        item = DownloadItem(batch_id=row.batch_id, user_id=rt.user_id, query_json={
            "query": query_from_track(t).model_dump(),
            "meta": {"track_ref": x.ref, "deezer_track_id": t.id, "artists": t.artists or [t.artist]},
            "wave": {"session": sid}})
        s.add(item)
        await s.flush()
        await enqueue(s, "download_item", {"item_id": item.id})
    notify()
    log.info("wave %s: played to the end, downloading %s — %s", sid, t.artist, t.title)


async def record(s: AsyncSession, sid: str, user_id: int, raw: list[Any]):
    """The session's events into the listening history (`play_events`, context `wave:<id>`); one the client stored
    already through `/api/plays/events` (the same `event_id`) gets that context. Returns the stored events too."""
    from app.plays import record_events

    context = f"wave:{sid}"
    events = [{**x, "context": context} if isinstance(x, dict) else x for x in raw]
    out = await record_events(s, user_id, events)
    ids = [x["event_id"] for x in events if isinstance(x, dict) and isinstance(x.get("event_id"), str)]
    rows: list[PlayEvent] = []
    if ids:
        await s.execute(update(PlayEvent).where(PlayEvent.user_id == user_id, PlayEvent.event_id.in_(ids),
                        or_(PlayEvent.context.is_(None), ~PlayEvent.context.like("wave:%"), PlayEvent.context == context))
                        .values(context=context))
        rows = list((await s.execute(select(PlayEvent).where(PlayEvent.user_id == user_id,
                                                             PlayEvent.event_id.in_(ids), PlayEvent.context == context)
                                     .order_by(PlayEvent.ts, PlayEvent.id))).scalars())
    return out, rows


# --- the API's two calls --------------------------------------------------------------------------------------------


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


def playback_ref(candidate: build.Cand) -> str:
    return f"nd:{candidate.nd_song_id}" if candidate.nd_song_id else candidate.track.ref


def _batch(sid: str, rt: Runtime, seed: dict[str, Any] | None, tracks: list[build.Cand], recorded=None) -> Batch:
    policy = rt.state.language_policy
    pending = any(not task.done() for task in rt.tasks)
    observations = {c.track.ref: rt.state.offered_languages[c.track.ref] for c in tracks
                    if c.track.ref in rt.state.offered_languages}
    deficit = "language_candidates_exhausted" if (
        policy and policy.mode == "strict" and len(tracks) < BATCH and not pending
    ) else None
    if rt.state.tuning and rt.state.tuning.strict_genre and len(tracks) < BATCH and not pending:
        deficit = "genre_candidates_exhausted"
    if rt.state.mood and len(tracks) < BATCH and not pending:
        deficit = "mood_candidates_exhausted"
    rule_version = "v3-wave-1" if rt.state.tuning or rt.state.preset_id or policy or rt.state.mood else rt.state.taste_model
    if rt.state.mood:
        rule_version = moods.VERSION
    if isinstance(rt.profile, V2Profile) and rt.profile.continuous:
        rule_version += "-continuous"
    return Batch(sid, title_of(seed), rt.mode, seed, tracks, pending, recorded, policy, observations, deficit,
                 rt.state.mood, rt.state.buffer_revision, rt.state.preset_id, rt.state.preset_revision,
                 rule_version, rt.state.last_request_id, bool(rt.state.tuning and rt.state.tuning.strict_genre),
                 {c.track.ref: rt.state.last_features.get(c.track.ref, {}) for c in tracks}, rt.state.taste_model)


async def _artist_songs(nd, artist_id: str, name: str) -> list[CatalogTrack]:
    """The Navidrome artist's songs, as catalog-like tracks (their Deezer record when the Hub has one)."""
    artist = await nd.get_artist(artist_id)
    albums = [a["id"] for a in artist.get("album") or [] if a.get("id")][:ARTIST_ALBUMS_MAX]
    found = await asyncio.gather(*(nd.get_album(a) for a in albums), return_exceptions=True)
    key = artist_key(name)
    songs: dict[str, dict[str, Any]] = {}
    for album in found:
        if isinstance(album, BaseException):
            continue
        for x in album.get("song") or []:
            ids = {x.get("artistId"), *(a.get("id") for a in x.get("artists") or [])}
            if x.get("id") and (artist_id in ids or artist_key(x.get("artist")) == key):
                songs.setdefault(x["id"], x)
    picked = random.sample(list(songs), min(ARTIST_SONGS_MAX, len(songs)))
    async with session_scope() as s:
        rows = {t.nd_song_id: t for t in (await s.execute(select(Track).where(Track.nd_song_id.in_(picked)))).scalars()}
    out = []
    for sid in picked:
        if (t := rows.get(sid)) is not None:
            out.append(library_track(t))
        else:
            x = songs[sid]
            out.append(CatalogTrack(ref=f"nd:{sid}", source="nd", id=sid, title=x.get("title") or "",
                                    artist=x.get("artist") or name, artists=[x.get("artist") or name],
                                    album_title=x.get("album"), duration_s=x.get("duration")))
    return out


async def _catalog_artist(name: str, songs: list[CatalogTrack]) -> str | None:
    """The Deezer artist of a library artist: from a song's catalog record, else the search by the exact name."""
    if svc.deezer is None:
        return None
    key = artist_key(name)
    for t in songs:
        if t.source == "dz" and (full := await catalog_track(t.ref)) is not None and full.artist_ref                 and artist_key(full.artist) == key:
            return full.artist_ref
    try:
        found = await svc.deezer.search(name, kinds=("artist",), limit=5)
    except Exception as e:  # The wave goes on with the library songs.
        log.warning("wave: Deezer artist search %r failed: %s", name, e)
        return None
    return next((a.ref for a in found.artists if artist_key(a.name) == key), None)


async def _seed(seed: dict[str, Any], user: User | None = None) -> tuple[CatalogTrack | None, dict[str, Any] | None]:
    """The track or the artist a wave starts from."""
    if seed.get("by_artist"):
        nd_id = seed.get("nd_song_id")
        ref = seed.get("ref") or ""
        if ref.startswith("nd:"):
            nd_id = ref[3:]
        if nd_id and user is not None:
            from app.auth import user_navidrome

            nd = user_navidrome(user)
            try:
                artist_id = (await nd.get_song(nd_id)).get("artistId")
            except Exception as e:
                raise WaveError(404, "Исполнитель трека не найден") from e
            finally:
                await nd.aclose()
            if artist_id:
                return await _seed({"nd_artist_id": artist_id}, user)
        elif ref.startswith("dz:"):
            track = await catalog_track(ref)
            if track and track.artist_ref:
                return await _seed({"artist_ref": track.artist_ref}, user)
        raise WaveError(404, "Исполнитель трека не найден")
    if nd := seed.get("nd_song_id"):
        async with session_scope() as s:
            t = (await s.execute(select(Track).where(Track.nd_song_id == nd).limit(1))).scalar_one_or_none()
            lt = library_track(t) if t is not None else None
        if lt is None:
            raise WaveError(404, "Песни нет в библиотеке")
        if lt.source == "dz" and (full := await catalog_track(lt.ref)) is not None:
            lt = full  # the artist's ref for its radio
        return lt, None
    if ref := seed.get("ref"):
        if ref.startswith("nd:"):
            return await _seed({"nd_song_id": ref[3:]}, user)
        if ref.startswith("file:"):
            from app import listen

            c = await listen.file_candidate(ref)
            if c is None or not c.artist.strip() or not c.title.strip():
                raise WaveError(404, "Файл не найден: повторите поиск")
            return CatalogTrack(ref=ref, source="file", id=c.provider_id, title=c.title, artist=c.artist,
                                artists=[c.artist], album_title=c.album, duration_s=c.duration_s,
                                explicit=c.explicit, cover_url=c.cover_url, cover_small_url=c.cover_url), None
        if not ref.startswith("dz:") or (t := await catalog_track(ref)) is None:
            raise WaveError(404, "Трек не найден в каталоге")
        return t, None
    if (ref := seed.get("artist_ref")) and svc.deezer is not None:
        try:
            a = await svc.deezer.get_artist(split_ref(ref)[1])
        except Exception as e:
            raise WaveError(404, "Исполнитель не найден") from e
        return None, {"ref": a.ref, "name": a.name}
    if (nd_id := seed.get("nd_artist_id")) and user is not None:
        from app.auth import user_navidrome

        nd = user_navidrome(user)
        try:
            name = (await nd.get_artist(nd_id)).get("name")
            if not name:
                raise WaveError(404, "Исполнитель не найден")
            songs = await _artist_songs(nd, nd_id, name)
        except WaveError:
            raise
        except Exception as e:
            raise WaveError(404, "Исполнитель не найден") from e
        finally:
            await nd.aclose()
        return None, {"ref": await _catalog_artist(name, songs), "name": name, "nd_artist_id": nd_id, "songs": songs}
    raise WaveError(400, "Нужен ref, nd_song_id, artist_ref или nd_artist_id")


async def clear_old(s: AsyncSession, now: datetime | None = None) -> int:
    """Sessions not asked for `KEEP`: their state becomes a summary (`CLEARED_KEYS`; the pool, the queue and the
    played tracks are heavy and no longer needed), the row and its `wave_items` stay for the history. Over already
    (`IDLE`): such a session answers 404 as before. Returns how many were cleared."""
    now = now or utcnow()
    rows = list((await s.execute(select(WaveSession).where(WaveSession.updated_at < now - KEEP,
                                                           WaveSession.cleared_at.is_(None)))).scalars())
    for row in rows:
        old = row.state_json or {}
        row.state_json = {"cleared": True, **{k: old[k] for k in CLEARED_KEYS if k in old}}
        row.cleared_at = now
        if (rt := _rt.pop(row.id, None)) is not None:
            for t in rt.tasks:
                t.cancel()
    return len(rows)


async def start(user: User, seed: dict[str, Any] | None, mode: str | None, *, origin: str | None = None,
                client: str | None = None, restart_of: str | None = None,
                request: dict[str, Any] | None = None, language_policy: vocal.LanguagePolicy | None = None,
                mood: WaveMood | None = None, seed_as_anchor: bool = False,
                preset_id: str | None = None, preset_revision: int | None = None,
                tuning: WaveTuning | None = None) -> Batch:
    """A new session. `origin`, `client`, `restart_of` and `request` (the start's body as it came) are kept for the
    analytics. A search launch with a playing seed respects the explicit track selection."""
    from app.mixes.core import settings_of

    cfg = get_settings().cfg.mixes
    search = origin == "search"
    if search:
        if not seed or seed.get("by_artist") or not (seed.get("ref") or seed.get("nd_song_id")):
            raise WaveError(422, "Для продолжения поиска нужен выбранный трек")
        mode, language_policy, mood, tuning = "normal", None, None, None
        preset_id = preset_revision = None
    taste_model = "v2" if preset_id or tuning else cfg.taste_model
    async with session_scope() as s:
        await clear_old(s)
        mode = mode or (await settings_of(s, user.id)).mode
    seed_track, seed_artist = await _seed(seed, user) if seed else (None, None)
    seed_json = ({"ref": seed_track.ref, "artist": seed_track.artist, "title": seed_track.title} if seed_track
                 else {k: v for k, v in (("artist_ref", seed_artist.get("ref")), ("artist", seed_artist["name"]),
                                         ("nd_artist_id", seed_artist.get("nd_artist_id"))) if v}
                 if seed_artist else None)
    strict = language_policy is not None and language_policy.mode == "strict"
    local = await vocal.library_candidates(user.id, language_policy) if strict else []
    if tuning and tuning.strict_genre and not seed:
        wanted = {genres.normalize(tag) for tag in tuning.genres}
        if strict:
            tags = await genres.evidence({track.ref for track in local})
            local = [track for track in local if genres.expand(tags.get(track.ref, set())) & wanted]
        else:
            local = await genres.library_candidates(wanted)
    if mood and not seed and not strict and not (tuning and tuning.strict_genre):
        local = await moods.library_candidates(mood)
    state = State(taste_model=taste_model, language_policy=language_policy, mood=mood,
                  preset_id=preset_id, preset_revision=preset_revision, tuning=tuning,
                  unique_recordings=True, search_continuation=search,
                  artist_frontier=[seed_track.artist_ref] if seed_track and seed_track.artist_ref else [])
    # Even recently heard records are useful starting points for discovering singers
    # in the requested language. Their recording keys remain excluded from playback.
    hints = [track.artist for track in local if track.artist]
    if search and seed_track and not seed_track.artist_ref and seed_track.artist:
        hints.append(seed_track.artist)
    state.artist_hints = list(dict.fromkeys(hints))
    async with session_scope() as s:
        state.recent_recordings = await _recent_wave_recordings(s, user.id, state.repeat_days)
    rt = Runtime(user_id=user.id, mode=mode, state=state)
    profile = await _profile(rt, user)
    seeds: list[TasteTrack] = []
    local_first = seed is None and bool(local)
    if seed_track is None and seed_artist is None:
        if local_first and isinstance(profile, V2Profile):
            from app.mixes.taste_select import select_profile_seeds

            seeds = [track for track in select_profile_seeds(profile, cfg.seeds) if track.artist and track.title]
        elif isinstance(profile, V2Profile):
            from app.mixes.taste_select import seeds as select_seeds
            seeds = await select_seeds(profile, cfg.seeds)
        else:
            seeds = profile.seeds(cfg.seeds) or await build.cold_seeds(profile, cfg.seeds)
        if not seeds and not strict and not local_first and not profile.empty:
            seeds = [t for t in profile.tracks.values()
                     if t.nd_song_id and t.score > 0 and t.artist and t.title][:cfg.seeds]
        if (profile.empty or not seeds) and not strict and not local_first and not mood:
            raise WaveError(409, "Волне не от чего оттолкнуться: послушайте что-нибудь или выберите исполнителей")
    sid = uuid.uuid4().hex[:16]
    rt.state.seeds_used = [t.key for t in seeds]
    if language_policy and language_policy.mode == "auto" and not language_policy.languages and seeds:
        refs = {f"nd:{t.nd_song_id}" if t.nd_song_id else t.ref for t in seeds[:4]} - {None}
        labels = await vocal.observations(user.id, refs)
        languages = [code for label in labels.values() if (code := clear_language(label))]
        for language in set(languages):
            if languages.count(language) >= 2 and languages.count(language) * 2 > len(languages):
                rt.state.language_anchor = language
    if seed_artist:
        rt.state.seed_artist = artist_key(seed_artist["name"])
    elif search and seed_track:
        rt.state.seed_artist = artist_key(seed_track.artist)
    async with rt.lock:
        first = None
        if seed_track is not None:
            first = build.Cand(track=seed_track, gens={"seed": 0})
            await build.link_library({seed_track.ref: first})
            if language_policy is not None or mood or seed_as_anchor or search:
                explicit_ref = (seed or {}).get("ref") or ""
                explicit_nd = (seed or {}).get("nd_song_id") or (explicit_ref[3:] if explicit_ref.startswith("nd:") else None)
                if explicit_nd:
                    if first.nd_song_id != explicit_nd:
                        first.library_track_id = None
                    first.nd_song_id = explicit_nd
            if _disliked(first, profile):
                if not seed_as_anchor and origin != "search":
                    first = None
            else:
                first.familiar = build.keep(first, profile, cfg) and first.familiar
                first.score = build.score(first, weights(), profile)
        if first is not None and language_policy is not None and (
            (strict and not seed_as_anchor) or (language_policy.mode == "auto" and not language_policy.languages)
        ):
            ref = playback_ref(first)
            label = (await vocal.observations(user.id, {ref})).get(ref, vocal.UNKNOWN)
            if not language_policy.accepts(label):
                raise WaveError(409, "language_seed_mismatch")
            if language_policy.mode == "auto":
                rt.state.language_anchor = clear_language(label)
        if first is not None:
            rt.state.mark_heard(first)  # the radios' copies of the seed stay out
            if seed_as_anchor or search:
                rt.state.anchor_key = first.key
                rt.state.heard.update({first.track.ref, playback_ref(first)})
            if seed_as_anchor:
                first = None
        async with session_scope() as s:
            s.add(WaveSession(id=sid, user_id=user.id, mode=mode, seed_json=seed_json, state_json={}, origin=origin,
                              client=client, restart_of=restart_of, taste_model=taste_model, request_json=request))
        _rt[sid] = rt
        started = time.perf_counter()
        if local_first:
            source = LANGUAGE_LIBRARY if strict else GENRE_LIBRARY if tuning and tuning.strict_genre else "mood_library"
            await absorb(rt, [build.GenResult(source, local)])
        if seeds or seed_track is not None or seed_artist is not None:
            retrievers = list(generators(profile, seed_track, seed_artist, seeds).items())
            if search and seed_track and svc.deezer is not None:
                async def anchor_artist_top() -> list[CatalogTrack]:
                    ref = seed_track.artist_ref or await build.artist_by_name(seed_track.artist)
                    if not ref or not ref.startswith("dz:"):
                        return []
                    return await svc.deezer.get_artist_top(split_ref(ref)[1], limit=10)

                retrievers.insert(0, (ARTIST_SONGS, anchor_artist_top))
            await _gather(sid, rt, retrievers,
                          lambda: (not strict or local_first) and len(rt.state.pool) >= BATCH,
                          defer=local_first and bool(rt.state.pool))
        if strict and not local_first:
            await absorb(rt, [build.GenResult(LANGUAGE_LIBRARY, local)])
        if not rt.state.pool and not seed and not state.strict_filters:
            liked = sorted((t for t in profile.tracks.values() if t.nd_song_id and t.score > 0),
                           key=lambda t: -t.score)
            fallback = [track.model_copy(update={"ref": f"nd:{t.nd_song_id}", "source": "nd", "id": t.nd_song_id})
                        for t in liked[:200] if (track := build.taste_track(t)) is not None]
            await absorb(rt, [build.GenResult("favorites", fallback)])
        log.debug("wave retrieval model=%s pool=%d pending=%d elapsed_ms=%.2f",
                  taste_model, len(rt.state.pool), len(rt.tasks), (time.perf_counter() - started) * 1000)
        tracks = await _hand_out(sid, rt, set(), first)
        if rt.state.strict_filters:
            rt.strict_short = len(tracks) < BATCH
        if ((strict or mood) and rt.verified_ahead < WAVE_AHEAD) or search or (seed_as_anchor and len(tracks) < BATCH):
            _refill(sid, rt)
        return _batch(sid, rt, seed_json, tracks)


async def next_batch(user: User, sid: str, played: list[Any], queued: list[str], *, append: bool = False,
                     buffer_revision: int | None = None, request_id: str | None = None) -> Batch:
    rt = await _runtime(sid, user)
    st = rt.state
    strict = st.strict_language
    pending = {task for task in rt.tasks if not task.done()}
    current_revision = buffer_revision is None or buffer_revision == st.buffer_revision
    waiting_for_candidates = rt.strict_short if st.strict_filters else not st.pool
    if not st.retired and current_revision and pending and waiting_for_candidates:
        await asyncio.wait(pending, timeout=get_settings().wave_wait_s, return_when=asyncio.FIRST_COMPLETED)
    async with rt.lock:
        st = rt.state
        if st.retired:
            raise WaveError(404, "Волна заменена новой")
        if (request_id is not None and request_id == st.last_request_id
                and buffer_revision == st.buffer_revision - 1):
            async with session_scope() as s:
                row = await s.get(WaveSession, sid)
                seed_json = row.seed_json if row else None
                recorded, _ = await record(s, sid, user.id, played)
            tracks = [st.out[ref] for ref in st.last_delivery if ref in st.out
                      and (MOOD_ROTATION in st.out[ref].gens
                           or (st.heard_recordings | st.recent_recordings).isdisjoint(st.recording_keys(st.out[ref])))]
            if st.strict_language:
                labels = await vocal.observations(user.id, {playback_ref(track) for track in tracks})
                tracks = [track for track in tracks if st.language_policy.accepts(
                    labels.get(playback_ref(track), vocal.UNKNOWN))]
                st.offered_languages.update((track.track.ref, labels.get(playback_ref(track), vocal.UNKNOWN))
                                            for track in tracks)
            if st.tuning and st.tuning.strict_genre:
                tags = await genres.evidence({playback_ref(track) for track in tracks})
                wanted = {genres.normalize(tag) for tag in st.tuning.genres}
                tracks = [track for track in tracks if genres.expand(tags.get(playback_ref(track), set())) & wanted]
            if st.mood:
                tags = await genres.evidence({playback_ref(c) for c in tracks})
                results = await moods.resolve(tracks, tags, st.verified_recordings)
                profile = await _profile(rt, user)
                tracks = [c for c in tracks if results[c.track.ref].accepts(st.mood) and not _disliked(c, profile)]
            return _batch(sid, rt, seed_json, tracks, recorded)
        if buffer_revision is not None and buffer_revision != st.buffer_revision:
            raise WaveError(409, "wave_buffer_changed")
        async with session_scope() as s:
            recorded, events = await record(s, sid, user.id, played)
            if rt.state.taste_model == "v2":
                events = list((await s.execute(select(PlayEvent).where(PlayEvent.user_id == user.id,
                    PlayEvent.context == f"wave:{sid}", PlayEvent.ts <= utcnow())
                    .order_by(PlayEvent.ts, PlayEvent.id))).scalars())
            row = await s.get(WaveSession, sid)
            seed_json = row.seed_json if row else None
            if row is not None:
                row.next_calls = (row.next_calls or 0) + 1
        await _profile(rt, user)  # Must follow the event transaction, including external state changes.
        await learn(sid, rt, events)
        if not strict and not st.search_continuation and (len(st.pool) < POOL_LOW or (st.mood and rt.strict_short)):
            _refill(sid, rt)
        tracks = await _hand_out(sid, rt, {q for q in queued if q in st.out},
                                 excluded=set(queued) if append else frozenset(), append=append,
                                 advance=True, request_id=request_id)
        if rt.state.strict_filters:
            rt.strict_short = len(tracks) < BATCH
        if (((strict or st.mood) and rt.verified_ahead < WAVE_AHEAD)
                or (st.search_continuation and len(tracks) + (len(queued) if append else 0) < WAVE_AHEAD)):
            _refill(sid, rt)
        return _batch(sid, rt, seed_json, tracks, recorded)


def _mood_rotation(rt: Runtime, excluded: set[str]) -> list[build.Cand]:
    """After fresh discovery runs short, offer previously played matches with space between repeats."""
    st = rt.state
    if st.mood not in genres.MOOD_TITLES or st.repeat_days not in (0, build.RECENT_DAYS):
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
    assert rt.profile is not None
    cfg = get_settings().cfg.mixes
    options = []
    for rank, played in enumerate(st.played[:-MOOD_ROTATION_GAP]):
        if not played.track or played.ref in excluded or played.ref in st.pool or played.ref == st.anchor_key:
            continue
        c = build.Cand(CatalogTrack.model_validate(played.track), {MOOD_ROTATION: rank},
                       familiar=played.familiar, score=-float(rank), nd_song_id=played.nd_song_id)
        keys = st.recording_keys(c)
        if keys.isdisjoint(unavailable) and build.keep(c, rt.profile, cfg, repeat_days=0):
            unavailable.update(keys)
            options.append(c)
    return options


async def _hand_out(sid: str, rt: Runtime, queued: set[str], first: build.Cand | None = None, *,
                    excluded: set[str] = frozenset(), append: bool = False, advance: bool = False,
                    request_id: str | None = None) -> list[build.Cand]:
    """Pick files now: replacement returns old queue entries to the pool;
    append retains the entire persisted buffer and extends it without repeats."""
    from app import listen

    assert rt.profile is not None
    st = rt.state
    if isinstance(rt.profile, V2Profile):
        cfg = get_settings().cfg.mixes
        for pool in (st.pool, st.out):
            for ref, c in list(pool.items()):
                repeat_days = 0 if MOOD_ROTATION in c.gens else st.repeat_days
                if not build.keep(c, rt.profile, cfg, repeat_days=repeat_days):
                    del pool[ref]
        _session_weights(st, rt.profile)
    values: dict[str, float] = {}
    # Persist the complete handed-out buffer: requests may contain only its last
    # bounded slice, and a session restart must not hand out its earlier positions.
    excluded = excluded | set(st.out) if append else excluded
    if append and st.preserve_recordings:
        buffered = {st.selection_key(candidate) for candidate in st.out.values()}
        excluded |= {ref for ref, candidate in st.pool.items() if st.selection_key(candidate) in buffered}
    if st.unique_recordings:
        unavailable = st.heard_recordings | st.recent_recordings
        if append:
            unavailable.update(key for c in st.out.values() for key in st.recording_keys(c))
        excluded |= {ref for source in (st.pool, st.out) for ref, c in source.items()
                     if MOOD_ROTATION not in c.gens and not unavailable.isdisjoint(st.recording_keys(c))}
    preceding = tuple(c.artist for c in st.out.values()) if append else ()
    labels = {}
    policy = st.language_policy
    candidates = [c for source in (st.out, st.pool) for ref, c in source.items() if ref not in excluded]
    rotation = _mood_rotation(rt, excluded) if append or advance else []
    candidates.extend(rotation)
    if policy is not None:
        labeled = candidates if first is None else [*candidates, first]
        observations = await vocal.observations(rt.user_id, {playback_ref(c) for c in labeled})
        labels = {c.track.ref: observations.get(playback_ref(c), vocal.UNKNOWN) for c in labeled}
        rejected = {ref for ref, label in labels.items() if not policy.accepts(label)}
        excluded |= rejected
        if first is not None and first.track.ref in rejected:
            first = None
    tuning = st.tuning
    tagged = candidates if first is None else [*candidates, first]
    tags = await genres.evidence({playback_ref(c) for c in tagged}) if st.mood or (tuning and tuning.genres) else {}
    preferences = {}
    if st.mood:
        assessments = await moods.resolve(tagged, tags, st.verified_recordings)
        rejected = {ref for ref, result in assessments.items() if not result.accepts(st.mood)}
        excluded |= rejected
        if first and first.track.ref in rejected:
            first = None
        for c in tagged:
            result = assessments[c.track.ref]
            c.mood_evidence = result.details()
            if c.track.ref not in rejected:
                reason, bonus = moods.affinity(c, rt.profile)
                preferences[c.track.ref] = bonus
                c.mood_evidence.update(affinity=reason, bonus=bonus)
        log.debug("mood=%s checked=%d rejected=%d", st.mood, len(assessments), len(rejected))
    genre_matches = {}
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
    if policy is not None and policy.mode == "auto":
        preferred = policy.languages[0] if policy.languages else st.language_anchor
        for ref, label in labels.items():
            if preferred in label.vocal_languages:
                preferences[ref] = preferences.get(ref, 0) + vocal.AUTO_BONUS * label.language_confidence
    if any(c.track.ref not in excluded and MOOD_ROTATION not in c.gens
           and not _disliked(c, rt.profile) for c in candidates):
        excluded |= {c.track.ref for c in rotation}
    started = time.perf_counter()
    vectors = await _vectors(rt, [candidate for candidate in candidates if candidate.track.ref not in excluded])
    embedded = time.perf_counter()
    previous_key = next(reversed(st.out.values())).key if append and st.out else None
    tracks = pick(st, rt.profile, rt.mode, vectors, queued=queued, first=first, values=values,
                  excluded=excluded, preceding=preceding, previous_key=previous_key,
                  preferences=preferences, candidates=candidates)
    if st.strict_language or st.mood:
        available = {fp_of(c) for c in candidates if c.track.ref not in excluded and not _disliked(c, rt.profile)}
        if append:
            available.update(fp_of(st.out[ref]) for ref in queued if ref in st.out)
        rt.verified_ahead = len(available)
    picked = time.perf_counter()
    session_center = _weighted_center(st.positive_weights, vectors) if st.taste_model == "v2" else _center(st.pos, vectors)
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
    await _save(sid, rt, tracks=tracks, values=values)
    log.debug("wave selection model=%s candidates=%d handed=%d vector_ms=%.2f selection_ms=%.2f sql_ms=%.2f",
              st.taste_model, len(values), len(tracks), (embedded - started) * 1000,
              (picked - embedded) * 1000, (time.perf_counter() - picked) * 1000)
    stream = [c.track.ref for c in tracks if not c.nd_song_id and c.track.source != "nd"]
    if stream:
        listen.prefetch(rt.user_id, stream)
    # the light copies for a metered network (app.light): library songs plain, the others after their files load
    listen.warm_light([f"nd:{c.nd_song_id}" if c.nd_song_id else c.track.ref for c in tracks
                       if c.nd_song_id or c.track.source != "nd"])
    return tracks


async def retire(user: User, sid: str) -> None:
    rt = await _runtime(sid, user)
    async with rt.lock:
        if not rt.state.retired:
            rt.state.retired = True
            await _save(sid, rt)
            for task in tuple(rt.tasks):
                task.cancel()
            if rt.analysis_task:
                rt.analysis_task.cancel()


async def save_items(s: AsyncSession, sid: str, user_id: int, tracks: list[build.Cand],
                     values: dict[str, float], now: datetime | None = None) -> None:
    """What the wave handed out into `wave_items` (INSIGHTS.md 6.4): a track new to the session gets the next
    position; one handed out again (it went back to the pool, or the client still has it queued) counts once more,
    with its latest score, closeness and value."""
    if not tracks:
        return
    now = now or utcnow()
    refs = [c.track.ref for c in tracks]
    have = set((await s.execute(select(WaveItem.ref).where(WaveItem.session_id == sid,
                                                          WaveItem.ref.in_(refs)))).scalars())
    nxt = (await s.execute(select(func.coalesce(func.max(WaveItem.position) + 1, 0))
                           .where(WaveItem.session_id == sid))).scalar_one()
    rows = []
    for c in tracks:
        ref = c.track.ref
        rows.append(dict(session_id=sid, user_id=user_id, first_handed_at=now, last_handed_at=now, handed_count=1,
                         position=-1 if ref in have else nxt, ref=ref, nd_song_id=c.nd_song_id, key=c.key,
                         artist=(c.track.artist or "")[:256], title=(c.track.title or "")[:256],
                         generator=top_generator(c)[:32], gens=dict(c.gens), familiar=c.familiar,
                         score=c.score, sim=c.sim, value=values.get(ref)))
        if ref not in have:
            have.add(ref)
            nxt += 1
    q = sqlite_insert(WaveItem).values(rows)
    await s.execute(q.on_conflict_do_update(index_elements=["session_id", "ref"], set_={
        "handed_count": WaveItem.handed_count + 1, "last_handed_at": q.excluded.last_handed_at,
        "score": q.excluded.score, "sim": q.excluded.sim, "value": q.excluded.value}))


async def settle(sid: str) -> None:
    """Waits for the session's background sources (tests)."""
    rt = _rt.get(sid)
    while rt is not None and rt.tasks:
        tasks = list(rt.tasks)
        await asyncio.gather(*tasks, return_exceptions=True)
        # gather() can finish synchronously for done tasks, before their discard callbacks run.
        # Remove this completed snapshot ourselves; tasks spawned while awaiting remain tracked.
        rt.tasks.difference_update(tasks)


async def reset() -> None:
    """Forget the sessions in memory and stop their tasks (shutdown, tests): they load from the database again."""
    tasks = set()
    for rt in _rt.values():
        tasks.update(rt.tasks)
        if rt.analysis_task:
            tasks.add(rt.analysis_task)
    _rt.clear()
    for task in tasks:
        task.cancel()
    await asyncio.gather(*tasks, return_exceptions=True)


def generator_title(name: str) -> str:
    return TITLES.get(name) or build.GENERATOR_TITLES.get(name, name)


def top_generator(c: build.Cand) -> str:
    w = weights()
    return max(c.gens, key=lambda g: w.get(g, 0.5) / math.log2(c.gens[g] + 2)) if c.gens else "seed"


__all__ = ["BATCH", "Batch", "WaveError", "generator_title", "next_batch", "reset", "settle", "start"]
