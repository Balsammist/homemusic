"""Bounded, explicit backfill of verified recording aliases and metadata observations."""

from __future__ import annotations

import argparse
import asyncio
import json
from collections import Counter
from collections.abc import Iterable
from pathlib import Path
from typing import Any

import httpx
from sqlalchemy import select
from sqlalchemy.ext.asyncio import AsyncSession

from app.catalog.models import CatalogTrack
from app.catalog.musicbrainz import MusicBrainzClient, MusicBrainzError, normalize_isrc, normalize_mbid
from app.catalog.recordings import bind_source, matches_recording, quarantine_source, recording_isrcs, store_recording
from app.config import get_settings
from app.db import dispose, init_engine, session_scope
from app.mixes.sources import SourceDown, lastfm_configured, lastfm_recording_tags
from app.mixes.vocal import language_code
from app.models import RecordingSource, Track, utcnow

_GENRES = {
    "rock": "rock", "alternative rock": "rock/alternative", "indie rock": "rock/indie",
    "pop": "pop", "synthpop": "pop/synthpop", "electronic": "electronic",
    "hip hop": "hip-hop", "hip-hop": "hip-hop", "rap": "hip-hop", "jazz": "jazz",
    "metal": "metal", "heavy metal": "metal/heavy", "classical": "classical",
}
_PROVIDER_ERRORS = (MusicBrainzError, SourceDown, httpx.HTTPError)


async def work_languages(client: MusicBrainzClient, recording: dict[str, Any]) -> list[dict[str, Any]]:
    observations = []
    relations = recording.get("relations") or []
    for row in relations:
        if row.get("type") != "performance" or row.get("target-type") != "work":
            continue
        # A work language describes the lyrics of the composition. Even a vocal
        # performance can use a translation, so this can never admit a strict item.
        attributes = [a.casefold() for a in row.get("attributes") or []]
        if {"instrumental", "karaoke", "cover", "translated"} & set(attributes):
            continue
        work_id = normalize_mbid((row.get("work") or {}).get("id") or "")
        if not work_id or any(o["work_mbid"] == work_id for o in observations):
            continue
        work = await client.lookup_work(work_id)
        raw = work.get("languages") or ([work["language"]] if work.get("language") else [])
        codes = set()
        for language in raw:
            if not isinstance(language, str):
                continue
            try:
                codes.add(language_code(language))
            except ValueError:
                continue
        observations.append({"source": "musicbrainz_work", "work_mbid": work_id, "raw": raw,
                             "languages": sorted(codes), "confidence": 0.55 if codes else 0.0})
        if len(observations) >= 5:
            break
    return observations


async def enrich_one(client: MusicBrainzClient, source: CatalogTrack, *, lastfm: bool = False,
                     include_work: bool = True) -> str:
    ref = f"{source.source}:{source.id}"
    if source.ref != ref:
        raise ValueError("source reference does not match source and ID")
    if source.source == "file":
        return "playback_only"
    isrc = normalize_isrc(source.isrc)
    if source.source == "mb":
        mbid = normalize_mbid(source.id)
    elif isrc:
        matches = await client.lookup_isrc(isrc)
        ids = {key for record in matches if (key := normalize_mbid(record.get("id") or ""))}
        if len(ids) > 1:
            async with session_scope() as db:
                await quarantine_source(db, ref)
            return "ambiguous_isrc"
        mbid = next(iter(ids), None)
    else:
        return "missing_isrc"
    if not mbid:
        return "not_found"
    recording = await client.lookup_recording(mbid)
    if not recording or normalize_mbid(recording.get("id") or "") != mbid:
        return "not_found"
    if source.source != "mb":
        if isrc not in recording_isrcs(recording) or not matches_recording(source, recording):
            async with session_scope() as db:
                await quarantine_source(db, ref)
            return "incompatible"
    now = utcnow().isoformat() + "Z"
    metadata: dict[str, Any] = {"feature_version": 1}
    unavailable = False
    if include_work:
        try:
            metadata.update(work_observed_at=now, work_languages=await work_languages(client, recording))
        except _PROVIDER_ERRORS:
            unavailable = True
    if lastfm:
        try:
            tags = await lastfm_recording_tags(mbid)
            metadata.update(lastfm_observed_at=now, lastfm_track_tags=tags, genres=sorted({
                genre for tag in tags if (genre := _GENRES.get(tag["name"].strip().casefold()))
            }))
        except _PROVIDER_ERRORS:
            unavailable = True
    async with session_scope() as db:
        await store_recording(db, recording, metadata)
        if source.source != "mb" and not await bind_source(db, ref, mbid, isrc=isrc):
            return "source_conflict"
    return "verified_features_pending" if unavailable else "verified"


async def enrich_batch(
    client: MusicBrainzClient, tracks: Iterable[CatalogTrack], *, lastfm: bool = False,
) -> Counter[str]:
    counts: Counter[str] = Counter()
    for track in tracks:
        try:
            outcome = await enrich_one(client, track, lastfm=lastfm)
        except _PROVIDER_ERRORS:
            # The next invocation can retry this row. Network errors never become negative evidence.
            outcome = "provider_error"
        counts[outcome] += 1
    return counts


async def _local_batch(db: AsyncSession, after: int, limit: int) -> tuple[int, list[CatalogTrack]]:
    rows = (await db.scalars(select(Track).where(Track.id > after)
                             .order_by(Track.id).limit(limit))).all()
    return (rows[-1].id if rows else after), [
        CatalogTrack(source="nd", id=row.nd_song_id, ref=f"nd:{row.nd_song_id}",
                     artist=row.artist, title=row.title, isrc=row.isrc, duration_s=row.duration_s)
        for row in rows if row.nd_song_id
    ]


async def _run(args: argparse.Namespace) -> int:
    if not args.database.is_file():
        raise ValueError("select an existing migrated Hub database")
    if args.lastfm and not lastfm_configured():
        raise ValueError("Last.fm enrichment requires a configured API key")
    cfg = get_settings().cfg.catalog
    client = MusicBrainzClient(cfg)
    init_engine(args.database)
    try:
        async with session_scope() as db:
            await db.execute(select(RecordingSource).limit(0))
        if args.input:
            with args.input.open() as lines:
                tracks = [CatalogTrack.model_validate_json(line)
                          for _, line in zip(range(args.limit), lines, strict=False)]
            cursor = None
        else:
            async with session_scope() as db:
                cursor, tracks = await _local_batch(db, args.after, args.limit)
        counts = await enrich_batch(client, tracks, lastfm=args.lastfm)
        print(json.dumps({"submitted": len(tracks), "next_after": cursor, "outcomes": counts}, sort_keys=True))
        return int(bool(counts["provider_error"] or counts["verified_features_pending"]))
    finally:
        await client.aclose()
        await dispose()


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--database", type=Path, required=True, help="existing migrated Hub SQLite database")
    scope = parser.add_mutually_exclusive_group(required=True)
    scope.add_argument("--input", type=Path, help="curated CatalogTrack JSONL containing public references")
    scope.add_argument("--local-library", action="store_true", help="query MusicBrainz by local track ISRCs")
    parser.add_argument("--limit", type=int, default=100, choices=range(1, 501), metavar="1..500")
    parser.add_argument("--after", type=int, default=0, help="last processed local Track.id")
    parser.add_argument("--lastfm", action="store_true", help="query Last.fm by public recording MBID")
    args = parser.parse_args()
    if args.after < 0 or (args.after and args.input):
        parser.error("--after requires a non-negative local library cursor")
    return asyncio.run(_run(args))


if __name__ == "__main__":
    raise SystemExit(main())
