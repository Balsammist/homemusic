"""Reproduce the wave HTTP contract and its durable effects in an isolated test profile."""

import asyncio
import json
from datetime import UTC, datetime, timedelta
from types import SimpleNamespace
from uuid import UUID

import pytest
from sqlalchemy import select

from app import plays
from app.api.schemas import WaveOut
from app.config import get_settings
from app.db import session_scope
from app.mixes import build, offer_store, taste, wave
from app.models import PlayEvent, WaveItem, WaveSession
from tests.test_mixes import add_event, add_track
from tests.test_wave import env, fake_sources, tr  # noqa: F401 - shared HTTP fixture

NOW = datetime(2026, 12, 30, 12)


def fixed_inputs(monkeypatch, model, *, pool_size=27):
    def clock():
        return NOW

    monkeypatch.setattr(get_settings().cfg.mixes, "taste_model", model)
    monkeypatch.setattr(plays, "utcnow", clock)
    monkeypatch.setattr(taste, "utcnow", clock)
    monkeypatch.setattr(wave, "utcnow", clock)
    # The same replay runs against releases from before session storage was extracted.
    if hasattr(wave, "wave_store"):
        monkeypatch.setattr(wave.wave_store, "utcnow", clock)
    monkeypatch.setattr(offer_store, "utcnow", clock)
    # Limit deterministic IDs to this session. Keep DB and authentication IDs independent.
    sequence = iter(range(1000, 9999))
    monkeypatch.setattr(wave, "uuid", SimpleNamespace(uuid4=lambda: UUID(int=next(sequence) << 64)))

    too_short = tr(6000).model_copy(update={"duration_s": 1})
    fake_sources(monkeypatch, [tr(5000 + i) for i in range(pool_size)] + [too_short])
    generators = wave.generators
    unavailable = asyncio.Event()

    async def offline():
        unavailable.set()
        raise ConnectionError("offline")

    def sources(*args, **kwargs):
        return {**generators(*args, **kwargs), "deezer_radio": offline}

    reasons = []
    keep = build.keep_reason

    def traced(candidate, *args, **kwargs):
        reason = keep(candidate, *args, **kwargs)
        reasons.append([candidate.track.ref, reason])
        return reason

    monkeypatch.setattr(wave, "generators", sources)
    monkeypatch.setattr(build, "keep_reason", traced)
    return unavailable, reasons


async def prime_history(user_id):
    for i in range(1, 5):
        await add_track(i)
        await add_event(user_id, "finish", nd=f"nd{i}", at=NOW - timedelta(days=10))


async def cancel_waiter(sid, user_id):
    runtime = wave._rt[sid]
    entered = asyncio.Event()

    async def request():
        entered.set()
        return await wave.next_batch(
            SimpleNamespace(id=user_id), sid, [], [], append=True, buffer_revision=1, request_id="cancel"
        )

    async with runtime.lock:
        task = asyncio.create_task(request())
        await entered.wait()
        task.cancel()
        with pytest.raises(asyncio.CancelledError):
            await task
    assert runtime.state.buffer_revision == 1


async def durable_state(sid, buffered, model):
    async with session_scope() as session:
        row = await session.get(WaveSession, sid)
        assert row.next_calls == 6
        assert row.state_json["buffer_revision"] == 7
        records = select(WaveItem).where(WaveItem.session_id == sid).order_by(WaveItem.position)
        items = (await session.scalars(records)).all()
        assert [item.ref for item in items] == buffered
        assert all(item.handed_count == 1 for item in items)
        fields = offer_store._snapshots.c
        query = select(fields.offer_id, fields.request_id, fields.candidates).where(fields.session_id == sid)
        offers = [list(offer) for offer in await session.execute(query.order_by(fields.offer_id))]
        assert len(offers) == (6 if model == "v2" else 0)
        deliveries = [
            [
                item.position,
                item.ref,
                item.generator,
                item.gens,
                item.familiar,
                item.score,
                item.sim,
                item.value,
                item.handed_count,
            ]
            for item in items
        ]
        return dict(calls=row.next_calls, deliveries=deliveries, offers=offers)


