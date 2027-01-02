"""Schedule and atomically publish snapshots of independent personal mixes."""

from __future__ import annotations

from datetime import date, datetime, timedelta
from uuid import uuid4
from zoneinfo import ZoneInfo, ZoneInfoNotFoundError

from sqlalchemy import JSON, func, literal, select, update
from sqlalchemy.dialects.sqlite import insert
from sqlalchemy.ext.asyncio import AsyncSession

from app.catalog.models import CatalogTrack
from app.config import get_settings
from app.db import session_scope
from app.jobs.queue import handler, notify
from app.mixes import build, core, genres, personal
from app.mixes.taste import build_profile
from app.models import Job, Mix, MixItem, MixSettings, PersonalMixSeries, PersonalMixSnapshot, User, utcnow

KIND = "personal_mix_build"
EDITION_VERSION = 2
REFRESH_INTERVAL = timedelta(minutes=15)


def period_at(hour: int, now: datetime | None = None) -> date:
    local = build.local_now(now)
    return (local - timedelta(days=int(local.hour < hour))).date()


def next_refresh_at(hour: int) -> float:
    local = core.next_build_at(hour)
    try:
        return local.replace(tzinfo=ZoneInfo(get_settings().timezone)).timestamp()
    except (ValueError, ZoneInfoNotFoundError):
        return local.astimezone().timestamp()


async def latest(s: AsyncSession, user_id: int) -> PersonalMixSnapshot | None:
    stmt = select(PersonalMixSnapshot).where(PersonalMixSnapshot.user_id == user_id).order_by(
        PersonalMixSnapshot.period.desc(), PersonalMixSnapshot.id.desc()).limit(1)
    return await s.scalar(stmt)


async def personal_rows(s: AsyncSession, snapshot_id: int) -> list[tuple[Mix, PersonalMixSeries]]:
    return [(mix, series) for mix, series in (await s.execute(select(Mix, PersonalMixSeries).join(
        PersonalMixSeries, PersonalMixSeries.id == Mix.personal_series_id,
    ).where(Mix.personal_snapshot_id == snapshot_id, Mix.status == "active").order_by(Mix.id))).all()]


async def request(s: AsyncSession, user_id: int, period: date, *, manual=False,
                  now: datetime | None = None, series_id: str | None = None,
                  snapshot_id: int | None = None) -> bool:
    """Coalesce scheduled periods and serialize writers with the active-job index."""
    now = now or utcnow()
    payload = {"user_id": user_id, "period": period.isoformat(), "edition": EDITION_VERSION}
    if series_id:
        mix = await active_series_mix(s, snapshot_id, series_id)
        if mix is None or mix.user_id != user_id:
            return False
        payload.update(series_id=series_id, snapshot_id=snapshot_id, mix_id=mix.id)
        unseen = select(Mix.id).where(Mix.id == mix.id, Mix.status == "active").exists()
    else:
        owner = (Job.kind == KIND, func.json_extract(Job.payload_json, "$.user_id") == user_id,
                 func.json_extract(Job.payload_json, "$.series_id").is_(None))
        if manual:
            recent = Job.created_at > now - REFRESH_INTERVAL
        else:
            recent = (func.json_extract(Job.payload_json, "$.period") == period.isoformat()) & (
                func.json_extract(Job.payload_json, "$.edition") == EDITION_VERSION)
        unseen = ~select(Job.id).where(*owner, recent).exists()
    row = select(literal(KIND), literal(payload, JSON), literal(core.PRIORITY_MIX), literal(3),
                 literal(now), literal(now)).where(unseen)
    result = await s.execute(insert(Job).from_select(
        ["kind", "payload_json", "priority", "max_attempts", "created_at", "run_after"], row,
    ).on_conflict_do_nothing())
    return result.rowcount == 1


async def busy(s: AsyncSession, user_id: int) -> bool:
    return await s.scalar(select(Job.id).where(
        Job.kind == KIND, Job.status.in_(("queued", "running")),
        func.json_extract(Job.payload_json, "$.user_id") == user_id,
    ).limit(1)) is not None


