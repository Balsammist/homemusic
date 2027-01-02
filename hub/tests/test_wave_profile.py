"""Failures during a profile refresh must never publish a new cache key."""

import asyncio
from contextlib import asynccontextmanager
from types import SimpleNamespace
from unittest.mock import AsyncMock, Mock

import pytest

from app.mixes import taste_select, wave
from app.mixes.taste_math import V2Profile


@pytest.mark.parametrize("cancel_at", ["build", "prepare"])
async def test_retry_refresh_after_interruption(monkeypatch, cancel_at):
    previous, fresh = Mock(spec=V2Profile), Mock(spec=V2Profile)
    rt = wave.Runtime(1, "normal", wave.State(taste_model="v2"), profile=previous,
                      profile_event_id=1, profile_until=float("inf"))
    user = SimpleNamespace(id=1)
    active = False

    @asynccontextmanager
    async def scope():
        nonlocal active
        active = True
        try:
            yield SimpleNamespace(scalar=AsyncMock(return_value=2))
        finally:
            active = False

    async def prepare(profile):
        assert not active
        if cancel_at == "prepare" and prepare_mock.await_count == 1:
            raise asyncio.CancelledError

    prepare_mock = AsyncMock(side_effect=prepare)
    build = AsyncMock(side_effect=[asyncio.CancelledError(), fresh] if cancel_at == "build" else [fresh, fresh])
    monkeypatch.setattr(wave, "session_scope", scope)
    monkeypatch.setattr(wave, "build_profile", build)
    monkeypatch.setattr(taste_select, "prepare", prepare_mock)
    with pytest.raises(asyncio.CancelledError):
        await wave._profile(rt, user)
    assert rt.profile is previous and rt.profile_event_id == 1
    assert await wave._profile(rt, user) is fresh
    assert rt.profile_event_id == 2
    assert await wave._profile(rt, user) is fresh
    assert build.await_count == 2
