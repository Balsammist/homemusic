"""Manual mix rebuilds. Wake workers only after the job transaction commits."""

from sqlalchemy.ext.asyncio import AsyncSession

from app.jobs.queue import notify
from app.mixes import core, personal_store
from app.models import User


class UserMissing(Exception):
    pass


class SeriesMissing(Exception):
    pass


async def rebuild_today(s: AsyncSession, user_id: int) -> bool:
    if await s.get(User, user_id) is None:
        raise UserMissing
    queued = await core.enqueue_build(s, user_id, priority=0)
    await s.commit()
    # An admin rebuild also wakes an existing job.
    notify()
    return queued


async def refresh_personal(s: AsyncSession, user_id: int, series_id: str | None = None) -> bool:
    if series_id is None:
        settings = await core.settings_of(s, user_id)
        queued = await personal_store.request(s, user_id, personal_store.period_at(settings.mix_hour), manual=True)
    else:
        snapshot = await personal_store.latest(s, user_id)
        if snapshot is None or await personal_store.active_series_mix(s, snapshot.id, series_id) is None:
            raise SeriesMissing
        queued = await personal_store.request(s, user_id, snapshot.period, manual=True,
                                              series_id=series_id, snapshot_id=snapshot.id)
    await s.commit()
    if queued:
        notify()
    return queued
