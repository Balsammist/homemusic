"""Bounded recommendation snapshots and an account-scoped, local evaluation export."""

from __future__ import annotations

import math
from collections.abc import Iterable
from dataclasses import dataclass
from datetime import UTC, datetime, timedelta
from itertools import islice

from sqlalchemy import (
    JSON,
    Boolean,
    Column,
    DateTime,
    Integer,
    MetaData,
    String,
    Table,
    delete,
    func,
    or_,
    select,
    text,
)
from sqlalchemy.dialects.sqlite import insert
from sqlalchemy.ext.asyncio import AsyncSession

from app.catalog.recordings import identities
from app.db import session_scope
from app.mixes.rank_eval import FEATURE_SCHEMA, Candidate, Dataset, Offer, Outcome
from app.mixes.taste_snapshot import utc
from app.models import PlayEvent, utcnow

MAX_CANDIDATES = 128
MAX_OFFERS_PER_USER = 2048
MAX_EXPORTED_EVENTS = 65536
RETENTION = timedelta(days=45)
EVENT_KINDS = ("exposure", "start", "progress", "finish", "skip", "like", "save", "replay", "error", "interrupted", "select")

_snapshots = Table(
    "recommendation_offer_snapshots", MetaData(),
    Column("user_id", Integer, primary_key=True),
    Column("offer_id", String, primary_key=True),
    Column("request_id", String),
    Column("session_id", String),
    Column("offered_at", DateTime),
    Column("policy_version", String),
    Column("strict_filter", Boolean),
    Column("feature_schema", String),
    Column("candidates", JSON),
)


@dataclass(frozen=True, slots=True)
class OfferCandidate:
    """One visible item, with optional signals measured before the offer is returned."""

    item_id: str
    ref: str
    nd_song_id: str | None
    v2_score: float
    facet_similarity: float | None = None
    session_similarity: float | None = None
    language_match: float | None = None
    genre_match: float | None = None
    artist_fatigue: float | None = None
    artist_key: str = ""


def _bounded_float(value: float | None, low: float, high: float) -> float | None:
    return value if value is not None and math.isfinite(value) and low <= value <= high else None


async def record_snapshot(*, user_id: int, offer_id: str, session_id: str, request_id: str,
                          policy_version: str, strict_filter: bool, candidates: Iterable[OfferCandidate]) -> bool:
    """Write the delivered offer in its own transaction after the request's catalog reads."""
    # Background language evidence can commit during response assembly. Start from a fresh
    # SQLite snapshot and reserve the write before checking identities and earlier offers.
    async with session_scope() as session:
        await session.execute(text("BEGIN IMMEDIATE"))
        return await remember(session, user_id=user_id, offer_id=offer_id, session_id=session_id,
                              request_id=request_id, policy_version=policy_version,
                              strict_filter=strict_filter, candidates=candidates)


async def remember(s: AsyncSession, *, user_id: int, offer_id: str, session_id: str, request_id: str,
                   policy_version: str, strict_filter: bool, candidates: Iterable[OfferCandidate]) -> bool:
    """Save the first observed version of an offer in the caller's transaction."""
    if not all(0 < len(value) <= 64 for value in (offer_id, session_id, request_id, policy_version)):
        return False
    frozen = [c for c in islice(candidates, MAX_CANDIDATES)
              if 0 < len(c.item_id) <= 64 and 0 < len(c.ref) <= 128 and math.isfinite(c.v2_score)]
    if not frozen:
        return False
    fields = _snapshots.c
    existing = select(fields.offer_id).where(fields.user_id == user_id, fields.offer_id == offer_id)
    if await s.scalar(existing) is not None:
        return False
    offered_at = utcnow()
    refs = {c.ref for c in frozen}
    refs.update(f"nd:{c.nd_song_id}" for c in frozen if c.nd_song_id and len(c.nd_song_id) <= 64)
    verified = await identities(s, refs)
    payload, item_ids, recordings = [], set(), set()
    for c in frozen:
        nd = f"nd:{c.nd_song_id}" if c.nd_song_id and len(c.nd_song_id) <= 64 else None
        known, local = verified.get(c.ref), verified.get(nd) if nd else None
        if known and local and known != local:
            nd = None  # The two verified identities contradict one another.
        mbid = known or local
        recording = f"mb:{mbid}" if mbid else c.ref
        if c.item_id in item_ids or recording in recordings:
            continue
        item_ids.add(c.item_id)
        recordings.add(recording)
        candidate = Candidate(
            item_id=c.item_id, recording_id=recording, artist=c.artist_key[:128],
            features_at=offered_at.replace(tzinfo=UTC), eligible=True, v2_score=c.v2_score,
            facet_similarity=_bounded_float(c.facet_similarity, -1, 1),
            session_similarity=_bounded_float(c.session_similarity, -1, 1),
            language_match=_bounded_float(c.language_match, 0, 1), genre_match=_bounded_float(c.genre_match, 0, 1),
            artist_fatigue=_bounded_float(c.artist_fatigue, 0, 1),
        )
        payload.append({"features": candidate.model_dump(mode="json"),
                        "aliases": sorted({c.ref, recording, *([nd] if nd else [])})})
    result = await s.execute(insert(_snapshots).values(
        user_id=user_id, offer_id=offer_id, request_id=request_id, session_id=session_id,
        offered_at=offered_at, policy_version=policy_version, strict_filter=strict_filter,
        feature_schema=FEATURE_SCHEMA, candidates=payload,
    ).on_conflict_do_nothing(index_elements=[fields.user_id, fields.offer_id]))
    if result.rowcount == 1:
        await prune(s, user_id=user_id, now=offered_at)
    return result.rowcount == 1