async def replace_mode(client, sid, mode):
    new_mode = {"normal": "discover", "discover": "favorites", "favorites": "normal"}[mode]
    response = await client.post("/api/wave/start", json={"mode": new_mode, "restart_of": sid})
    assert response.status_code == 200
    new = WaveOut.model_validate(response.json())
    assert new.session_id != sid and new.mode == new_mode
    assert (await client.post(f"/api/wave/{sid}/retire")).status_code == 204
    await wave.reset()
    late = await client.post(f"/api/wave/{sid}/next", json={})
    assert late.status_code == 404
    first = new.tracks[0].ref
    event = dict(
        event_id="fixture-start",
        ts=NOW.replace(tzinfo=UTC).isoformat(),
        kind="start",
        ref=first,
        client="native",
    )
    endpoint = f"/api/wave/{new.session_id}/next"
    body = dict(played=[event], request_id="replay-start", buffer_revision=new.buffer_revision)
    delivery = await client.post(endpoint, json=body)
    assert delivery.status_code == 200
    assert delivery.json()["recorded"]["accepted"] == 1
    await wave.reset()
    retry = await client.post(endpoint, json=body)
    assert retry.status_code == 200
    assert retry.json()["recorded"]["duplicates"] == 1
    assert retry.json()["tracks"] == delivery.json()["tracks"]
    await wave.settle(new.session_id)
    async with session_scope() as session:
        row = await session.get(WaveSession, new.session_id)
        assert (row.mode, row.restart_of, row.next_calls) == (new_mode, sid, 1)
        stmt = select(PlayEvent).where(PlayEvent.event_id == event["event_id"])
        saved = (await session.scalars(stmt)).one()
        assert saved.context == f"wave:{new.session_id}" and saved.ref == first and saved.kind == "start"
        stored = [saved.kind, saved.context, saved.ref, saved.event_id, saved.ts.isoformat()]
    return [response.json(), [late.status_code, late.json()], delivery.json(), retry.json(), stored]


@pytest.mark.parametrize("model", ["v1", "v2"])
@pytest.mark.parametrize("mode", ["normal", "discover", "favorites"])
async def test_wave_replay(env, monkeypatch, tmp_path, mode, model):  # noqa: F811 - pytest injects the imported fixture
    unavailable, reasons = fixed_inputs(monkeypatch, model)
    await prime_history(env["admin"])

    client = env["client"]
    response = await client.post("/api/wave/start", json={"mode": mode})
    assert response.status_code == 200, response.text[:240]
    first = response.json()
    batch = WaveOut.model_validate(first)
    sid = batch.session_id
    buffered = [track.ref for track in batch.tracks]
    assert len(buffered) == 5
    assert batch.tracks[0].offer.model_version == model
    assert unavailable.is_set() and ["dz:6000", "duration"] in reasons
    await cancel_waiter(sid, env["admin"])

    endpoint = f"/api/wave/{sid}/next"
    bad = await client.post(endpoint, json={"buffer_revision": "1"})
    assert bad.status_code == 422
    events = [first, [bad.status_code, bad.json()]]
    for index, size in enumerate([5, 5, 5, 5, 2, 0]):
        if index == 2:
            # Force both callers to recover the same persisted session.
            await wave.settle(sid)
            await wave.reset()
        body = dict(
            queued=buffered[-5:], request_id=f"sample-{index}", buffer_revision=batch.buffer_revision, append=True
        )
        result, retry = await asyncio.gather(client.post(endpoint, json=body), client.post(endpoint, json=body))
        assert result.status_code == retry.status_code == 200
        assert result.json() == retry.json()
        batch = WaveOut.model_validate(result.json())
        assert batch.buffer_revision == index + 2
        stale = await client.post(endpoint, json={**body, "request_id": f"stale-{index}"})
        assert stale.status_code == 409 and stale.json()["detail"] == "wave_buffer_changed"
        events.extend([result.json(), retry.json(), [stale.status_code, stale.json()]])
        refs = [track.ref for track in batch.tracks]
        assert len(refs) == size and not set(refs).intersection(buffered)
        buffered.extend(refs)

    await wave.settle(sid)
    assert len(buffered) == len(set(buffered)) == 27
    durable = await durable_state(sid, buffered, model)
    replacement = await replace_mode(client, sid, mode)
    snapshot = dict(
        mode=mode, events=events, durable=durable, replacement=replacement, reasons=reasons, prefetch=env["prefetched"]
    )
    # Keep the full ordered trace in pytest's temporary directory for cross-version comparison.
    (tmp_path / f"{model}-{mode}.json").write_text(json.dumps(snapshot, ensure_ascii=False, indent=2), encoding="utf-8")
    if mode == "normal" and model == "v1":
        schema = json.dumps(env["app"].openapi(), ensure_ascii=False, sort_keys=True, indent=2)
        (tmp_path / "openapi.json").write_text(schema, encoding="utf-8")


