"""SQLite transactions for wave sessions, playback events and delivery analytics."""

from __future__ import annotations

import logging
from datetime import datetime, timedelta
from typing import TYPE_CHECKING, Any

from sqlalchemy import and_, func, or_, select, update
from sqlalchemy.dialects.sqlite import insert as sqlite_insert
from sqlalchemy.ext.asyncio import AsyncSession

from app.catalog.models import CatalogTrack
from app.db import session_scope
from app.matching.normalize import fingerprint
from app.mixes import build
from app.mixes.wave_rank import top_generator
from app.mixes.wave_state import State
from app.models import PlayEvent, WaveItem, WaveSession, utcnow

if TYPE_CHECKING:
    from app.plays import Recorded

log = logging.getLogger(__name__)

PLAY_KINDS = ("start", "skip", "finish")

IDLE = timedelta(hours=24)  # a session not asked for this long is over
KEEP = timedelta(days=7)  # ... and this long: its state is cleared to a summary (`CLEARED_KEYS`), the row stays
CLEARED_KEYS = ("version", "taste_model", "gens", "started", "started_familiar", "skips", "seeds_used", "downloads")


async def create(sid: str, user_id: int, mode: str, seed: dict[str, Any] | None, *,
                 origin: str | None, client: str | None, restart_of: str | None, taste_model: str,
                 request: dict[str, Any] | None) -> None:
    async with session_scope() as s:
        s.add(WaveSession(id=sid, user_id=user_id, mode=mode, seed_json=seed, state_json={}, origin=origin,
                          client=client, restart_of=restart_of, taste_model=taste_model, request_json=request))


async def recent_recordings(db: AsyncSession, user_id: int, repeat_days: int | None) -> set[str]:
    if not repeat_days:
        return set()
    plays = (select(PlayEvent.context, PlayEvent.ref, PlayEvent.nd_song_id)
             .where(PlayEvent.user_id == user_id, PlayEvent.ts >= utcnow() - timedelta(days=repeat_days),
                    PlayEvent.ts <= utcnow(), PlayEvent.context.like("wave:%"), PlayEvent.kind.in_(PLAY_KINDS))
             .distinct().subquery())
    recent = await db.execute(select(WaveItem.artist, WaveItem.title).join(
        plays, and_(plays.c.context == "wave:" + WaveItem.session_id,
                    or_(plays.c.ref == WaveItem.ref, plays.c.nd_song_id == WaveItem.nd_song_id)),
    ).where(WaveItem.user_id == user_id).distinct())
    return {f"song:{fingerprint(artist, title)}" for artist, title in recent if artist and title}


async def load(sid: str, user_id: int) -> tuple[str, State] | None:
    """Return the mode and restored queue only for an active session owned by this user."""
    async with session_scope() as s:
        row = await s.get(WaveSession, sid)
        if row is None or row.user_id != user_id or row.updated_at < utcnow() - IDLE:
            return None
        data = row.state_json or {}
        st = State.load(data)
        if "recent_recordings" not in data:
            st.recent_recordings = await recent_recordings(s, user_id, st.repeat_days)
        if not st.unique_recordings:
            st.unique_recordings = True
            st.search_continuation = row.origin == "search"
            for played in st.played:
                if played.track:
                    st.mark_heard(build.Cand(track=CatalogTrack.model_validate(played.track),
                                             nd_song_id=played.nd_song_id))
            if st.heard:
                items = await s.execute(select(WaveItem.ref, WaveItem.nd_song_id, WaveItem.artist, WaveItem.title)
                                        .where(WaveItem.session_id == sid))
                for ref, nd, artist, title in items:
                    if ref in st.heard or f"nd:{nd}" in st.heard or fingerprint(artist, title) in st.heard:
                        st.heard_recordings.add(f"song:{fingerprint(artist, title)}")
        if "seen" not in data:
            # Legacy state has no event ledger. Preserve its already-saved learning
            # rather than applying the old journal again when an offline client retries.
            st.seen.update((await s.execute(select(PlayEvent.event_id).where(
                PlayEvent.user_id == user_id, PlayEvent.context == f"wave:{sid}",
                PlayEvent.received_at <= row.updated_at))).scalars())
        return row.mode, st


async def save(sid: str, user_id: int, state: State, *, tracks: list[build.Cand] | None = None,
               values: dict[str, float] | None = None) -> None:
    """Commit the buffer even when the optional analytics write fails."""
    async with session_scope() as s:
        row = await s.get(WaveSession, sid)
        if row is not None:
            row.state_json, row.updated_at = state.dump(), utcnow()
            if tracks:
                # Flush durable queue state before the optional analytics savepoint.
                await s.flush()
                try:
                    async with s.begin_nested():
                        await save_items(s, sid, user_id, tracks, values or {})
                except Exception:
                    log.exception("wave %s: handed out tracks not recorded", sid)


