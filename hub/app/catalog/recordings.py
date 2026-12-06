"""Evidence-backed recording identity, independent of playable source URLs."""

from __future__ import annotations

import unicodedata
from typing import Any

from sqlalchemy import delete, exists, func, or_, select, update
from sqlalchemy.dialects.sqlite import insert
from sqlalchemy.ext.asyncio import AsyncSession

from app.catalog.models import CatalogTrack
from app.catalog.musicbrainz import map_recording, normalize_isrc, normalize_mbid
from app.matching.normalize import normalize_artist, normalize_title
from app.models import Recording, RecordingISRC, RecordingSource, utcnow


def _credit_key(text: str) -> str:
    text = unicodedata.normalize("NFKC", text).casefold()
    return " ".join("".join(ch if ch.isalnum() else " " for ch in text).split())


def matches_recording(source: CatalogTrack, recording: dict[str, Any]) -> bool:
    candidate = map_recording(recording)
    left, right = normalize_title(source.title), normalize_title(candidate.title)
    # MusicBrainz sometimes puts the recording version in its disambiguation.
    comment = recording.get("disambiguation") or ""
    qualified = f"{candidate.title} ({comment})"
    alternative = normalize_title(qualified) if comment else right
    version = alternative.version or right.version
    accepted_titles = {_credit_key(candidate.title)}
    if comment and version and alternative.version != right.version:
        accepted_titles.add(_credit_key(qualified))
    a, b = source.duration_s, candidate.duration_s
    if not (a and b and a > 0 and b > 0 and abs(a - b) <= 3):
        return False
    source_artist, candidate_artist = normalize_artist(source.artist), normalize_artist(candidate.artist)
    source_credits = [_credit_key(name) for name in source.artists or [source.artist]]
    candidate_credits = [_credit_key(name) for name in candidate.artists or [candidate.artist]]
    return bool(
        left.text and left.text == right.text and not left.truncated and not right.truncated
        and _credit_key(source.title) in accepted_titles
        and left.version == version and left.featured == right.featured
        and source_artist.text and source_artist.text == candidate_artist.text
        and not source_artist.truncated and not candidate_artist.truncated
        and source_artist.featured == candidate_artist.featured
        and _credit_key(source.artist) == _credit_key(candidate.artist)
        and source_credits == candidate_credits
    )


def recording_isrcs(recording: dict[str, Any]) -> set[str]:
    return {value for raw in recording.get("isrcs") or []
            if isinstance(raw, str) and (value := normalize_isrc(raw))}


async def store_recording(
    db: AsyncSession, recording: dict[str, Any], observations: dict[str, Any],
) -> str:
    mbid = normalize_mbid(recording["id"])
    if not mbid:
        raise ValueError("invalid recording MBID")
    entry = {"mbid": mbid, "metadata_json": observations, "updated_at": utcnow()}
    stmt = insert(Recording).values(**entry)
    await db.execute(stmt.on_conflict_do_update(index_elements=["mbid"], set_={
        "metadata_json": func.json_patch(Recording.metadata_json, stmt.excluded.metadata_json),
        "updated_at": stmt.excluded.updated_at,
    }))
    isrcs = recording_isrcs(recording)
    await db.execute(delete(RecordingISRC).where(RecordingISRC.mbid == mbid, RecordingISRC.isrc.not_in(isrcs)))
    claim = insert(RecordingISRC).on_conflict_do_nothing()
    for isrc in sorted(isrcs):
        await db.execute(claim.values(isrc=isrc, mbid=mbid))
    await bind_source(db, f"mb:{mbid}", mbid)
    return mbid


async def bind_source(db: AsyncSession, ref: str, mbid: str, *, isrc: str | None = None) -> bool:
    namespace, _, identifier = ref.partition(":")
    if namespace not in {"mb", "dz", "hm", "nd"} or not identifier or len(ref) > 128:
        raise ValueError("expected a catalog or Navidrome recording ref")
    if (namespace == "mb" and (identifier != mbid or isrc is not None)
            or namespace != "mb" and (isrc is None or normalize_isrc(isrc) != isrc)):
        raise ValueError("expected corroborating MBID or ISRC evidence")
    stmt = insert(RecordingSource).values(ref=ref, mbid=mbid,
                                          evidence="verified_isrc" if isrc else "mbid", evidence_isrc=isrc)
    # A later contradiction quarantines this alias. Neither lookup wins the race.
    await db.execute(stmt.on_conflict_do_update(
        index_elements=["ref"], set_={
            "mbid": None, "evidence": "conflict", "evidence_isrc": None,
        },
        where=or_(RecordingSource.mbid != stmt.excluded.mbid,
                  RecordingSource.evidence_isrc != stmt.excluded.evidence_isrc),
    ))
    return (await identities(db, {ref})).get(ref) == mbid


async def quarantine_source(db: AsyncSession, ref: str) -> None:
    await db.execute(update(RecordingSource).where(
        RecordingSource.ref == ref, RecordingSource.evidence == "verified_isrc",
    ).values(mbid=None, evidence="conflict", evidence_isrc=None))


async def identities(db: AsyncSession, refs: set[str]) -> dict[str, str]:
    """Resolve verified aliases in bounded SQL batches, leaving unknown refs untouched."""
    found: dict[str, str] = {}
    keys = sorted(refs)
    claim_exists = exists().where(RecordingISRC.isrc == RecordingSource.evidence_isrc,
                                  RecordingISRC.mbid == RecordingSource.mbid)
    conflicting_claim = exists().where(RecordingISRC.isrc == RecordingSource.evidence_isrc,
                                       RecordingISRC.mbid != RecordingSource.mbid)
    for offset in range(0, len(keys), 500):
        result = await db.execute(select(RecordingSource.ref, RecordingSource.mbid).where(
            RecordingSource.ref.in_(keys[offset:offset + 500]), RecordingSource.mbid.is_not(None),
            or_(RecordingSource.evidence == "mbid", claim_exists & ~conflicting_claim),
        ))
        found.update(result.all())
    return found
