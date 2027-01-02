from types import SimpleNamespace
from unittest.mock import AsyncMock

import pytest

from app.mixes import rebuild


@pytest.mark.parametrize("series", [None, "one"])
@pytest.mark.parametrize("queued", [True, False])
async def test_personal_notify_after_commit(monkeypatch, series, queued):
    calls = []
    session = AsyncMock()
    session.commit.side_effect = lambda: calls.append("commit")
    monkeypatch.setattr(rebuild, "notify", lambda: calls.append("notify"))
    monkeypatch.setattr(rebuild.core, "settings_of", AsyncMock(return_value=SimpleNamespace(mix_hour=4)))
    store = rebuild.personal_store
    monkeypatch.setattr(store, "latest", AsyncMock(return_value=SimpleNamespace(id=5, period="day")))
    monkeypatch.setattr(store, "active_series_mix", AsyncMock(return_value=object()))
    monkeypatch.setattr(store, "period_at", lambda hour: "today")
    request = AsyncMock(return_value=queued)
    monkeypatch.setattr(store, "request", request)
    assert await rebuild.refresh_personal(session, 7, series) is queued
    assert calls == (["commit", "notify"] if queued else ["commit"])
    if series:
        request.assert_awaited_once_with(session, 7, "day", manual=True, series_id=series, snapshot_id=5)
    else:
        request.assert_awaited_once_with(session, 7, "today", manual=True)


async def test_rebuild_failure_does_not_wake_worker(monkeypatch):
    session = AsyncMock()
    session.commit.side_effect = RuntimeError
    monkeypatch.setattr(rebuild.core, "enqueue_build", AsyncMock(return_value=True))
    monkeypatch.setattr(rebuild, "notify", lambda: pytest.fail("not committed"))
    with pytest.raises(RuntimeError):
        await rebuild.rebuild_today(session, 7)