@pytest.mark.parametrize("model", ["v1", "v2"])
async def test_resume_after_event_commit(env, monkeypatch, tmp_path, model):  # noqa: F811
    """Cancellation after the play commits must not consume the next five positions."""
    fixed_inputs(monkeypatch, model)
    await prime_history(env["admin"])
    client = env["client"]
    response = await client.post("/api/wave/start", json={"mode": "normal"})
    assert response.status_code == 200
    batch = WaveOut.model_validate(response.json())
    sid = batch.session_id
    first = [track.ref for track in batch.tracks]
    await wave.settle(sid)
    event = dict(
        event_id="fixture-cancel-start",
        ts=NOW.replace(tzinfo=UTC).isoformat(),
        kind="start",
        ref=first[0],
        client="native",
    )
    body = dict(
        played=[event], queued=first[1:], append=True, request_id="resume", buffer_revision=batch.buffer_revision
    )
    endpoint = f"/api/wave/{sid}/next"

    async def checkpoint():
        async with session_scope() as session:
            row = await session.get(WaveSession, sid)
            state = row.state_json
            events = select(PlayEvent).where(PlayEvent.event_id == event["event_id"])
            saved = (await session.scalars(events)).one()
            assert (saved.ref, saved.context) == (first[0], f"wave:{sid}")
            items = select(WaveItem).where(WaveItem.session_id == sid).order_by(WaveItem.position)
            rows = (await session.scalars(items)).all()
            assert all(item.handed_count == 1 for item in rows)
            return dict(
                calls=row.next_calls,
                revision=state["buffer_revision"],
                request=state["last_request_id"],
                played=[item["ref"] for item in state["played"]],
                items=[item.ref for item in rows],
            )

    async def interrupted_profile(rt, user):
        # This await is the first one after the event transaction, before learn and delivery.
        raise asyncio.CancelledError

    with monkeypatch.context() as patch:
        patch.setattr(wave, "_profile", interrupted_profile)
        with pytest.raises(asyncio.CancelledError):
            await client.post(endpoint, json=body)
    before = await checkpoint()
    assert before == dict(calls=1, revision=1, request=None, played=[], items=first)

    await wave.reset()
    resumed = await client.post(endpoint, json=body)
    assert resumed.status_code == 200
    answer = resumed.json()
    assert answer["recorded"]["duplicates"] == 1 and answer["recorded"]["accepted"] == 0
    refs = [track["ref"] for track in answer["tracks"]]
    assert len(refs) == 5 and len(set(first + refs)) == 10
    await wave.settle(sid)
    after = await checkpoint()
    # next_calls counts attempts that committed events, whereas the buffer advanced only once.
    assert after == dict(calls=2, revision=2, request="resume", played=first[:1], items=first + refs)
    await wave.reset()
    retry = await client.post(endpoint, json=body)
    # The delivery is stable. Background sources have settled by the second restart.
    assert retry.status_code == 200 and retry.json() == {**answer, "pending": False}
    assert await checkpoint() == after
    snapshot = dict(before=before, resumed=answer, after=after, retry=retry.json())
    (tmp_path / f"{model}-cancel.json").write_text(json.dumps(snapshot, ensure_ascii=False, indent=2), encoding="utf-8")