async def schedule(now: datetime | None = None) -> list[int]:
    cfg = get_settings().cfg.mixes
    scheduled = []
    async with session_scope() as s:
        users = (await s.execute(select(User.id, MixSettings).outerjoin(MixSettings))).all()
        for user_id, settings in users:
            hour = settings.mix_hour if settings else cfg.default_hour
            period = period_at(hour, now)
            # Include users who have manually generated mixes even if they only use typed favorites.
            if not (settings and settings.artists_json) and not await core.has_history(s, user_id):
                if await latest(s, user_id) is None:
                    continue
            if await request(s, user_id, period, now=now):
                scheduled.append(user_id)
    if scheduled:
        notify()
    return scheduled


async def publish(s: AsyncSession, *, user_id: int, period: date, job_id: int,
                  basis: str, directions: list[personal.Direction]) -> PersonalMixSnapshot | None:
    if not directions:
        return None
    previous = await latest(s, user_id)
    if previous and (previous.period > period or previous.job_id >= job_id):
        return None
    rows = (await s.scalars(select(PersonalMixSeries).where(PersonalMixSeries.user_id == user_id)
                            .order_by(PersonalMixSeries.updated_at.desc(), PersonalMixSeries.id).limit(120))).all()
    series = {row.id: row for row in rows}
    recurring = personal.recurring_series(directions, {row.id: row.anchors for row in rows})
    # Prior snapshots predate numbering. Preserve their visible order on the first new build.
    previous_numbers: dict[str, int] = {}
    if previous:
        previous_mixes = (await s.scalars(select(Mix).where(
            Mix.personal_snapshot_id == previous.id, Mix.status == "active").order_by(Mix.id))).all()
        previous_moods = {series[m.personal_series_id].anchors.get("mood") for m in previous_mixes
                          if m.personal_series_id in series}
        if previous_moods.intersection(genres.MOOD_TITLES) - {d.anchors.get("mood") for d in directions}:
            return None
        previous_daily = [mix for mix in previous_mixes if mix.personal_series_id in series
                          and personal.kind(series[mix.personal_series_id].anchors) == "daily"]
        previous_numbers = {mix.personal_series_id: index for index, mix in enumerate(previous_daily, 1)}
    daily = [i for i, direction in enumerate(directions)
             if personal.kind(direction.anchors) == "daily"]
    numbers: dict[int, int] = {}
    for i in daily:
        row = series.get(recurring.get(i))
        if row:
            number = row.anchors.get("series_number", previous_numbers.get(row.id))
            if isinstance(number, int) and 1 <= number <= 6 and number not in numbers.values():
                numbers[i] = number
    free = iter(sorted(set(range(1, 7)) - set(numbers.values())))
    for i in daily:
        if i not in numbers:
            numbers[i] = next(free)
    snapshot = PersonalMixSnapshot(user_id=user_id, period=period, job_id=job_id, basis=basis)
    s.add(snapshot)
    await s.flush()
    for index, direction in enumerate(directions):
        row = series.get(recurring.get(index))
        if row is None:
            row = PersonalMixSeries(id=uuid4().hex, user_id=user_id)
            s.add(row)
        row.anchors = {**direction.anchors, "series_number": numbers[index]} if index in numbers else direction.anchors
        row.updated_at = snapshot.created_at
        await s.flush()
        await store_mix(s, snapshot, row, direction)
    if previous:
        await s.execute(update(Mix).where(Mix.personal_snapshot_id == previous.id, Mix.status == "active").values(
            status="closed", closed_at=snapshot.created_at))
    await s.flush()
    return snapshot


async def store_mix(s: AsyncSession, snapshot: PersonalMixSnapshot, row: PersonalMixSeries,
                    direction: personal.Direction) -> None:
    stats: dict[str, object] = {"personal_edition": EDITION_VERSION}
    if direction.daily_stats is not None:
        stats["daily"] = direction.daily_stats
    if direction.daily_stages is not None:
        stats["daily_stages"] = direction.daily_stages
    mix = Mix(user_id=snapshot.user_id, title=direction.title or "Микс", mode="normal", status="active",
              personal_snapshot_id=snapshot.id, personal_series_id=row.id,
              stats_json=stats)
    s.add(mix)
    await s.flush()
    for position, candidate in enumerate(direction.songs):
        s.add(MixItem(mix_id=mix.id, position=position, state="active", familiar=candidate.familiar,
                      ref=candidate.track.ref, nd_song_id=candidate.nd_song_id,
                      track_id=candidate.library_track_id, generator=candidate.generator,
                      score=candidate.score, features_json=candidate.features()))


