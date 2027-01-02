"""A new account can open Home and start a wave before either request has finished."""

import asyncio

import pytest
from sqlalchemy.ext.asyncio import AsyncSession

from app.config import get_settings
from app.models import MixSettings
from tests.test_wave import env  # noqa: F401


@pytest.mark.parametrize("edit", [False, True])
async def test_first_wave_races_with_mix_settings(env, monkeypatch, edit):  # noqa: F811
    client = env["client"]
    barrier = asyncio.Barrier(2)
    get = AsyncSession.get

    async def simultaneous_read(session, entity, ident, **kwargs):
        row = await get(session, entity, ident, **kwargs)
        if entity is MixSettings and ident == env["admin"] and row is None:
            # Both transactions must observe the missing row before either inserts it.
            await asyncio.wait_for(barrier.wait(), timeout=5)
        return row

    monkeypatch.setattr(AsyncSession, "get", simultaneous_read)
    path = "/api/mixes/settings"
    changes = {"mode": "discover", "mix_hour": 17}
    mix, wave = await asyncio.gather(
        client.put(path, json=changes) if edit else client.get("/api/mixes/today"),
        client.post("/api/wave/start", json={}),
    )

    assert mix.status_code == 200
    assert wave.status_code == 409  # No listening history yet.
    saved = (await client.get(path)).json()
    assert saved == (mix.json() if edit else mix.json()["settings"])
    expected = changes if edit else {"mode": "normal", "mix_hour": get_settings().cfg.mixes.default_hour}
    assert saved["mode"] == expected["mode"]
    assert saved["mix_hour"] == expected["mix_hour"]