@pytest.mark.parametrize("model", ["v1", "v2"])
async def test_wave_items_failure_keeps_delivery(env, monkeypatch, tmp_path, model):  # noqa: F811
    """A failed analytics insert must not undo the persisted queue or advance it twice."""
    from sqlalchemy import event

    from app.db import engine

    fixed_inputs(monkeypatch, model, pool_size=40)
    await prime_history(env["admin"])
    client = env["client"]
    start = await client.post("/api/wave/start", json={})
    assert start.status_code == 200
    first = WaveOut.model_validate(start.json())
    sid = first.session_id
    await wave.settle(sid)
    initial = [track.ref for track in first.tracks]
    endpoint = f"/api/wave/{sid}/next"
    body = dict(request_id="recover-items", buffer_revision=first.buffer_revision, append=True)
    steps = []

    def fail_items(conn, cursor, statement, parameters, context, executemany):
        if context.isupdate and context.compiled.statement.table.name == WaveSession.__tablename__:
            if "state_json" in statement:
                steps.append("state")
        elif statement.startswith("SAVEPOINT "):
            steps.append("savepoint")
        elif context.isinsert and context.compiled.statement.table.name == WaveItem.__tablename__:
            steps.append("items")
            raise RuntimeError("fixture: wave_items failed after insert")
        elif statement.startswith("ROLLBACK TO SAVEPOINT "):
            steps.append("rollback")

    db = engine().sync_engine
    event.listen(db, "after_cursor_execute", fail_items)
    try:
        response = await client.post(endpoint, json=body)
    finally:
        event.remove(db, "after_cursor_execute", fail_items)
    assert response.status_code == 200
    assert steps == ["state", "savepoint", "items", "rollback"]
    delivery = response.json()
    refs = [track["ref"] for track in delivery["tracks"]]
    queued = initial + refs
    assert len(queued) == len(set(queued)) == 10
    assert delivery["buffer_revision"] == 2

    async def read_state():
        async with session_scope() as session:
            row = await session.get(WaveSession, sid)
            saved = row.state_json
            assert row.next_calls == 1 and saved["buffer_revision"] == 2
            assert saved["last_request_id"] == body["request_id"] and saved["last_delivery"] == refs
            assert [item["track"]["ref"] for item in saved["out"]] == queued
            items = select(WaveItem.ref).where(WaveItem.session_id == sid).order_by(WaveItem.position)
            assert list(await session.scalars(items)) == initial
            return saved

    before = await read_state()
    await wave.reset()
    retry = await client.post(endpoint, json=body)
    assert retry.status_code == 200 and retry.json() == delivery
    assert list(wave._rt[sid].state.out) == queued
    assert await read_state() == before

    body.update(request_id="after-recovery", buffer_revision=2)
    following = await client.post(endpoint, json=body)
    assert following.status_code == 200
    third = following.json()
    assert third["buffer_revision"] == 3
    added = [item["ref"] for item in third["tracks"]]
    assert len(added) == 5 and set(queued).isdisjoint(added)
    async with session_scope() as session:
        items = select(WaveItem.ref, WaveItem.position).where(WaveItem.session_id == sid).order_by(WaveItem.position)
        assert list(await session.execute(items)) == [(ref, i) for i, ref in enumerate(initial + added)]
    trace = dict(
        steps=steps, queue=queued, delivery=delivery, retry=retry.json(), following=third, items=initial + added
    )
    (tmp_path / f"{model}-items.json").write_text(json.dumps(trace, ensure_ascii=False, indent=2), encoding="utf-8")


