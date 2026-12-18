"""Vocal observations, strict wave batches and the existing wave path."""

import pytest

from app.mixes import vocal, wave
from app.models import PlayEvent, utcnow
from tests.test_wave import cand, env, fake_sources, tr  # noqa: F401 - shared isolated HTTP fixture


@pytest.mark.parametrize(
    ("status", "languages", "confidence", "accepted"),
    [
        ("vocal", ["rus"], 1.0, True),
        ("vocal", ["ru"], 0.79, False),
        ("vocal", ["en"], 1.0, False),
        ("vocal", ["ru", "en"], 1.0, False),
        ("unknown", [], 0.0, False),
        ("instrumental", [], 1.0, False),
    ],
)
def test_strict_language(status, languages, confidence, accepted):
    policy = vocal.LanguagePolicy(mode="strict", languages=["ru-RU"])
    label = vocal.VocalObservation(status=status, vocal_languages=languages, language_source="fixture",
                                   language_confidence=confidence)
    assert policy.accepts(label) is accepted


async def test_auto_language_changes_after_two_distinct_explicit_choices(monkeypatch):
    russian = vocal.manual_observation(vocal.VocalLabel(status="vocal", vocal_languages=["ru"]))

    async def observations(user_id, refs):
        assert user_id == 7
        return {ref: russian for ref in refs}

    monkeypatch.setattr(vocal, "observations", observations)
    state = wave.State(language_policy=vocal.LanguagePolicy(mode="auto"), language_anchor="en")
    state.out = {c.track.ref: c for c in (cand(1), cand(2))}
    rt = wave.Runtime(7, "normal", state)

    def event(event_id, kind, ref, session_id="session"):
        return PlayEvent(user_id=7, event_id=event_id, kind=kind, ref=ref, session_id=session_id, ts=utcnow())

    await wave._learn_language("session", rt, [
        event("automatic", "finish", "dz:2"),
        event("another-wave", "select", "dz:2", "another-session"),
        event("first-choice", "select", "dz:1"),
        event("repeat-choice", "replay", "dz:1"),
    ])
    assert state.language_choices == [("dz:1", "ru")]
    assert state.language_anchor == "en"

    rt.state = wave.State.load(state.dump())
    await wave._learn_language("session", rt, [
        event("first-choice", "select", "dz:1"), event("second-choice", "select", "dz:2"),
    ])
    assert rt.state.language_anchor == "ru"


async def label(c, ref, status, *languages):
    response = await c.put("/api/wave/vocal-language", params={"ref": ref},
                           json={"status": status, "vocal_languages": languages})
    assert response.status_code == 200, response.text
    return response.json()


async def test_strict_seed_and_append_survive_reload_with_a_reported_deficit(env, monkeypatch):
    c = env["client"]
    fake_sources(monkeypatch, [tr(i) for i in range(5000, 5014)])
    monkeypatch.setattr(wave, "_refill", lambda *args: None)
    strict = {"mode": "strict", "languages": ["rus"]}
    payload = {"seed": {"ref": "dz:100"}, "language_policy": strict}
    rejected = await c.post("/api/wave/start", json=payload)
    assert rejected.status_code == 409 and rejected.json()["detail"] == "language_seed_mismatch"

    await label(c, "dz:100", "vocal", "rus")
    russian = {f"dz:{i}" for i in range(5000, 5012, 2)}
    for ref in russian:
        assert (await label(c, ref, "vocal", "ru"))["language_source"] == "manual"
    await label(c, "dz:5001", "vocal", "en")
    await label(c, "dz:5003", "vocal", "en", "ru")
    await label(c, "dz:5005", "instrumental")

    started = await c.post("/api/wave/start", json=payload)
    assert started.status_code == 200, started.text
    start = started.json()
    assert start["language_policy"]["languages"] == ["ru"]
    first = start["tracks"]
    assert len(first) == 5 and first[0]["ref"] == "dz:100"
    assert all(t["vocal_language"]["vocal_languages"] == ["ru"] for t in first)
    assert start["deficit"] is None

    sid = start["session_id"]
    await wave.reset()
    appended = await c.post(f"/api/wave/{sid}/next", json={"append": True})
    assert appended.status_code == 200, appended.text
    tail = appended.json()
    assert tail["deficit"] == "language_candidates_exhausted" and not tail["pending"]
    seen = {t["ref"] for t in first}
    assert {t["ref"] for t in tail["tracks"]} == russian - seen
    assert all(t["vocal_language"]["vocal_languages"] == ["ru"] for t in tail["tracks"])

    legacy = (await c.post("/api/wave/start", json={"seed": {"ref": "dz:100"}})).json()
    assert legacy["language_policy"] is None
    assert any(t["ref"] not in russian | {"dz:100"} for t in legacy["tracks"])


