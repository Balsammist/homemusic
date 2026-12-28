"""Background evidence from owned files. No streams, previews or decoding on the request path."""
import asyncio
import logging
import math
import subprocess
import sys
from array import array
from datetime import timedelta
from itertools import pairwise
from pathlib import Path

from sqlalchemy import select

from app.catalog.cache import cache_set_many
from app.config import get_settings
from app.db import session_scope
from app.models import CatalogCache, Track, utcnow

PREFIX = "mood-audio-1:"
TTL = 7 * 86400
log = logging.getLogger(__name__)


def window(samples: array) -> tuple[float, float] | None:
    """Level (dBFS) and normalized high-frequency energy at 8 kHz, ignoring silence."""
    if len(samples) < 8000:
        return None
    power = sum(x*x for x in samples)
    if power < len(samples) * 32**2:
        return None
    brightness = sum((a-b)**2 for a, b in pairwise(samples)) / power
    return 10 * math.log10(power / len(samples) / 32768**2), brightness


def measure(root: Path, relative: str, duration: int) -> dict:
    path = (root / relative).resolve()
    if not path.is_relative_to(root.resolve()) or not path.is_file() or duration < 30:
        return {}
    windows = []
    for part in (.2, .5, .8):
        result = subprocess.run([
            "ffmpeg", "-nostdin", "-v", "error", "-threads", "1", "-protocol_whitelist", "file",
            "-ss", str(duration * part), "-i", str(path), "-vn", "-t", "4", "-ar", "8000",
            "-ac", "1", "-f", "s16le", "-",
        ], stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, timeout=3, check=True)
        samples = array("h", result.stdout)
        if sys.byteorder != "little":
            samples.byteswap()
        if stats := window(samples):
            windows.append(stats)
    if len(windows) != 3:
        return {}
    # Only corroborate extremes. Loudness or a single quiet introduction is insufficient.
    energy = None
    if all(level < -18 and brightness < .08 for level, brightness in windows):
        energy = "calm"
    elif all(level > -15 and brightness > .16 for level, brightness in windows):
        energy = "energetic"
    return {"energy": energy, "windows": windows}


def cached_tracks():
    return (select(Track, CatalogCache.payload_json)
            .outerjoin(CatalogCache, (CatalogCache.key == PREFIX + Track.uid)
                       & (CatalogCache.fetched_at >= Track.acquired_at)
                       & (CatalogCache.fetched_at >= utcnow() - timedelta(seconds=TTL)))
            .where(Track.nd_song_id.is_not(None)))


async def enrich() -> int:
    async with session_scope() as s:
        rows = (await s.scalars(cached_tracks().where(CatalogCache.key.is_(None))
                                .order_by(Track.id.desc()).limit(4))).all()
    for row in rows:
        try:
            value = await asyncio.to_thread(measure, get_settings().library_dir, row.path, row.duration_s or 0)
        except (OSError, subprocess.SubprocessError, ValueError):
            value = {}
        await cache_set_many({PREFIX + row.uid: value}, TTL)
    return len(rows)


async def enrichment_loop():
    while True:
        await asyncio.sleep(30)
        try:
            await enrich()
        except Exception:
            log.exception("Local energy analysis failed")