async def test_offer_write_failure_and_retry(env, monkeypatch, tmp_path):  # noqa: F811
    """An offer snapshot can be recovered by retrying an already delivered batch."""
    from sqlalchemy import event

    from app.api import wave as wave_api
    from app.db import engine

    # Keep enough tracks for both deliveries without starting a background refill.
    fixed_inputs(monkeypatch, "v2", pool_size=40)
    await prime_history(env["admin"])
    client = env["client"]
    start = await client.post("/api/wave/start", json={})
    assert start.status_code == 200
    first = WaveOut.model_validate(start.json())
    sid = first.session_id
    await wave.settle(sid)
    endpoint = f"/api/wave/{sid}/next"
    body = dict(request_id="recover-offer", buffer_revision=first.buffer_revision, append=True)
    snapshots = offer_store._snapshots
    trace = []

    async def deliver():
        response = await client.post(endpoint, json=body)
        assert response.status_code == 200
        answer = response.json()
        assert answer["buffer_revision"] == 2 and len(answer["tracks"]) == 5
        async with session_scope() as session:
            row = await session.get(WaveSession, sid)
            assert row.next_calls == 1 and row.state_json["buffer_revision"] == 2
            query = select(snapshots).where(snapshots.c.session_id == sid).order_by(snapshots.c.offer_id)
            offers = [dict(r, offered_at=r.offered_at.isoformat()) for r in (await session.execute(query)).mappings()]
        trace.append(dict(status=response.status_code, response=answer, offers=offers))
        return answer, offers

    # Fail after SQLite has inserted the row, so swallowing the error without a rollback would be visible.
    steps = []
    annotate = wave_api.annotate_tracks

    async def catalog(session, *args):
        tracks = await annotate(session, *args)
        steps.append(("catalog", (await session.connection()).sync_connection))
        return tracks

    def interrupt(conn, cursor, statement, parameters, context, executemany):
        if statement == "BEGIN IMMEDIATE":
            steps.append(("begin", conn))
        if context.isinsert and context.compiled.statement.table.name == snapshots.name:
            steps.append(("insert", conn))
            raise RuntimeError("fixture: offer write failed")

    db = engine().sync_engine
    with monkeypatch.context() as patch:
        patch.setattr(wave_api, "annotate_tracks", catalog)
        event.listen(db, "after_cursor_execute", interrupt)
        try:
            delivered, before = await deliver()
        finally:
            event.remove(db, "after_cursor_execute", interrupt)
    assert [step for step, _ in steps] == ["catalog", "begin", "insert"]
    reader, writer, inserted = (conn for _, conn in steps)
    assert reader is not writer and writer is inserted
    assert [row["offer_id"] for row in before] == [f"{sid}:1"]

    await wave.reset()
    retry, saved = await deliver()
    assert retry == delivered
    assert len(saved) == 2 and saved[:1] == before
    offer = saved[1]
    assert offer["offer_id"] == f"{sid}:2" and offer["request_id"] == body["request_id"]
    assert [item["features"]["item_id"] for item in offer["candidates"]] == [
        track["offer"]["item_id"] for track in delivered["tracks"]
    ]
    monkeypatch.setattr(offer_store, "utcnow", lambda: NOW + timedelta(minutes=1))
    assert await deliver() == (delivered, saved)
    (tmp_path / "wave-offers.json").write_text(json.dumps(trace, ensure_ascii=False, indent=2), encoding="utf-8")


async def test_wave_input_contract(env, monkeypatch, tmp_path):  # noqa: F811
    from app.api import wave as wave_api

    fixed_inputs(monkeypatch, "v2")
    monkeypatch.setattr(wave_api, "uuid4", lambda: UUID(int=12345))
    await prime_history(env["admin"])
    trace = []

    async def call(method, path, status, body=None):
        response = await env["client"].request(method, f"/api/wave{path}", json=body)
        assert response.status_code == status, response.text[:240]
        result = response.json() if response.content else None
        trace.append(dict(method=method, path=path, body=body, status=status, response=result))
        return result

    for invalid in (
        {"seed": {}},
        {"seed_as_anchor": True},
        {"preset_revision": 1},
        {"preset_id": "for_me", "preset_revision": "2"},
        {"preset_id": "for_me", "mode": None},
        {"tuning": {"strict_genre": True}},
        {"language_policy": {"mode": "strict"}},
        {"origin": "home card"},
    ):
        await call("POST", "/start", 422, invalid)

    preset = {"name": "  Example  ", "options": {"mode": "normal"}}
    created = await call("POST", "/presets", 201, preset)
    assert created["name"] == "Example"
    pid = created["id"]
    await call("POST", "/start", 404, {"preset_id": "missing"})
    await call("POST", "/start", 409, {"preset_id": pid, "preset_revision": 2})

    for body in (None, {"seed_as_anchor": False, "client": "native"}, {"preset_id": pid, "preset_revision": 1}):
        batch = await call("POST", "/start", 200, body)
        sid = batch["session_id"]
        await wave.settle(sid)
        async with session_scope() as session:
            row = await session.get(WaveSession, sid)
            assert row.request_json == (body or {})
            trace[-1]["stored"] = row.request_json

    await call("POST", f"/{sid}/next", 422, {"request_id": "invalid token"})
    await call("POST", f"/{sid}/next", 200, {"append": True})
    await wave.settle(sid)

    policy = {"mode": "strict", "languages": ["ENG", "en-US"]}
    preset = {**preset, "options": {"language_policy": policy}}
    updated = await call("PUT", f"/presets/{pid}?revision=1", 200, preset)
    assert updated["options"]["language_policy"]["languages"] == ["en"]
    await call("DELETE", "/presets/for_me?revision=1", 403)
    await call("DELETE", f"/presets/{pid}?revision=1", 409)
    await call("DELETE", f"/presets/{pid}?revision=2", 204)
    await call("DELETE", f"/presets/{pid}?revision=2", 404)
    (tmp_path / "wave-inputs.json").write_text(json.dumps(trace, ensure_ascii=False, indent=2), encoding="utf-8")