async def test_manual_observations_can_be_reset_and_are_account_scoped(env):
    from tests.test_mixes import add_user

    c = env["client"]
    ref = "nd:particular-recording"
    params = {"ref": ref}
    assert (await c.get("/api/wave/vocal-language", params=params)).json()["status"] == "unknown"
    await label(c, ref, "instrumental")
    other_id = await add_user("separate")
    assert await vocal.observations(other_id, {ref}) == {}
    assert (await c.get("/api/wave/vocal-language", params=params)).json()["status"] == "instrumental"
    assert (await c.delete("/api/wave/vocal-language", params=params)).status_code == 204
    assert (await c.get("/api/wave/vocal-language", params=params)).json()["language_source"] == "none"


async def test_local_playback_uses_its_own_vocal_metadata(env, monkeypatch):
    from app.db import session_scope
    from app.models import Track

    c = env["client"]
    async with session_scope() as s:
        s.add(Track(uid="wave-test", path="test.flac", nd_song_id="wave-song", deezer_track_id="5000",
                    artist="Артист 5000", title="Песня 5000", fingerprint="unused", duration_s=200,
                    vocal_language_tags=["eng"]))
    fake_sources(monkeypatch, [tr(5000), tr(5001)])
    monkeypatch.setattr(wave, "_refill", lambda *args: None)
    await label(c, "dz:100", "vocal", "ru")
    await label(c, "dz:5000", "vocal", "ru")
    await label(c, "dz:5001", "vocal", "ru")
    body = {"seed": {"ref": "dz:100"}, "language_policy": {"mode": "strict", "languages": ["ru"]}}
    first = (await c.post("/api/wave/start", json=body)).json()
    assert [t["ref"] for t in first["tracks"]] == ["dz:100", "dz:5001"]

    await label(c, "nd:wave-song", "vocal", "ru")
    second = (await c.post("/api/wave/start", json=body)).json()
    selected = next(t for t in second["tracks"] if t["ref"] == "dz:5000")
    assert selected["vocal_language_ref"] == "nd:wave-song"
    assert selected["vocal_language"]["language_source"] == "manual"


async def test_strict_wave_keeps_studio_candidate_after_rejecting_live_version(env, monkeypatch):
    c = env["client"]
    studio = tr(5000, "One Artist").model_copy(update={"title": "The Song"})
    live = tr(5001, "One Artist").model_copy(update={"title": "The Song (Live)"})
    fake_sources(monkeypatch, [live, studio])
    monkeypatch.setattr(wave, "_refill", lambda *args: None)
    await label(c, "dz:100", "vocal", "ru")
    await label(c, studio.ref, "vocal", "ru")
    await label(c, live.ref, "vocal", "en")
    response = await c.post("/api/wave/start", json={
        "seed": {"ref": "dz:100"}, "language_policy": {"mode": "strict", "languages": ["ru"]},
    })
    assert response.status_code == 200
    assert [t["ref"] for t in response.json()["tracks"]] == ["dz:100", studio.ref]


async def test_strict_wave_finds_matching_local_tracks_outside_the_radios(env, monkeypatch):
    from app.db import session_scope
    from app.models import Track

    c = env["client"]
    fake_sources(monkeypatch, [])
    async with session_scope() as s:
        s.add_all([
            Track(uid=f"tag-{i}", path=f"{i}.flac", nd_song_id=f"tag-{i}", deezer_track_id=str(6000 + i),
                  artist=f"Artist {i}", title=f"Track {i}", fingerprint=f"artist-{i}|track-{i}",
                  duration_s=210, vocal_language_tags=["rus"] if i < 3 else ["eng"])
            for i in range(4)
        ])
    await label(c, "nd:tag-1", "vocal", "en")
    await label(c, "nd:tag-3", "vocal", "ru")
    response = await c.post("/api/wave/start", json={"language_policy": {"mode": "strict", "languages": ["ru"]}})
    assert response.status_code == 200, response.text
    data = response.json()
    tracks = {t["ref"]: t for t in data["tracks"]}
    assert tracks.keys() == {"nd:tag-0", "nd:tag-2", "nd:tag-3"}
    assert all(t["vocal_language_ref"] == ref and t["nd_song_id"] == ref[3:] for ref, t in tracks.items())
    assert tracks["nd:tag-3"]["vocal_language"]["language_source"] == "manual"
    assert data["deficit"] == "language_candidates_exhausted"


