"""Fixed recording-level acceptance set. Never fetch providers or use the listener's profile."""
# ruff: noqa: F811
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
    (5015, {"dance", "energetic", "happy"}, "energetic", "happy"),
    (5016, {"dance", "energetic", "sad"}, "energetic", "sad"),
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
    actual = [i for batch_ids in batches for i in batch_ids]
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
        items = (await s.scalars(select(MixItem).order_by(MixItem.position))).all()
    refs = [item.ref for item in items]
    print("mix", mood, refs)
    for item in items:
        evidence = item.features_json["mood_evidence"]
        assert evidence["affinity"] == "artist" and evidence["version"] == "mood-3"
        parts = item.features_json["score_parts"]
        assert parts["total"] == pytest.approx(item.score)
        assert sum(v for k, v in parts.items() if k not in ("total", "maturity")) == pytest.approx(item.score)
    assert set(refs) == {f"dz:{i}" for i, _, energy, tone in CASES if mood in (energy, tone) and i != 5014}


def test_recording_axes_and_disputed_tags():
    from app.mixes.moods import assess

    # The reported Man of War case had only a broad genre. Recording
    # identity must never supply either axis or override the same evidence.
    for ref in ("dz:373746231", "nd:studio"):
        for code in ("GBBKS1700120", "USABC1234567", None):
            result = assess(ref, {"Vaihtoehtoinen"}, isrc=code)
            assert result.tone is None and result.energy is None
            assert not result.sources and not result.confidence
            assert not result.accepts("happy")
            assert assess(ref, {"calm", "happy"}, isrc=code).accepts("happy")
    assert assess("nd:different", {"happy"}, isrc="USABC1234567").accepts("happy")
    assert not assess("nd:different", {"happy"}, mismatch=True).accepts("happy")
    assert not assess("nd:quiet", {"rock", "sad"}).accepts("calm_sad")
    assert assess("nd:quiet", {"rock", "sad"}, energy="calm").accepts("calm_sad")
    assert not assess("nd:loud", {"ambient", "sad"}, energy="energetic").accepts("calm_sad")
    assert not assess("nd:unknown", {"funk", "pop"}).accepts("happy")


async def test_seed_and_retried_delivery_must_still_match_both_axes(env, monkeypatch):
    tracks = pool(monkeypatch)
    fake_sources(monkeypatch, tracks)
    monkeypatch.setattr(wave, "_refill", lambda *args: None)
    c = env["client"]
    result = await c.post("/api/wave/start", json={"seed": {"ref": "dz:100"}, "mood": "calm_sad"})
    batch = result.json()
    assert batch["tracks"][0]["ref"] == "dz:5003"
    path = f"/api/wave/{batch['session_id']}/next"
    payload = {"append": True, "request_id": "repeat", "buffer_revision": 1}
    following = (await c.post(path, json=payload)).json()
    assert following["tracks"]
    await wave.reset()

    async def corrected(refs):
        return {ref: {"melancholy", "hard rock"} for ref in refs}

    monkeypatch.setattr(genres, "evidence", corrected)
    retried = (await c.post(path, json=payload)).json()
    assert retried["tracks"] == [] and retried["deficit"] == "mood_candidates_exhausted"


async def test_mood_before_taste_and_quota(env, monkeypatch):
    from tests.test_wave import cand, profile, state

    good, unknown, loud = cand(5003, score=.01), cand(5002, score=30), cand(5000, score=50, familiar=True)
    pool(monkeypatch)
    st = state(loud, unknown, good)
    st.mood = "calm_sad"
    rt = wave.Runtime(env["admin"], "favorites", st, profile())
    assert await wave._hand_out("isolated", rt, set()) == [good]
    assert good.mood_evidence["energy"] == "calm"
    assert good.mood_evidence["tone"] == "sad"


async def test_audio_cache_is_local_versioned_and_bounded(env, monkeypatch):
    from app.mixes import mood_audio, moods
    from app.models import Track

    async with session_scope() as s:
        for i in range(6):
            s.add(Track(uid=str(i), nd_song_id=str(i), title=str(i), artist="Artist", path=f"{i}.wav",
                        duration_s=100, fingerprint=str(i), genre="Rock; Sad"))
    monkeypatch.setattr(mood_audio, "measure", lambda *_: {"energy": "calm"})
    assert not await moods.library_candidates("calm_sad")
    assert await mood_audio.enrich() == 4
    assert len(await moods.library_candidates("calm_sad")) == 4
    assert await mood_audio.enrich() == 2
    assert await mood_audio.enrich() == 0


async def test_mood_evidence_follows_the_playable_edition(env):
    from app.mixes import moods
    from app.models import Track
    from tests.test_wave import cand

    async with session_scope() as s:
        s.add(Track(uid="local", path="own.wav", nd_song_id="local", fingerprint="local",
                    artist="Band", title="Studio", genre="Rock; Calm", isrc="USABC1234567"))
    c = cand(5003)
    c.nd_song_id = "local"
    tags = {"nd:local": {"rock", "calm", "sad"}, c.track.ref: {"happy"}}
    ids = {"nd:local": "studio", c.track.ref: "studio"}
    result = (await moods.resolve([c], tags, ids))[c.track.ref]
    assert result.accepts("calm_sad") and not result.accepts("happy")
    assert result.recording == "mb:studio"
    assert set(result.sources) == {"file:nd:local:calm", "lastfm:studio:sad"}
    ids[c.track.ref] = "concert"
    assert not (await moods.resolve([c], tags, ids))[c.track.ref].accepts("calm")
    c.track = c.track.model_copy(update={"isrc": "USABC1234568"})
    assert not (await moods.resolve([c], tags, {}))[c.track.ref].accepts("sad")


def test_audio_requires_three_non_silent_consistent_windows(tmp_path, monkeypatch):
    import math
    import struct
    from types import SimpleNamespace

    from app.mixes import mood_audio

    path = tmp_path / "fixture.wav"
    path.touch()
    def pcm(hz, amplitude):
        return struct.pack("<8000h", *(int(amplitude * math.sin(i * math.tau * hz / 8000)) for i in range(8000)))

    quiet, loud = pcm(110, 1300), pcm(1500, 24000)
    for windows, expected in [([quiet]*3, "calm"), ([loud]*3, "energetic"),
                              ([quiet, loud, loud], None), ([quiet, quiet, bytes(16000)], None)]:
        stream = iter(windows)
        monkeypatch.setattr(mood_audio.subprocess, "run", lambda *a, stream=stream, **kw: SimpleNamespace(stdout=next(stream)))
        assert mood_audio.measure(tmp_path, path.name, 180).get("energy") == expected