async def test_wave_preset_contract(env, monkeypatch, tmp_path):  # noqa: F811
    from app.api import wave as wave_api
    from app.models import WavePreset
    from tests.support import app_client
    from tests.test_mixes import add_user

    path = "/api/wave/presets"
    owner = env["client"]
    other_id = await add_user("separate")
    # Reverse the insertion order of equal names, then reuse an ID under a different owner.
    ids = iter([3, 2, 1, 3])
    monkeypatch.setattr(wave_api, "uuid4", lambda: UUID(int=next(ids)))
    trace = []

    async def call(client, method, status, target="", body=None, detail=None):
        response = await client.request(method, path + target, json=body)
        assert response.status_code == status, response.text[:240]
        value = response.json() if response.content else None
        if detail:
            assert value == {"detail": detail}
        trace.append(dict(owner=client is owner, method=method, target=target, status=status, response=value))
        return value

    async def stored():
        async with session_scope() as session:
            rows = await session.scalars(select(WavePreset).order_by(WavePreset.user_id, WavePreset.id))
            snapshot = [
                dict(
                    owner=row.user_id == env["admin"],
                    id=row.id,
                    revision=row.revision,
                    name=row.name,
                    options=row.options,
                )
                for row in rows
                if row.user_id in (env["admin"], other_id)
            ]
        trace.append(dict(stored=snapshot))
        return snapshot

    builtins = await call(owner, "GET", 200)
    assert builtins and all(p["builtin"] for p in builtins)
    policy = {"mode": "auto", "languages": ["ENG"], "allow_unknown": True}
    body = {"name": "  B  ", "options": {"mood": "calm_sad", "language_policy": policy}}
    first = await call(owner, "POST", 201, body=body)
    assert first["name"] == "B" and first["options"]["mood"] == "sad"
    assert first["options"]["language_policy"]["mode"] == "strict"
    assert not first["options"]["language_policy"]["allow_unknown"]
    second = await call(owner, "POST", 201, body={"name": "B", "options": {}})
    third = await call(owner, "POST", 201, body={"name": "C", "options": {}})
    assert await call(owner, "GET", 200) == [*builtins, second, first, third]
    original = await stored()
    assert original[-1]["options"]["mood"] == "calm_sad"
    assert original[-1]["options"]["language_policy"]["mode"] == "auto"

    target = f"/{first['id']}?revision=1"
    change = {"name": "A", "options": {"mode": "discover"}}
    async with app_client(env["app"], ("separate", "pw")) as other:
        assert await call(other, "GET", 200) == builtins
        for method, payload in (("PUT", change), ("DELETE", None)):
            await call(owner, method, 403, "/for_me?revision=2", payload, "builtin_wave_preset")
            await call(other, method, 404, target, payload, "wave_preset_not_found")
        assert await stored() == original
        shared = await call(other, "POST", 201, body={"name": "Other", "options": {}})
        assert shared["id"] == first["id"]
        edited = await call(owner, "PUT", 200, target, change)
        assert edited["revision"] == 2
        await call(owner, "PUT", 409, target, body, "wave_preset_changed")
        await call(owner, "DELETE", 409, target, detail="wave_preset_changed")
        assert await call(other, "GET", 200) == [*builtins, shared]
        assert await call(owner, "GET", 200) == [*builtins, edited, second, third]
        await stored()
        await call(other, "DELETE", 204, target)
        assert await call(owner, "GET", 200) == [*builtins, edited, second, third]
        assert await call(other, "GET", 200) == builtins
    await call(owner, "DELETE", 204, f"/{first['id']}?revision=2")
    assert await call(owner, "GET", 200) == [*builtins, second, third]
    await stored()
    (tmp_path / "wave-presets.json").write_text(json.dumps(trace, ensure_ascii=False, indent=2), encoding="utf-8")


