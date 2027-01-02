import asyncio

import pytest

from app.mixes import wave
from tests.support import app_client
from tests.test_mixes import add_user
from tests.test_wave import env as env
from tests.test_wave import fake_sources, tr


async def test_presets_are_account_owned_and_updates_compare_revision(env):
    client = env["client"]
    path = "/api/wave/presets"
    builtin = next(p for p in (await client.get(path)).json() if p["id"] == "russian")
    assert builtin["builtin"] and builtin["options"]["language_policy"]["languages"] == ["ru"]
    body = {"name": "  Вечер  ", "options": {"mood": "calm", "seed": {"ref": "dz:100"}, "seed_as_anchor": True}}
    created = await client.post(path, json=body)
    assert created.status_code == 201, created.text
    preset = created.json()
    assert preset["name"] == "Вечер" and preset["revision"] == 1
    target = f"{path}/{preset['id']}"
    await add_user("separate")
    async with app_client(env["app"], ("separate", "pw")) as other:
        assert preset["id"] not in [p["id"] for p in (await other.get(path)).json()]
        assert (await other.put(f"{target}?revision=1", json=body)).status_code == 404
        assert (await other.post("/api/wave/start", json={"preset_id": preset["id"]})).status_code == 404
    edits = await asyncio.gather(
        client.put(f"{target}?revision=1", json={**body, "name": "Тихий вечер"}),
        client.put(f"{target}?revision=1", json={**body, "name": "Утро"}),
    )
    assert sorted(edit.status_code for edit in edits) == [200, 409]
    assert (await client.delete(f"{target}?revision=1")).status_code == 409
    assert (await client.delete(f"{target}?revision=2")).status_code == 204
    assert (await client.delete(f"{path}/russian?revision=1")).status_code == 403


async def test_custom_preset_releases_connection_before_provider_lookup(env, monkeypatch):
    from app.db import engine

    client = env["client"]
    created = await client.post("/api/wave/presets", json={"name": "Утро", "options": {"seed": {"ref": "dz:100"}}})
    assert created.status_code == 201
    request = {"preset_id": created.json()["id"], "preset_revision": 1}
    fake_sources(monkeypatch, [tr(i) for i in range(5000, 5020)])
    pool = engine().sync_engine.pool
    before = pool.checkedout()
    observed = []
    start = wave.start

    async def checked_start(*args, **kwargs):
        observed.append(pool.checkedout())
        return await start(*args, **kwargs)

    monkeypatch.setattr(wave, "start", checked_start)
    stale = await client.post("/api/wave/start", json={**request, "preset_revision": 2})
    assert stale.status_code == 409 and stale.json()["detail"] == "wave_preset_changed"
    result = await client.post("/api/wave/start", json=request)
    assert result.status_code == 200 and result.json()["preset_revision"] == 1
    assert observed == [before] == [0]


async def test_wave_pins_preset_and_buffer_retries_do_not_advance_twice(env, monkeypatch):
    client = env["client"]
    fake_sources(monkeypatch, [tr(i) for i in range(5000, 5020)])
    monkeypatch.setattr(wave, "_refill", lambda *args: None)
    async def evidence(refs):
        return {ref: {"calm"} for ref in refs}

    monkeypatch.setattr(wave.genres, "evidence", evidence)
    options = {"seed": {"ref": "dz:100"}, "seed_as_anchor": True, "mood": "calm"}
    created = await client.post("/api/wave/presets", json={"name": "Вечер", "options": options})
    preset_id = created.json()["id"]
    request = {"preset_id": preset_id, "preset_revision": 1}
    started = await client.post("/api/wave/start", json=request)
    assert started.status_code == 200, started.text
    wave1 = started.json()
    assert wave1["buffer_revision"] == wave1["preset_revision"] == 1
    assert wave1["mood"] == "calm" and wave1["tracks"]
    assert (await client.post("/api/wave/start", json={**request, "mood": "energetic"})).status_code == 422
    updated = await client.put(f"/api/wave/presets/{preset_id}?revision=1",
                               json={"name": "Утро", "options": {**options, "mood": "energetic"}})
    assert updated.status_code == 200, updated.text
    assert (await client.post("/api/wave/start", json=request)).status_code == 409
    url = f"/api/wave/{wave1['session_id']}/next"
    payload = {"append": True, "buffer_revision": 1, "request_id": "test-next"}
    response = await client.post(url, json=payload)
    assert response.status_code == 200, response.text
    wave2 = response.json()
    assert wave2["buffer_revision"] == 2 and wave2["preset_revision"] == 1 and wave2["mood"] == "calm"
    assert wave2["tracks"]
    first = wave2["tracks"][0]
    offer = {k: v for k, v in first["offer"].items() if k != "buffer_revision"}
    from app.models import utcnow
    observation = {**offer, "ref": first["ref"], "kind": "exposure", "client": "recs-test",
                   "ts": utcnow().isoformat(), "event_id": "visible-offer"}
    journal = await client.post("/api/plays/events", json={"events": [observation, observation]})
    assert journal.json()["accepted"] == journal.json()["duplicates"] == 1, journal.text
    await wave.reset()
    retried = await client.post(url, json=payload)
    assert retried.status_code == 200, retried.text
    assert retried.json()["tracks"] == wave2["tracks"]
    assert retried.json()["buffer_revision"] == 2
    blocker = asyncio.create_task(asyncio.Event().wait())
    runtime = wave._rt[wave1["session_id"]]
    runtime.tasks.add(blocker)
    held_pool, runtime.state.pool = runtime.state.pool, {}

    async def no_wait(*args, **kwargs):
        raise AssertionError("a replay or revision conflict must not wait for retrieval")

    try:
        with monkeypatch.context() as patch:
            patch.setattr(wave.asyncio, "wait", no_wait)
            assert (await client.post(url, json=payload)).json()["tracks"] == wave2["tracks"]
            rejected = await client.post(url, json={**payload, "request_id": "unrelated"})
            assert rejected.status_code == 409
    finally:
        runtime.state.pool = held_pool
        runtime.tasks.discard(blocker)
        blocker.cancel()
        await asyncio.gather(blocker, return_exceptions=True)
    legacy = await client.post(url, json={"append": True})
    assert legacy.status_code == 200 and legacy.json()["buffer_revision"] == 3
    assert (await client.post(url.replace("/next", "/retire"))).status_code == 204
    await wave.reset()
    assert (await client.post(url, json={"append": True})).status_code == 404


