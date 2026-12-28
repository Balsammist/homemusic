"""Fixed recording-level acceptance set. Never fetch providers or use the listener's profile."""
import time

import pytest
from sqlalchemy import select

from app.config import get_settings
from app.db import session_scope
from app.mixes import build, genres, personal, personal_store, wave
from app.mixes.taste_math import V2Profile
from app.models import MixItem, User
from tests.test_wave import NOW, env, fake_sources, tr  # noqa: F401

# In generator order: opposite, ambiguous, unknown, quiet rock, then other positives.
# Energy and tone are independent. Artist 5014 has no link with the profile.
CASES = [
    (5000, {"hard rock", "happy"}, "energetic", "happy"),
    (5001, {"chill", "metal", "sad", "happy"}, None, None),
    (5002, {"rock"}, None, None),
    (5003, {"rock", "calm", "melancholic"}, "calm", "sad"),
    *[(i, {"ambient", "sad"}, "calm", "sad") for i in range(5004, 5015)],
    (5015, {"dance", "happy"}, "energetic", "happy"),
    (5016, {"dance", "sad"}, "energetic", "sad"),
    (5017, {"ambient", "happy"}, "calm", "happy"),
]


def pool(monkeypatch):
    tracks = [tr(i) for i, *_ in CASES]

    async def evidence(refs):
        return {f"dz:{i}": tags for i, tags, *_ in CASES if f"dz:{i}" in refs}

    monkeypatch.setattr(genres, "evidence", evidence)
    return tracks


@pytest.mark.parametrize("mood", ["calm", "happy", "sad", "energetic"])
async def test_fixed_wave(env, monkeypatch, mood):
    fake_sources(monkeypatch, pool(monkeypatch))
    monkeypatch.setattr(wave, "_refill", lambda *args: None)
    client = env["client"]
    start = time.perf_counter()
    response = await client.post("/api/wave/start", json={
        "seed": {"ref": "dz:100"}, "seed_as_anchor": True, "mood": mood,
    })
    elapsed = round((time.perf_counter() - start) * 1000, 2)
    assert response.status_code == 200, response.text
    batch = response.json()
    sid = batch["session_id"]
    batches = []
    for _ in range(4):
        batches.append([int(t["ref"][3:]) for t in batch["tracks"]])
        if not batch["tracks"]:
            break
        await wave.reset()
        batch = (await client.post(f"/api/wave/{sid}/next", json={"append": True})).json()
    print("wave", mood, elapsed, batches)
    expected = {i for i, _, energy, tone in CASES if mood in (energy, tone)}
    actual = sum(batches, [])
    assert len(actual) == len(set(actual)) and set(actual) == expected
    assert batch["deficit"] == "mood_candidates_exhausted"


@pytest.mark.parametrize("mood", ["calm", "happy", "sad", "energetic"])
async def test_published_mood(env, monkeypatch, mood):
    tracks = pool(monkeypatch)
    p = V2Profile(user_id=env["admin"], now=NOW)
    p.artists = {build.artist_key(t.artist): 1 for t in tracks if t.id != "5014"}

    async def results(_):
        return [build.GenResult(f"mood_{mood}", tracks)]

    monkeypatch.setattr(build, "run_generators", results)
    refresh = personal.Refresh("Test", {"mood": mood}, [], [], 1)
    async with session_scope() as s:
        user = await s.get(User, p.user_id)
    basis, groups = await personal.directions(p, user, "normal", NOW.date(), get_settings().cfg.mixes,
                                               refresh=refresh)
    async with session_scope() as s:
        await personal_store.publish(s, user_id=p.user_id, period=NOW.date(), job_id=1, basis=basis, directions=groups)
    async with session_scope() as s:
        refs = (await s.scalars(select(MixItem.ref).order_by(MixItem.position))).all()
    print("mix", mood, refs)
    assert set(refs) == {f"dz:{i}" for i, _, energy, tone in CASES if mood in (energy, tone) and i != 5014}
