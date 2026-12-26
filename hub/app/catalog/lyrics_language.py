"""Background language evidence from public recordings and original lyrics."""

from __future__ import annotations

import asyncio
import logging
import re
import unicodedata
from datetime import timedelta

import httpx
from langdetect import DetectorFactory, LangDetectException, detect_langs
from sqlalchemy import func, or_, select

from app.catalog.cache import cache_set, cache_set_many
from app.catalog.deezer import CatalogNotFound, DeezerClient, DeezerError
from app.catalog.models import CatalogTrack
from app.catalog.musicbrainz import normalize_isrc
from app.config import get_settings
from app.db import session_scope
from app.mixes.vocal import LYRICS_PREFIX, MIN_CONFIDENCE, UNKNOWN, VocalObservation, language_codes, lyrics_key, observations
from app.models import CatalogCache, Track, utcnow
from app.net import RateLimiter, make_client

log = logging.getLogger(__name__)
BASE_URL = "https://lrclib.net/api"
UA = "HomeMusic/0.1 (vocal language lookup)"
LYRICS_FEATURE_VERSION = 3
DetectorFactory.seed = 0
_limiter = RateLimiter(0.75)
_wave_lookup = asyncio.Lock()


def _text_key(value: str) -> str:
    return " ".join(unicodedata.normalize("NFKC", value).casefold().split())


def _overlapping_languages(lines: list[str], primary: str) -> set[str]:
    # A short verse can straddle two disjoint windows. Require agreement
    # after moving the window boundary and never infer a single language here.
    secondary = set()
    previous = None
    for offset in range(min(len(lines) - 3, 64)):
        window = "\n".join(lines[offset:offset + 4])
        current = None
        if sum(ch.isalpha() for ch in window) >= 80:
            predictions = detect_langs(window)
            if predictions and predictions[0].prob >= 0.98 and predictions[0].lang != primary:
                current = predictions[0].lang
        if current and current == previous:
            secondary.add(current)
        previous = current
    return secondary


def detect_vocals(text: str) -> VocalObservation:
    if len(text) > 32_000:
        return UNKNOWN
    lines = []
    for raw in text.splitlines():
        line = re.sub(r"^\s*(?:\[\d+:\d+(?:[.:]\d+)?\]\s*)+", "", raw).strip()
        if line.startswith("[") and line.endswith("]"):
            continue
        if line and any(ch.isalpha() for ch in line):
            lines.append(line)
    unique = list(dict.fromkeys(lines))
    if len(unique) < 3 or sum(ch.isalpha() for line in unique for ch in line) < 120:
        return UNKNOWN
    # Use the full original and separate lyric windows to catch alternating verses.
    windows = []
    for offset in range(0, len(unique), 4):
        window = "\n".join(unique[offset:offset + 4])
        if sum(ch.isalpha() for ch in window) >= 65:
            windows.append(window)
    found = set()
    try:
        whole = detect_langs("\n".join(unique))
        ambiguous = False
        for window in windows:
            predictions = detect_langs(window)
            if predictions and predictions[0].prob >= 0.93:
                found.add(predictions[0].lang)
            else:
                ambiguous = True
        if ambiguous:
            if not whole or whole[0].prob < 0.98 or found != {whole[0].lang}:
                return UNKNOWN
            secondary = _overlapping_languages(unique, whole[0].lang)
            if len(secondary) != 1:
                return UNKNOWN
            found.update(secondary)
        elif whole and whole[0].prob >= 0.93:
            found.add(whole[0].lang)
        if not found or len(found) > 4:
            return UNKNOWN
        return VocalObservation(status="vocal", vocal_languages=language_codes(list(found)),
                                language_source="lrclib_original", language_confidence=0.82)
    except (LangDetectException, ValueError):
        return UNKNOWN


def _matched(track: CatalogTrack, row: dict) -> bool:
    duration = row.get("duration")
    artist, title = (row.get(key) for key in ("artistName", "trackName"))
    return bool(
        isinstance(duration, int | float) and track.duration_s and abs(duration - track.duration_s) <= 3
        and isinstance(artist, str) and _text_key(artist) == _text_key(track.artist)
        and isinstance(title, str) and _text_key(title) == _text_key(track.title)
    )