async def prune(s: AsyncSession, *, user_id: int | None = None, now: datetime | None = None) -> int:
    """Expire global age or enforce age and count limits for one writing owner."""
    fields = _snapshots.c
    expired = fields.offered_at < utc(now or utcnow()) - RETENTION
    if user_id is None:
        stmt = delete(_snapshots).where(expired)
    else:
        old_ids = select(fields.offer_id).where(fields.user_id == user_id).order_by(
            fields.offered_at.desc(), fields.offer_id.desc(),
        ).offset(MAX_OFFERS_PER_USER)
        stmt = delete(_snapshots).where(fields.user_id == user_id, or_(expired, fields.offer_id.in_(old_ids)))
    result = await s.execute(stmt)
    return result.rowcount


def _event_matches(event: PlayEvent, aliases: set[str], recording_id: str) -> bool:
    if event.recording_mbid and recording_id.startswith("mb:"):
        return f"mb:{event.recording_mbid}" == recording_id
    return event.ref in aliases or bool(event.nd_song_id and f"nd:{event.nd_song_id}" in aliases)


async def export_dataset(s: AsyncSession, *, user_id: int, start: datetime, as_of: datetime) -> Dataset:
    """Read one authorized account. The caller owns consent and any file destination."""
    cutoff, since = utc(as_of), utc(start)
    if since >= cutoff:
        raise ValueError("start must precede as_of")
    fields = _snapshots.c
    stmt = select(_snapshots).where(
        fields.user_id == user_id, fields.offered_at >= since, fields.offered_at <= cutoff,
        fields.feature_schema == FEATURE_SCHEMA,
    ).order_by(fields.offered_at, fields.offer_id).limit(MAX_OFFERS_PER_USER)
    offers, items = [], {}
    for row in (await s.execute(stmt)).mappings():
        pool = tuple(Candidate.model_validate(part["features"]) for part in row["candidates"])
        for candidate, part in zip(pool, row["candidates"], strict=True):
            items[row["offer_id"], candidate.item_id] = (candidate, set(part["aliases"]))
        # A client retry may reuse a request ID across wave revisions. Each offer has its own evaluation pool.
        offers.append(Offer(request_id=row["offer_id"], session_id=row["session_id"], candidates=pool,
                            offered_at=row["offered_at"].replace(tzinfo=UTC), policy_version=row["policy_version"],
                            strict_filter=row["strict_filter"]))
    if not offers:
        return Dataset(feature_schema=FEATURE_SCHEMA, kind="recorded", offers=(), events=())
    query = select(PlayEvent).join(_snapshots, (PlayEvent.user_id == fields.user_id)
                                   & (PlayEvent.offer_id == fields.offer_id) & (PlayEvent.request_id == fields.request_id))
    query = query.where(
        PlayEvent.user_id == user_id, fields.offered_at >= since, fields.offered_at <= cutoff,
        fields.feature_schema == FEATURE_SCHEMA, PlayEvent.target_type == "track",
        PlayEvent.client.not_in(("navidrome", "import", "qa")), ~func.lower(PlayEvent.client).endswith("-debug"),
        PlayEvent.session_id == fields.session_id, PlayEvent.kind.in_(EVENT_KINDS),
        PlayEvent.ts >= fields.offered_at, PlayEvent.ts <= PlayEvent.received_at, PlayEvent.received_at <= cutoff,
    ).order_by(PlayEvent.ts, PlayEvent.id).execution_options(yield_per=500)
    events = []
    stream = await s.stream_scalars(query)
    try:
        async for event in stream:
            found = items.get((event.offer_id, event.item_id))
            if not found or not _event_matches(event, found[1], found[0].recording_id):
                continue
            position = (event.listened_ms / 1000 if event.kind == "skip" and event.listened_ms is not None
                        else event.position_s)
            events.append(Outcome(
                event_id=event.event_id, request_id=event.offer_id, item_id=event.item_id,
                recording_id=found[0].recording_id, occurred_at=event.ts.replace(tzinfo=UTC),
                received_at=event.received_at.replace(tzinfo=UTC),
                kind="exit" if event.kind == "interrupted" else event.kind, position_s=_bounded_float(position, 0, math.inf),
            ))
            if len(events) > MAX_EXPORTED_EVENTS:
                raise ValueError("too many evaluation events; request a shorter interval")
    finally:
        await stream.close()
    return Dataset(feature_schema=FEATURE_SCHEMA, kind="recorded", offers=tuple(offers), events=tuple(events))