async def test_strict_genre_uses_verified_playback_tags_and_hierarchy(env, monkeypatch):
    from app.db import session_scope
    from app.models import Track

    client = env["client"]
    fake_sources(monkeypatch, [tr(i) for i in range(5000, 5005)])
    monkeypatch.setattr(wave, "_refill", lambda *args: None)
    async with session_scope() as session:
        for i, genre in enumerate(("Alternative Rock", "Jazz", "джаз", None, "Art Rock"), 5000):
            session.add(Track(uid=f"style-{i}", path=f"{i}.flac", nd_song_id=f"style-{i}", deezer_track_id=str(i),
                              artist=f"Артист {i}", title=f"Песня {i}", fingerprint=f"style-{i}",
                              duration_s=200, genre=genre))
    result = await client.post("/api/wave/start", json={
        "seed": {"ref": "dz:100"}, "seed_as_anchor": True,
        "tuning": {"genres": ["рок"], "strict_genre": True, "novelty": 1, "repeat_days": 0},
    })
    assert result.status_code == 200, result.text
    assert result.json()["deficit"] == "genre_candidates_exhausted"
    assert {t["wave_playback_ref"] for t in result.json()["tracks"]} == {"nd:style-5000", "nd:style-5004"}
    assert all(t["vocal_language_ref"] is None for t in result.json()["tracks"])


@pytest.mark.parametrize("options", [
    {"preset_id": "russian"},
    {"mood": "sad", "language_policy": {"mode": "strict", "languages": ["ru"]}},
    {"tuning": {"genres": ["rock"], "strict_genre": True}},
    {"mood": "calm_sad", "language_policy": {"mode": "strict", "languages": ["ru"]},
     "tuning": {"genres": ["rock"], "strict_genre": True}},
])
async def test_strict_wave_starts_without_waiting_for_remote_sources(env, monkeypatch, options):
    from app.db import session_scope
    from app.models import Track

    client = env["client"]
    remote = asyncio.Event()

    async def unavailable():
        await remote.wait()
        return []

    monkeypatch.setattr(wave, "generators", lambda *_: {"deezer_radio": unavailable})
    async with session_scope() as session:
        for i in range(10):
            session.add(Track(uid=f"fast-{i}", path=f"fast-{i}.flac", nd_song_id=f"fast-{i}",
                              artist=f"Артист {i}", title=f"Песня {i}", fingerprint=f"fast-{i}",
                              duration_s=200, genre="Art Rock; Sad; Calm" if i < 7 else "Jazz; Sad; Calm",
                              vocal_language_tags=["ru"] if i >= 2 else ["en"]))
    try:
        result = await asyncio.wait_for(client.post("/api/wave/start", json=options), timeout=3)
        assert result.status_code == 200, result.text
        data = result.json()
        assert len(data["tracks"]) == 5
        for track in data["tracks"]:
            index = int(track["wave_playback_ref"].removeprefix("nd:fast-"))
            if "tuning" in options:
                assert index < 7
            if "language_policy" in options or "preset_id" in options:
                assert index >= 2 and track["vocal_language_ref"] == track["wave_playback_ref"]
    finally:
        remote.set()


async def test_update_and_delete_cannot_both_use_the_same_revision(env):
    client = env["client"]
    path = "/api/wave/presets"
    body = {"name": "First", "options": {}}
    created = await client.post(path, json=body)
    assert created.status_code == 201
    preset_id = created.json()["id"]
    target = f"{path}/{preset_id}?revision=1"

    edit, removal = await asyncio.gather(
        client.put(target, json={**body, "name": "Second"}),
        client.delete(target),
    )

    saved = [row for row in (await client.get(path)).json() if row["id"] == preset_id]
    if edit.status_code == 200:
        assert removal.status_code == 409 and removal.json() == {"detail": "wave_preset_changed"}
        assert saved == [edit.json()]
        assert saved[0]["revision"] == 2 and saved[0]["name"] == "Second"
    else:
        assert removal.status_code == 204
        assert edit.status_code == 404 and edit.json() == {"detail": "wave_preset_not_found"}
        assert not saved