def _same_album(track: CatalogTrack, row: dict) -> bool:
    album = row.get("albumName")
    return bool(track.album_title and isinstance(album, str) and _text_key(album) == _text_key(track.album_title))


def _read_lyrics(row: dict, by_lyrics: dict[str, VocalObservation]) -> VocalObservation:
    if row.get("instrumental") is True:
        return VocalObservation(status="instrumental", language_source="lrclib_instrumental", language_confidence=0.82)
    lyrics = row.get("plainLyrics") or row.get("syncedLyrics")
    if not isinstance(lyrics, str):
        return UNKNOWN
    if lyrics not in by_lyrics:
        by_lyrics[lyrics] = detect_vocals(lyrics)
    return by_lyrics[lyrics]


def _search_observation(track: CatalogTrack, rows: list) -> VocalObservation:
    matches = [row for row in rows[:30] if isinstance(row, dict) and _matched(track, row)]
    on_release = [row for row in matches if _same_album(track, row)]
    chosen = (on_release or matches)[:5]
    by_lyrics: dict[str, VocalObservation] = {}
    labels = [_read_lyrics(row, by_lyrics) for row in chosen]
    known = [label for label in labels if label.status != "unknown"]
    if not known or len({(label.status, tuple(label.vocal_languages)) for label in known}) != 1:
        return UNKNOWN
    first = known[0]
    if first.status == "vocal" and any(row.get("instrumental") is True for row in matches):
        return UNKNOWN
    if first.status == "instrumental" and any(
        _read_lyrics(row, by_lyrics).status == "vocal" for row in
        [r for r in matches if r.get("instrumental") is not True][:5]
    ):
        return UNKNOWN
    if on_release:
        return first
    if first.status != "vocal":
        return UNKNOWN
    releases = {_text_key(row["albumName"]) for row, label in zip(chosen, labels, strict=True)
                if label.status == "vocal" and isinstance(row.get("albumName"), str)
                and row["albumName"].strip().casefold() not in {"", "null", "unknown"}}
    confidence = 0.80 if len(releases) >= 2 else 0.67
    return first.model_copy(update={"language_source": "lrclib_matching_credits", "language_confidence": confidence})


async def lookup(client: httpx.AsyncClient, limiter: RateLimiter, track: CatalogTrack) -> VocalObservation:
    if not track.duration_s:
        return UNKNOWN
    credits = {"artist_name": track.artist, "track_name": track.title}
    await limiter.wait()
    response = await client.get(f"{BASE_URL}/search", params=credits)
    response.raise_for_status()
    rows = response.json()
    observation = await asyncio.to_thread(_search_observation, track, rows) if isinstance(rows, list) else UNKNOWN
    return observation.model_copy(update={"feature_version": LYRICS_FEATURE_VERSION})


def same_public_recording(local: Track, public: CatalogTrack) -> bool:
    isrc = normalize_isrc(local.isrc)
    return bool(
        isrc and normalize_isrc(public.isrc) == isrc
        and public.duration_s and local.duration_s and abs(public.duration_s - local.duration_s) <= 3
        and _text_key(public.artist) == _text_key(local.artist)
        and _text_key(public.title) == _text_key(local.title)
    )


async def backfill_batch(client: httpx.AsyncClient, catalog: DeezerClient, limiter: RateLimiter, limit: int = 8) -> dict[str, int]:
    async with session_scope() as db:
        # Use catalog IDs already associated with public recordings. Only metadata
        # returned by the catalog is submitted to the lyrics provider.
        stmt = select(Track).outerjoin(
            CatalogCache, CatalogCache.key == LYRICS_PREFIX + "nd:" + Track.nd_song_id,
        ).where(Track.nd_song_id.is_not(None), Track.deezer_track_id.is_not(None), Track.isrc.is_not(None),
                Track.vocal_language_tags.is_(None),
                or_(CatalogCache.key.is_(None),
                    func.julianday(CatalogCache.fetched_at) + CatalogCache.ttl_s / 86400.0
                    < func.julianday(utcnow())))
        rows = (await db.scalars(stmt.order_by(CatalogCache.fetched_at, Track.id).limit(limit))).all()
    results: dict[str, int] = {}
    for local in rows:
        refs = {f"nd:{local.nd_song_id}"}
        observation = UNKNOWN
        try:
            async with asyncio.timeout(8):
                public = await catalog.get_track(local.deezer_track_id)
            if same_public_recording(local, public):
                observation = await lookup(client, limiter, public)
                refs.add(public.ref)
        except CatalogNotFound:
            outcome = "unknown"
            await cache_set_many({lyrics_key(ref): UNKNOWN.model_dump() for ref in refs}, 86400)
        except (httpx.HTTPError, DeezerError, ValueError, TimeoutError):
            outcome = "provider_error"
            # Defer this row briefly without treating a network error as evidence.
            await cache_set_many({lyrics_key(ref): None for ref in refs}, 3600)
        else:
            outcome = observation.status
            ttl = 90 * 86400 if outcome != "unknown" else 86400
            await cache_set_many({lyrics_key(ref): observation.model_dump() for ref in refs}, ttl)
        results[outcome] = results.get(outcome, 0) + 1
    return results