async def test_wave_vocal_contract(env, monkeypatch, tmp_path):  # noqa: F811
    from app.api import wave as wave_api
    from app.mixes import vocal
    from app.models import Track, VocalLanguageOverride
    from tests.support import app_client
    from tests.test_mixes import add_user

    # Pin the clock on both sides of the move from the HTTP handler to the store.
    now = NOW
    monkeypatch.setattr(wave_api, "utcnow", lambda: now, raising=False)
    monkeypatch.setattr(vocal, "utcnow", lambda: now)
    owner = env["client"]
    other_id = await add_user("separate")
    track_id = await add_track(710, deezer=False)
    async with session_scope() as session:
        track = await session.get(Track, track_id)
        track.vocal_language_tags = ["fra"]

    ref = "nd:nd710"
    second = "file:fixture:second"
    trace = []

    async def call(client, method, status, target=ref, body=None):
        response = await client.request(method, "/api/wave/vocal-language", params={"ref": target}, json=body)
        assert response.status_code == status, response.text[:240]
        if status == 204:
            assert not response.content
        value = response.json() if response.content else None
        trace.append(dict(owner=client is owner, method=method, ref=target, body=body, status=status, response=value))
        return value

    async def stored():
        table = VocalLanguageOverride
        async with session_scope() as session:
            rows = await session.scalars(select(table).where(table.user_id.in_([env["admin"], other_id])))
            snapshot = sorted(
                (row.user_id == env["admin"], row.ref, row.status, row.languages, row.updated_at.isoformat())
                for row in rows
            )
        trace.append(dict(stored=snapshot))
        return snapshot

    automatic = await call(owner, "GET", 200)
    assert automatic["language_source"] == "local_tag" and automatic["vocal_languages"] == ["fr"]
    label = {"status": "vocal", "vocal_languages": ["rus", "EN_us", "ru"]}
    saved = await call(owner, "PUT", 200, body=label)
    assert saved["language_source"] == "manual" and saved["vocal_languages"] == ["en", "ru"]
    assert await call(owner, "GET", 200) == saved
    assert await stored() == [(True, ref, "vocal", ["en", "ru"], NOW.isoformat())]

    now += timedelta(seconds=1)
    async with app_client(env["app"], ("separate", "pw")) as other:
        assert await call(other, "GET", 200) == automatic
        theirs = await call(other, "PUT", 200, body={"status": "unknown"})
        assert theirs["language_source"] == "manual"
        another = await call(owner, "PUT", 200, second, label)
        edited = await call(owner, "PUT", 200, body={"status": "instrumental"})
        assert edited["vocal_languages"] == []
        assert await call(owner, "GET", 200) == edited
        before = await stored()
        assert len(before) == 3 and (True, ref, "instrumental", [], now.isoformat()) in before

        for method in ("GET", "PUT", "DELETE"):
            await call(owner, method, 422, "nd:bad ref", label if method == "PUT" else None)
        for invalid in (
            {"status": "vocal"},
            {"status": "unknown", "vocal_languages": ["fr"]},
            {"status": "vocal", "vocal_languages": ["und"]},
        ):
            await call(owner, "PUT", 422, body=invalid)
        assert await stored() == before

        await call(owner, "DELETE", 204)
        await call(owner, "DELETE", 204)
        assert await call(owner, "GET", 200) == automatic
        assert await call(owner, "GET", 200, second) == another
        assert await call(other, "GET", 200) == theirs
        assert await stored() == [row for row in before if row[:2] != (True, ref)]
    (tmp_path / "wave-vocal.json").write_text(json.dumps(trace, ensure_ascii=False, indent=2), encoding="utf-8")