async def active_series_mix(s: AsyncSession, snapshot_id: int, series_id: str) -> Mix | None:
    return await s.scalar(select(Mix).where(Mix.personal_snapshot_id == snapshot_id,
                                           Mix.personal_series_id == series_id, Mix.status == "active",
                                           func.json_extract(Mix.stats_json, "$.personal_edition") == EDITION_VERSION))


def read_candidate(item: MixItem) -> build.Cand:
    features = item.features_json or {}
    return build.Cand(CatalogTrack.model_validate(features.get("track")),
                      features.get("generators") or {item.generator: 0}, familiar=item.familiar,
                      nd_song_id=item.nd_song_id, library_track_id=item.track_id, score=item.score)


async def refresh_setup(s: AsyncSession, snapshot_id: int, series: PersonalMixSeries,
                        job_id: int, mix_id: int) -> personal.Refresh | None:
    mix = await active_series_mix(s, snapshot_id, series.id)
    if mix is None or mix.id != mix_id:
        return None
    rows = (await s.scalars(select(MixItem).join(Mix, MixItem.mix_id == Mix.id).where(
        Mix.personal_snapshot_id == snapshot_id, Mix.status == "active", MixItem.state == "active",
    ).order_by(MixItem.position))).all()
    return personal.Refresh(mix.title, series.anchors, [read_candidate(row) for row in rows if row.mix_id == mix.id],
                            [read_candidate(row) for row in rows if row.mix_id != mix.id], job_id)


async def publish_refresh(s: AsyncSession, *, user_id: int, snapshot_id: int, series_id: str,
                          mix_id: int, direction: personal.Direction) -> None:
    snapshot = await latest(s, user_id)
    if snapshot is None or snapshot.id != snapshot_id:
        return
    series = await s.get(PersonalMixSeries, series_id)
    mix = await active_series_mix(s, snapshot.id, series_id)
    if series is None or series.user_id != user_id or mix is None or mix.id != mix_id:
        return
    number = series.anchors.get("series_number")
    series.anchors = {**direction.anchors, "series_number": number} if number is not None else direction.anchors
    series.updated_at = utcnow()
    mix.status = "closed"
    mix.closed_at = series.updated_at
    await store_mix(s, snapshot, series, direction)


@handler(KIND)
async def handle_build(job: Job) -> None:
    user_id = int(job.payload_json["user_id"])
    period = date.fromisoformat(job.payload_json["period"])
    series_id = job.payload_json.get("series_id")
    snapshot_id = job.payload_json.get("snapshot_id")
    mix_id = job.payload_json.get("mix_id")
    refresh = None
    async with session_scope() as s:
        user = await s.get(User, user_id)
        previous = await latest(s, user_id)
        if user is None or (previous and (previous.period > period or previous.job_id >= job.id)):
            return
        if series_id:
            if previous is None or previous.id != snapshot_id:
                return
            series = await s.get(PersonalMixSeries, series_id)
            if series is None or series.user_id != user_id:
                return
            refresh = await refresh_setup(s, snapshot_id, series, job.id, mix_id)
            if refresh is None:
                return
        settings = await s.get(MixSettings, user_id)
        mode = settings.mode if settings else "normal"
        profile = await build_profile(s, user, model="v2")
    cfg = get_settings().cfg.mixes
    basis, groups = await personal.directions(profile, user, mode, period, cfg, refresh=refresh)
    # Never replace a working edition with a partial mood card. A new listener
    # can still receive daily mixes before enough recording evidence accumulates.
    groups = [g for g in groups if not g.anchors.get("mood") or len(g.songs) == personal.MOOD_SIZE]
    async with session_scope() as s:
        if refresh and groups:
            await publish_refresh(s, user_id=user_id, snapshot_id=snapshot_id, series_id=series_id,
                                  mix_id=mix_id, direction=groups[0])
        elif not refresh and await s.get(User, user_id) is not None:
            await publish(s, user_id=user_id, period=period, job_id=job.id, basis=basis, directions=groups)
