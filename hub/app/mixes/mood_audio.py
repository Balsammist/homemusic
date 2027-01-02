"""Background evidence from owned files. No streams, previews or decoding on the request path."""
import asyncio
import logging
import math
import subprocess
import sys
from array import array
from concurrent.futures import ThreadPoolExecutor
from datetime import timedelta
from itertools import pairwise
from pathlib import Path

from sqlalchemy import select

from app.catalog.cache import cache_set_many
from app.config import get_settings
from app.db import session_scope
from app.mixes import mood_model
from app.models import CatalogCache, Track, utcnow

PREFIX = "mood-audio-1:"
_model: mood_model.Model | None = None
TTL = 7 * 86400
log = logging.getLogger(__name__)


def prefix() -> str:
    return f"{mood_model.VERSION}:" if _model is not None else PREFIX


def load_model(directory: Path) -> mood_model.Model | None:
    if not directory.is_dir():
        return None
    try:
        return mood_model.Model(directory)
    except Exception as exc:
        log.warning("Mood model unavailable (%s), using basic energy analysis", type(exc).__name__)
        return None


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
    model = _model
    windows, chunks = [], []
    for part in (.2, .5, .8):
        result = subprocess.run([
            "ffmpeg", "-nostdin", "-v", "error", "-threads", "1", "-protocol_whitelist", "file",
            "-ss", str(duration * part), "-i", str(path), "-vn", "-t", "6" if model else "4",
            "-ar", "16000" if model else "8000",
            "-ac", "1", "-f", "s16le", "-",
        ], stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, timeout=3, check=True)
        if model:
            chunks.append(result.stdout)
            continue
        samples = array("h", result.stdout)
        if sys.byteorder != "little":
            samples.byteswap()
        if stats := window(samples):
            windows.append(stats)
    if model:
        return model.predict(chunks)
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
            .outerjoin(CatalogCache, (CatalogCache.key == prefix() + Track.uid)
                       & (CatalogCache.fetched_at >= Track.acquired_at)
                       & (CatalogCache.fetched_at >= utcnow() - timedelta(seconds=TTL)))
            .where(Track.nd_song_id.is_not(None)))


async def enrich(worker: ThreadPoolExecutor | None = None) -> int:
    async with session_scope() as s:
        rows = (await s.scalars(cached_tracks().where(CatalogCache.key.is_(None))
                                .order_by(Track.id.desc()).limit(4))).all()
    namespace = prefix()
    for row in rows:
        try:
            value = await asyncio.get_running_loop().run_in_executor(
                worker, measure, get_settings().library_dir, row.path, row.duration_s or 0,
            )
        except (OSError, subprocess.SubprocessError, ValueError):
            value = {}
        except Exception as exc:
            # A failed inference must not starve the rest of the library.
            log.warning("Mood inference failed (%s)", type(exc).__name__)
            value = {}
        await cache_set_many({namespace + row.uid: value}, TTL)
    return len(rows)


async def enrichment_loop():
    global _model
    # Keep NumPy and ONNX allocations on one thread instead of warming every
    # thread in the shared API executor as new library files arrive.
    worker = ThreadPoolExecutor(max_workers=1, thread_name_prefix="mood-audio")
    try:
        _model = await asyncio.get_running_loop().run_in_executor(
            worker, load_model, get_settings().data_dir / "mood-models",
        )
        while True:
            try:
                await enrich(worker)
            except Exception:
                log.exception("Local mood analysis failed")
            await asyncio.sleep(30)
    finally:
        worker.shutdown(wait=False, cancel_futures=True)
        _model = None
