"""Optional recording descriptors for discovery. No audio or listener data in this index."""
import asyncio
import csv
import hashlib
import json
import logging
from dataclasses import dataclass
from functools import lru_cache
from pathlib import Path

from pydantic import ValidationError
from sqlalchemy import Text, cast, select

from app.catalog.models import CatalogTrack
from app.config import get_settings
from app.db import session_scope
from app.mixes import mood_themes
from app.models import CatalogCache

# maharshipandya/spotify-tracks-dataset, dataset.csv (numeric features only).
DIGEST = "b202fa49909b2d5cef71a04b1d21243cfeb36414535f2ca9272aa646721177bd"


@dataclass(frozen=True, slots=True)
class Features:
    duration: float
    energy: float
    valence: float
    dance: float
    acoustic: float
    instrumental: float
    speech: float

    def axes(self):
        energy = "calm" if self.energy <= .42 else "energetic" if self.energy >= .76 else None
        tone = "sad" if self.valence <= .25 else "happy" if self.valence >= .75 else None
        return energy, tone

    def distance(self, other):
        # Rank by texture and rhythm independently of the requested mood.
        return ((self.dance - other.dance)**2 + (self.acoustic - other.acoustic)**2
                + (self.instrumental - other.instrumental)**2 + (self.speech - other.speech)**2)


def key(artist, title):
    # Preserve all version markers, punctuation and credits in the title.
    return artist.strip().casefold(), title.strip().casefold()


@lru_cache(maxsize=1)
def load(path: Path):
    if not path.is_file():
        return {}
    if hashlib.sha256(path.read_bytes()).hexdigest() != DIGEST:
        logging.getLogger(__name__).warning("Ignoring unverified recording feature index")
        return {}
    index = {}
    with path.open(encoding="utf8", newline="") as stream:
        for row in csv.DictReader(stream):
            identity = key(row["artists"].split(";")[0], row["track_name"])
            features = Features(float(row["duration_ms"]) / 1000, *(
                float(row[field]) for field in ("energy", "valence", "danceability", "acousticness",
                                                "instrumentalness", "speechiness")))
            index.setdefault(identity, set()).add(features)
    return index


async def descriptors():
    return await asyncio.to_thread(load, get_settings().data_dir / "mood-models" / "features.csv")


def match(index, track):
    if not track.duration_s or not track.artist or not track.title:
        return None
    rows = [f for f in index.get(key(track.artist, track.title), ()) if abs(f.duration - track.duration_s) <= 3]
    return rows[0] if len(rows) == 1 else None


async def recommendations(index, profile, wanted, seen):
    """Expand with nearby catalog recordings. Cache order and query frequency never affect taste."""
    seeds = [f for t in sorted(profile.tracks.values(), key=lambda t: -t.score)
             if t.score > 0 and (f := match(index, t))][:40]
    if not seeds:
        return []
    from app.mixes.moods import recent_candidates

    # Recheck previous editions even after their provider cache entries expire.
    # Reuse only catalog metadata; old labels and rankings are never inherited.
    previous = await recent_candidates(profile.user_id, wanted, 1500)
    async with session_scope() as session:
        payloads = (await session.scalars(select(cast(CatalogCache.payload_json, Text)).where(
            CatalogCache.key.startswith("mix:track:dz:") | CatalogCache.key.startswith("dz:search_tracks:")
            | CatalogCache.key.startswith("dz:artist_top:") | CatalogCache.key.startswith("dz:artist_radio:")
            | CatalogCache.key.startswith("dz:playlist_candidates:")
        ).order_by(CatalogCache.fetched_at.desc(), CatalogCache.key).limit(10000))).all()

    def nearest():
        ranked = {}

        def consider(track):
            features = match(index, track)
            if not features or (wanted.isdisjoint(features.axes()) and
                                wanted.isdisjoint(mood_themes.matching(features))):
                return
            distance = min(features.distance(seed) for seed in seeds)
            if distance <= .16:
                ranked.setdefault(track.ref, (distance, track))

        # Decode the catalog away from the event loop, one response at a time.
        for raw in payloads:
            try:
                payload = json.loads(raw)
            except (ValueError, TypeError):
                continue
            if not isinstance(payload, dict):
                continue
            batch = payload.get("v")
            for row in batch if isinstance(batch, list) else [batch]:
                if not isinstance(row, dict) or row.get("source") != "dz" or row.get("ref") in seen:
                    continue
                if not isinstance(row.get("artist"), str) or not isinstance(row.get("title"), str):
                    continue
                if key(row["artist"], row["title"]) not in index:
                    continue
                try:
                    track = CatalogTrack.model_validate(row)
                except ValidationError:
                    continue
                consider(track)
        for track in previous:
            if track.source == "dz" and track.ref not in seen and track.ref not in ranked:
                consider(track)
        return sorted(ranked.values(), key=lambda pair: (pair[0], pair[1].ref))

    return await asyncio.to_thread(nearest)
