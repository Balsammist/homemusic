"""Background wave discovery. All state commits share the session lock."""

from __future__ import annotations

import asyncio
import logging
import time
from collections.abc import Callable

from app.catalog.models import CatalogTrack, split_ref
from app.catalog.recordings import identities
from app.config import get_settings
from app.db import session_scope
from app.matching.normalize import has_cyrillic
from app.mixes import build, genres, moods, sources
from app.mixes.taste import Profile, TasteTrack
from app.mixes.taste_math import V2Profile
from app.mixes.wave_pool import Runtime, absorb, accept_late, save
from app.mixes.wave_rank import RELATED_ARTISTS
from app.mixes.wave_state import State, playback_ref
from app.services import svc

log = logging.getLogger(__name__)
WAVE_AHEAD = 15
REFILL_SEEDS = 3


def _refill_sources(gens: dict[str, build.Gen], strict: bool) -> dict[str, build.Gen]:
    names = ("ytm_radio", "lastfm_similar", "yandex_similar") if strict else ("ytm_radio", "lastfm_similar")
    return {name: gens[name] for name in names if name in gens}


def _next_seeds(p: Profile, st: State) -> list[TasteTrack]:
    cfg = get_settings().cfg.mixes
    pool = [t for t in p.seeds(cfg.seeds * 4) if t.key not in st.seeds_used]
    if not pool and not st.strict_filters:
        st.seeds_used.clear()
        pool = p.seeds(cfg.seeds * 4)
    seeds = pool[:REFILL_SEEDS]
    st.seeds_used += [t.key for t in seeds]
    return seeds


def refill_generators(p: Profile, st: State) -> dict[str, build.Gen]:
    """More of the pool: the radios of the next profile seeds the session has not used (round and round)."""
    seeds = _next_seeds(p, st)
    if not seeds:
        return {}
    gens = build.generators(p, seeds)
    return _refill_sources(gens, st.strict_language)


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
                await save(sid, rt)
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

    eligible = rt.language_candidates
    if eligible is not None and not eligible:
        return

    async def verify() -> None:
        try:
            from app.catalog.lyrics_language import verify_candidates

            # Only spend lyric lookups on recordings that passed the other strict filters.
            candidates = [c for c in _ranked_discovery_candidates(st) if c.track.source == "dz"
                          and (eligible is None or c.track.ref in eligible)]
            pool_refs = set(st.pool)
            # Alternate artists near the top so one discography cannot take the whole batch.
            by_artist: dict[str, list[build.Cand]] = {}
            for c in candidates:
                by_artist.setdefault(c.artist, []).append(c)
            candidates = build._interleave(list(by_artist.values()))
            checked = await verify_candidates([c.track for c in candidates], rt.user_id,
                                              local_refs={c.track.ref: playback_ref(c) for c in candidates if c.nd_song_id})
            rt.language_scan_done = checked == 0 and pool_refs == st.pool.keys() and eligible == rt.language_candidates
        except Exception:
            log.exception("wave: could not verify candidate languages")
            rt.language_scan_done = eligible == rt.language_candidates
        finally:
            rt.language_task = None

    rt.language_task = asyncio.create_task(verify())
    rt.tasks.add(rt.language_task)
    rt.language_task.add_done_callback(rt.tasks.discard)


def refill(sid: str, rt: Runtime, generators: Callable[[Profile, State], dict[str, build.Gen]]) -> None:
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
    chosen = _next_seeds(profile, rt.state) if v2 else []
    gens = {} if v2 else generators(profile, rt.state)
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
            await asyncio.gather(*(accept_late(sid, rt, asyncio.create_task(build.run_generators({name: source})))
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
                saved = await moods.saved_candidates(rt.user_id, mood) if initial and not rt.saved_mood_loaded else []
                if saved:
                    async with rt.lock:
                        await absorb(rt, [build.GenResult("mood_library", saved)])
                        await save(sid, rt)
                if fetch_theme:
                    tracks = await asyncio.wait_for(catalog.playlist_candidates(theme), timeout=6)
                    async with rt.lock:
                        await absorb(rt, [build.GenResult("mood_playlist", tracks)])
                        await save(sid, rt)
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
                    await save(sid, rt)
        except Exception as exc:
            log.debug("Wave mood discovery unavailable: %s", type(exc).__name__)
        finally:
            rt.mood_task = None

    rt.mood_task = asyncio.create_task(run())
    rt.tasks.add(rt.mood_task)
    rt.mood_task.add_done_callback(rt.tasks.discard)
