"""Wave and smart shuffle candidate sources, enrichment and late arrivals."""

from __future__ import annotations

import asyncio
import logging
import random
import time
from collections.abc import Awaitable, Callable
from dataclasses import dataclass, field
from typing import Any

from app.catalog.models import CatalogTrack, split_ref
from app.catalog.recordings import identities
from app.config import get_settings
from app.db import session_scope
from app.mixes import build, embedder, sources, wave_store
from app.mixes.taste import Profile, TasteTrack
from app.mixes.taste_math import V2Profile
from app.mixes.wave_rank import ARTIST_SONGS, weights
from app.mixes.wave_state import State, playback_ref
from app.services import svc

log = logging.getLogger(__name__)

EMBED_NEW = 60  # new candidates without a vector whose previews go to the embedder per refill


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
    language_candidates: set[str] | None = None
    language_scan_done: bool = False
    language_task: asyncio.Task | None = None
    artist_task: asyncio.Task | None = None
    mood_task: asyncio.Task | None = None
    saved_mood_loaded: bool = False
    next_mood_catalog: float = 0.
    mood_metadata_checked: set[str] = field(default_factory=set)
    # a session of another kind (the smart shuffle, app.mixes.smart) keeps its state in its own row, and a track
    # played to its end is not downloaded for it
    save: Callable[[str, Runtime], Awaitable[None]] | None = None
    download_finished: bool = True
    blocked: Callable[[build.Cand], bool] | None = None  # candidates the session never takes (its own songs...)


async def save(sid: str, rt: Runtime, *, tracks: list[build.Cand] | None = None,
                values: dict[str, float] | None = None) -> None:
    await wave_store.save(sid, rt.user_id, rt.state, tracks=tracks, values=values)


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


async def gather(sid: str, rt: Runtime, gens: list[tuple[str, build.Gen]], enough: Callable[[], bool], *,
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
        late = asyncio.create_task(accept_late(sid, rt, t))
        rt.tasks.add(late)
        late.add_done_callback(rt.tasks.discard)


async def accept_late(sid: str, rt: Runtime, task: asyncio.Task) -> None:
    try:
        results = await task
        async with rt.lock:
            added = await absorb(rt, results)
            await (rt.save or save)(sid, rt)
        log.info("wave %s: %s joined later (+%s)", sid, [r.name for r in results], added)
    except asyncio.CancelledError:
        task.cancel()
        raise
    except Exception:
        log.exception("wave %s: a late source failed", sid)
