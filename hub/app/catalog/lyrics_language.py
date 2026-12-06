"""Background language evidence from public recordings and original lyrics."""

from __future__ import annotations

import asyncio
import logging
import re
import unicodedata

import httpx
from langdetect import DetectorFactory, LangDetectException, detect_langs
from sqlalchemy import func, or_, select

from app.catalog.cache import cache_set_many
from app.catalog.deezer import CatalogNotFound, DeezerClient, DeezerError
from app.catalog.models import CatalogTrack
from app.catalog.musicbrainz import normalize_isrc
from app.config import get_settings
from app.db import session_scope
from app.mixes.vocal import LYRICS_PREFIX, UNKNOWN, VocalObservation, language_codes, lyrics_key
from app.models import CatalogCache, Track, utcnow
from app.net import RateLimiter, make_client

log = logging.getLogger(__name__)
BASE_URL = "https://lrclib.net/api"
UA = "HomeMusic/0.1 (vocal language lookup)"
DetectorFactory.seed = 0


def _text_key(value: str) -> str:
    return " ".join(unicodedata.normalize("NFKC", value).casefold().split())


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
    windows = ["\n".join(unique)]
    for offset in range(0, len(unique), 4):
        window = "\n".join(unique[offset:offset + 4])
        if sum(ch.isalpha() for ch in window) >= 65:
            windows.append(window)
    found = set()
    try:
        for window in windows:
            predictions = detect_langs(window)
            if predictions and predictions[0].prob >= 0.93:
                found.add(predictions[0].lang)
            elif window != windows[0]:
                return UNKNOWN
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


def _read_lyrics(row: dict) -> VocalObservation:
    if row.get("instrumental") is True:
        return VocalObservation(status="instrumental", language_source="lrclib_instrumental", language_confidence=0.82)
    lyrics = row.get("plainLyrics") or row.get("syncedLyrics")
    return detect_vocals(lyrics) if isinstance(lyrics, str) else UNKNOWN


def _search_observation(track: CatalogTrack, rows: list) -> VocalObservation:
    matches = [row for row in rows[:30] if isinstance(row, dict) and _matched(track, row)]
    on_release = [row for row in matches if _same_album(track, row)]
    chosen = (on_release or matches)[:5]
    labels = [_read_lyrics(row) for row in chosen]
    known = [label for label in labels if label.status != "unknown"]
    if not known or len({(label.status, tuple(label.vocal_languages)) for label in known}) != 1:
        return UNKNOWN
    first = known[0]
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
    if track.album_title:
        await limiter.wait()
        response = await client.get(f"{BASE_URL}/get-cached", params={
            **credits, "album_name": track.album_title, "duration": track.duration_s,
        })
        if response.status_code != 404:
            response.raise_for_status()
            row = response.json()
            if isinstance(row, dict) and _matched(track, row) and _same_album(track, row):
                observed = await asyncio.to_thread(_read_lyrics, row)
                if observed.status != "unknown":
                    return observed
    await limiter.wait()
    response = await client.get(f"{BASE_URL}/search", params=credits)
    response.raise_for_status()
    rows = response.json()
    return await asyncio.to_thread(_search_observation, track, rows) if isinstance(rows, list) else UNKNOWN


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


async def enrichment_loop() -> None:
    limiter = RateLimiter(0.75)
    async with make_client(headers={"User-Agent": UA}, timeout=6) as client:
        catalog = DeezerClient(get_settings().cfg.catalog, client=client)
        while True:
            counts: dict[str, int] = {}
            try:
                counts = await backfill_batch(client, catalog, limiter)
                if counts:
                    log.info("lyric language backfill %s", counts)
            except Exception as exc:
                # Avoid including recording names or request query parameters.
                log.warning("lyric language batch failed (%s)", type(exc).__name__)
            await asyncio.sleep(20 if counts else 180)