async def save_items(s: AsyncSession, sid: str, user_id: int, tracks: list[build.Cand],
                     values: dict[str, float], now: datetime | None = None) -> None:
    """What the wave handed out into `wave_items` (INSIGHTS.md 6.4): a track new to the session gets the next
    position; one handed out again (it went back to the pool, or the client still has it queued) counts once more,
    with its latest score, closeness and value."""
    if not tracks:
        return
    now = now or utcnow()
    refs = [c.track.ref for c in tracks]
    have = set((await s.execute(select(WaveItem.ref).where(WaveItem.session_id == sid,
                                                          WaveItem.ref.in_(refs)))).scalars())
    nxt = (await s.execute(select(func.coalesce(func.max(WaveItem.position) + 1, 0))
                           .where(WaveItem.session_id == sid))).scalar_one()
    rows = []
    for c in tracks:
        ref = c.track.ref
        rows.append(dict(session_id=sid, user_id=user_id, first_handed_at=now, last_handed_at=now, handed_count=1,
                         position=-1 if ref in have else nxt, ref=ref, nd_song_id=c.nd_song_id, key=c.key,
                         artist=(c.track.artist or "")[:256], title=(c.track.title or "")[:256],
                         generator=top_generator(c)[:32], gens=dict(c.gens), familiar=c.familiar,
                         score=c.score, sim=c.sim, value=values.get(ref)))
        if ref not in have:
            have.add(ref)
            nxt += 1
    q = sqlite_insert(WaveItem).values(rows)
    await s.execute(q.on_conflict_do_update(index_elements=["session_id", "ref"], set_={
        "handed_count": WaveItem.handed_count + 1, "last_handed_at": q.excluded.last_handed_at,
        "score": q.excluded.score, "sim": q.excluded.sim, "value": q.excluded.value}))


async def record(s: AsyncSession, sid: str, user_id: int, raw: list[Any]) -> tuple[Recorded, list[PlayEvent]]:
    """The session's events into the listening history (`play_events`, context `wave:<id>`); one the client stored
    already through `/api/plays/events` (the same `event_id`) gets that context. Returns the stored events too."""
    from app.plays import record_events

    context = f"wave:{sid}"
    events = [{**x, "context": context} if isinstance(x, dict) else x for x in raw]
    out = await record_events(s, user_id, events)
    ids = [x["event_id"] for x in events if isinstance(x, dict) and isinstance(x.get("event_id"), str)]
    rows: list[PlayEvent] = []
    if ids:
        await s.execute(update(PlayEvent).where(PlayEvent.user_id == user_id, PlayEvent.event_id.in_(ids),
                        or_(PlayEvent.context.is_(None), ~PlayEvent.context.like("wave:%"), PlayEvent.context == context))
                        .values(context=context))
        rows = list((await s.execute(select(PlayEvent).where(PlayEvent.user_id == user_id,
                                                             PlayEvent.event_id.in_(ids), PlayEvent.context == context)
                                     .order_by(PlayEvent.ts, PlayEvent.id))).scalars())
    return out, rows


async def record_retry(sid: str, user_id: int, played: list[Any]) -> tuple[dict[str, Any] | None, Recorded]:
    """A repeat can carry new events, but it must not increment next_calls."""
    async with session_scope() as s:
        row = await s.get(WaveSession, sid)
        seed = row.seed_json if row else None
        recorded, _ = await record(s, sid, user_id, played)
        return seed, recorded


async def record_next(sid: str, user_id: int, played: list[Any],
                      taste_model: str) -> tuple[dict[str, Any] | None, Recorded, list[PlayEvent]]:
    """Commit events and the request counter before profile refresh and selection."""
    async with session_scope() as s:
        recorded, events = await record(s, sid, user_id, played)
        if taste_model == "v2":
            journal = select(PlayEvent).where(
                PlayEvent.user_id == user_id, PlayEvent.context == f"wave:{sid}", PlayEvent.ts <= utcnow()
            ).order_by(PlayEvent.ts, PlayEvent.id)
            events = list(await s.scalars(journal))
        row = await s.get(WaveSession, sid)
        if row is not None:
            row.next_calls = (row.next_calls or 0) + 1
        return row.seed_json if row else None, recorded, events


async def clear_old(s: AsyncSession, now: datetime | None = None) -> list[str]:
    """Keep usage summaries and handed-out tracks. Return the IDs to evict from memory."""
    now = now or utcnow()
    rows = list((await s.execute(select(WaveSession).where(WaveSession.updated_at < now - KEEP,
                                                           WaveSession.cleared_at.is_(None)))).scalars())
    for row in rows:
        old = row.state_json or {}
        row.state_json = {"cleared": True, **{k: old[k] for k in CLEARED_KEYS if k in old}}
        row.cleared_at = now
    return [row.id for row in rows]