async def verify_candidates(tracks: list[CatalogTrack], user_id: int, limit: int = 6, *,
                            local_refs: dict[str, str] | None = None) -> int:
    """Verify public candidates. Copy lyric evidence to a library file only on an exact match."""
    local_refs = local_refs or {}
    known = await observations(user_id, {local_refs.get(track.ref, track.ref) for track in tracks})
    by_ref = {}
    aliases = {}
    for track in tracks:
        target = local_refs.get(track.ref, track.ref)
        label = known.get(target, UNKNOWN)
        if track.duration_s and label.language_confidence < MIN_CONFIDENCE and label.language_source != "manual":
            by_ref[track.ref] = track
            if target != track.ref and track.isrc:
                aliases[track.ref] = target
    if not by_ref:
        return 0
    async with _wave_lookup:
        now = utcnow()
        cached = {}
        local = {}
        async with session_scope() as db:
            keys = [lyrics_key(ref) for ref in by_ref]
            songs = [ref[3:] for ref in aliases.values()]
            for offset in range(0, len(keys), 500):
                rows = await db.scalars(select(CatalogCache).where(CatalogCache.key.in_(keys[offset:offset + 500])))
                cached.update((row.key.removeprefix(LYRICS_PREFIX), row) for row in rows
                              if row.fetched_at + timedelta(seconds=row.ttl_s) > now)
            for offset in range(0, len(songs), 500):
                rows = await db.scalars(select(Track).where(Track.nd_song_id.in_(songs[offset:offset + 500])))
                local.update((f"nd:{row.nd_song_id}", row) for row in rows)
        batch = []
        for ref, track in by_ref.items():
            target = local_refs.get(ref, ref)
            if target != ref and (target not in local or not same_public_recording(local[target], track)):
                continue
            if ref in cached:
                if target != ref and (label := cached[ref].payload_json.get("v")) and label.get("status") != "unknown":
                    ttl = int((cached[ref].fetched_at + timedelta(seconds=cached[ref].ttl_s) - now).total_seconds())
                    await cache_set(lyrics_key(target), label, ttl)
                continue
            batch.append((track, target))
            if len(batch) == limit:
                break
        if batch:
            async with make_client(headers={"User-Agent": UA}, timeout=6) as client:
                async def verify(track, target):
                    keys = {lyrics_key(track.ref), lyrics_key(target)}
                    try:
                        observation = await lookup(client, _limiter, track)
                    except (httpx.HTTPError, ValueError):
                        await cache_set_many(dict.fromkeys(keys), 300)
                    else:
                        ttl = 90 * 86400 if observation.status != "unknown" else 86400
                        await cache_set_many(dict.fromkeys(keys, observation.model_dump()), ttl)

                # lookup() spaces starts via the shared limiter. A slow reply needn't stall the next lookup.
                async with asyncio.TaskGroup() as group:
                    for track, target in batch:
                        group.create_task(verify(track, target))
        return len(batch)


async def enrichment_loop() -> None:
    async with make_client(headers={"User-Agent": UA}, timeout=6) as client:
        catalog = DeezerClient(get_settings().cfg.catalog, client=client)
        while True:
            counts: dict[str, int] = {}
            try:
                counts = await backfill_batch(client, catalog, _limiter)
                if counts:
                    log.info("lyric language backfill %s", counts)
            except Exception as exc:
                # Avoid including recording names or request query parameters.
                log.warning("lyric language batch failed (%s)", type(exc).__name__)
            await asyncio.sleep(20 if counts else 180)