async def test_strict_wave_without_matching_evidence_returns_before_profile_or_radios(env, monkeypatch):
    async def slow_unneeded_work(*args, **kwargs):
        pytest.fail("no provider or profile work can produce a verified language label")

    c = env["client"]
    await label(c, "dz:100", "vocal", "ru")
    monkeypatch.setattr(wave, "build_profile", slow_unneeded_work)
    monkeypatch.setattr(wave, "_gather", slow_unneeded_work)
    result = await c.post("/api/wave/start", json={
        "language_policy": {"mode": "strict", "languages": ["en"]}, "mood": "calm",
    })
    assert result.status_code == 200, result.text
    data = result.json()
    assert data["tracks"] == [] and not data["pending"]
    assert data["deficit"] == "language_candidates_exhausted" and data["mood"] == "calm"


async def test_track_anchor_composes_with_strict_language_and_mood_across_refills(env, monkeypatch):
    from app.db import session_scope
    from app.models import Track

    c = env["client"]
    seen = fake_sources(monkeypatch, [tr(100), *(tr(i) for i in range(5000, 5008))])
    async with session_scope() as s:
        s.add_all([
            Track(uid=f"mood-{i}", path=f"{i}.flac", nd_song_id=f"mood-{i}", deezer_track_id=str(i),
                  artist=f"Артист {i}", title=f"Песня {i}", fingerprint=f"track-{i}", duration_s=200,
                  genre="Ambient" if i < 5003 else "Dance", vocal_language_tags=["ru"] if i != 5007 else ["en"])
            for i in range(5000, 5008)
        ])
    await label(c, "dz:100", "vocal", "en")
    response = await c.post("/api/wave/start", json={
        "seed": {"ref": "dz:100"}, "seed_as_anchor": True, "mood": "energetic",
        "language_policy": {"mode": "strict", "languages": ["ru"]},
    })
    assert response.status_code == 200, response.text
    data = response.json()
    assert seen["seed"] == ["dz:100"]
    assert data["seed"]["ref"] == "dz:100"
    assert data["mood"] == "energetic"
    assert {t["ref"] for t in data["tracks"][:4]} == {f"dz:{i}" for i in range(5003, 5007)}
    assert all(t["vocal_language"]["vocal_languages"] == ["ru"] for t in data["tracks"])
    sid = data["session_id"]
    await wave.reset()
    follow = await c.post(f"/api/wave/{sid}/next", json={"append": True})
    assert follow.status_code == 200, follow.text
    assert follow.json()["mood"] == "energetic"
    assert all(t["vocal_language"]["vocal_languages"] == ["ru"] for t in follow.json()["tracks"])
    assert {t["ref"] for t in data["tracks"] + follow.json()["tracks"]} == {f"dz:{i}" for i in range(5000, 5007)}
    assert wave._rt[sid].state.anchor_key == "dz:100"


async def test_explicit_soft_language_keeps_tracks_with_unknown_or_different_language(env, monkeypatch):
    c = env["client"]
    fake_sources(monkeypatch, [tr(100), tr(5000), tr(5001), tr(5002)])
    await label(c, "dz:100", "vocal", "en")
    await label(c, "dz:5000", "vocal", "en")
    await label(c, "dz:5001", "vocal", "ru")
    response = await c.post("/api/wave/start", json={
        "seed": {"ref": "dz:100"}, "seed_as_anchor": True,
        "language_policy": {"mode": "auto", "languages": ["rus"]},
    })
    assert response.status_code == 200, response.text
    data = response.json()
    assert data["language_policy"]["languages"] == ["ru"]
    assert [t["ref"] for t in data["tracks"]] == ["dz:5001", "dz:5000", "dz:5002"]
    assert all(t["vocal_language_ref"] is None for t in data["tracks"])
    assert data["deficit"] is None
