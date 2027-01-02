"""Vocal observations, strict wave batches and the existing wave path."""

import pytest

from app.mixes import vocal, wave
from app.models import PlayEvent, utcnow
from tests.test_wave import cand, env, ev, fake_sources, history, tr  # noqa: F401 - shared isolated HTTP fixture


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
    if data["pending"]:
        await wave.settle(data["session_id"])
        data = (await c.post(f"/api/wave/{data['session_id']}/next", json={
            "append": True, "queued": list(tracks),
        })).json()
        assert data["tracks"] == []
    assert data["deficit"] == "language_candidates_exhausted"


@pytest.fixture
def sad_recordings(monkeypatch):
    async def evidence(refs):
        return {ref: {"melancholy"} for ref in refs}

    monkeypatch.setattr(wave.genres, "evidence", evidence)


@pytest.mark.usefixtures("sad_recordings")
@pytest.mark.parametrize("combined", [False, True])
async def test_strict_wave_verifies_new_radio_tracks_in_background(env, monkeypatch, combined):
    from app.catalog import lyrics_language
    from app.catalog.cache import cache_set
    from app.config import get_settings

    c = env["client"]
    await history(env["admin"])

    async def evidence(refs):
        tags = {"dz:5000": {"melancholy"}, "dz:5001": {"rock"}, "dz:5002": {"rock", "melancholy"}}
        return {ref: tags.get(ref, set()) for ref in refs}

    if combined:
        monkeypatch.setattr(wave.genres, "evidence", evidence)
    fake_sources(monkeypatch, [tr(5000), tr(5001), tr(5002)])
    target = "dz:5002" if combined else "dz:5000"
    monkeypatch.setattr(get_settings(), "disable_background", False)
    calls = []

    async def verify(tracks, user_id, *, local_refs):
        calls.extend(track.ref for track in tracks)
        label = vocal.manual_observation(vocal.VocalLabel(status="vocal", vocal_languages=["ru"]))
        await cache_set(vocal.lyrics_key(tracks[0].ref), label.model_dump(), 3600)
        return 1

    monkeypatch.setattr(lyrics_language, "verify_candidates", verify)
    result = await c.post("/api/wave/start", json={
        "language_policy": {"mode": "strict", "languages": ["ru"]},
        "mood": "sad",
        "tuning": {"genres": ["rock"], "strict_genre": True} if combined else None,
    })
    assert result.status_code == 200, result.text
    data = result.json()
    assert data["tracks"] == [] and data["pending"]
    sid = data["session_id"]
    await wave.settle(sid)
    next_ = (await c.post(f"/api/wave/{sid}/next", json={"append": True})).json()
    if combined:
        assert calls == ["dz:5002"]
    else:
        assert calls[:3] == ["dz:5000", "dz:5001", "dz:5002"]
    assert [track["vocal_language_ref"] for track in next_["tracks"]] == [target]


@pytest.mark.parametrize("append", [False, True])
@pytest.mark.usefixtures("sad_recordings")
async def test_strict_wave_exhaustion_preserves_uniqueness_and_recent_history(env, monkeypatch, append):
    c = env["client"]
    await history(env["admin"])
    pool = [tr(i) for i in range(5000, 5005)]
    pool[3] = pool[3].model_copy(update={"title": pool[0].title + " (Remastered 2020)",
                                         "artist": pool[0].artist})
    fake_sources(monkeypatch, pool)
    from app.services import svc

    original = svc.deezer.get_track
    by_id = {track.id: track for track in pool}

    async def get_track(track_id):
        return by_id[str(track_id)] if str(track_id) in by_id else await original(track_id)

    monkeypatch.setattr(svc.deezer, "get_track", get_track)
    for i in range(5000, 5005):
        await label(c, f"dz:{i}", "vocal", "en" if i == 5004 else "ru")
    options = {"mood": "sad", "language_policy": {"mode": "strict", "languages": ["ru"]},
               "tuning": {"repeat_days": 3}}
    initial = (await c.post("/api/wave/start", json=options)).json()
    refs = {track["ref"] for track in initial["tracks"]}
    assert {"dz:5001", "dz:5002"} <= refs and len(refs) == 3
    assert len(refs & {"dz:5000", "dz:5003"}) == 1
    sid = initial["session_id"]
    body = {"append": append, "buffer_revision": initial["buffer_revision"], "request_id": "strict-exhausted",
            "played": [event for ref in refs for event in (ev("start", ref), ev("finish", ref, 200))]}
    follow = (await c.post(f"/api/wave/{sid}/next", json=body)).json()
    assert follow["tracks"] == []
    await wave.settle(sid)
    settled = (await c.post(f"/api/wave/{sid}/next", json=body)).json()
    assert settled["deficit"] == "language_candidates_exhausted"
    await wave.reset()
    retry = (await c.post(f"/api/wave/{sid}/next", json=body)).json()
    assert retry["tracks"] == []
    fresh = (await c.post("/api/wave/start", json=options)).json()
    assert fresh["tracks"] == []


@pytest.mark.usefixtures("sad_recordings")
async def test_related_artist_refill_continues_strict_wave_after_three_tracks(env, monkeypatch):
    from app.catalog import lyrics_language
    from app.catalog.cache import cache_set
    from app.catalog.models import CatalogArtist
    from app.config import get_settings
    from app.services import svc

    c = env["client"]
    await history(env["admin"])
    start = [tr(i).model_copy(update={"artist_ref": "dz:50"}) for i in range(5000, 5003)]
    distant = tr(6000).model_copy(update={"artist": "Смежный", "artist_ref": "dz:60"})
    fake_sources(monkeypatch, start)
    for t in start:
        await label(c, t.ref, "vocal", "ru")
    monkeypatch.setattr(get_settings(), "disable_background", False)
    roots = []

    async def related(id_):
        roots.append(id_)
        return [CatalogArtist(ref="dz:60", source="dz", id="60", name="Смежный")] if id_ == "50" else []

    async def tops(id_, limit):
        return [distant] if id_ == "60" else start

    async def verify(tracks, user_id, *, local_refs):
        if distant.ref not in {track.ref for track in tracks}:
            return 0
        observation = vocal.manual_observation(vocal.VocalLabel(status="vocal", vocal_languages=["ru"]))
        await cache_set(vocal.lyrics_key(distant.ref), observation.model_dump(), 3600)
        return 1

    monkeypatch.setattr(svc.deezer, "get_artist_related", related, raising=False)
    monkeypatch.setattr(svc.deezer, "get_artist_top", tops)
    monkeypatch.setattr(lyrics_language, "verify_candidates", verify)
    initial = (await c.post("/api/wave/start", json={
        "mood": "sad", "language_policy": {"mode": "strict", "languages": ["ru"]},
    })).json()
    assert len(initial["tracks"]) == 3
    sid = initial["session_id"]
    path = f"/api/wave/{sid}/next"
    await wave.settle(sid)
    pending = (await c.post(path, json={"append": True})).json()
    assert pending["pending"]
    await wave.settle(sid)
    received = set()
    for _ in range(3):
        part = (await c.post(path, json={"append": True})).json()
        received.update(track["ref"] for track in part["tracks"] if track["vocal_language"]["vocal_languages"] == ["ru"])
        if received:
            break
        await wave.settle(sid)
    assert received == {distant.ref}
    assert roots == ["50", "60"]


async def test_search_continuation_ignores_old_personal_wave_options(env, monkeypatch):
    c = env["client"]
    sources = fake_sources(monkeypatch, [tr(100), tr(5000), tr(5001)])
    await label(c, "dz:5000", "vocal", "en")
    response = await c.post("/api/wave/start", json={
        "origin": "search", "seed": {"ref": "dz:100"}, "seed_as_anchor": True,
        "mode": "favorites", "mood": "sad", "language_policy": {"mode": "strict", "languages": ["ru"]},
        "tuning": {"genres": ["metal"], "strict_genre": True},
    })
    assert response.status_code == 200, response.text
    data = response.json()
    assert sources["seed"] == ["dz:100"]
    assert data["mode"] == "normal" and data["language_policy"] is None and data["mood"] is None
    assert {track["ref"] for track in data["tracks"]} == {"dz:5000", "dz:5001"}
    state = wave._rt[data["session_id"]].state
    assert state.search_continuation and state.tuning is None and state.seeds_used == []


async def test_track_anchor_composes_with_strict_language_and_mood_across_refills(env, monkeypatch):
    from app.db import session_scope
    from app.models import Track

    c = env["client"]
    seen = fake_sources(monkeypatch, [tr(100), *(tr(i) for i in range(5000, 5008))])
    async with session_scope() as s:
        s.add_all([
            Track(uid=f"mood-{i}", path=f"{i}.flac", nd_song_id=f"mood-{i}", deezer_track_id=str(i),
                  artist=f"Артист {i}", title=f"Песня {i}", fingerprint=f"track-{i}", duration_s=200,
                  genre="Ambient" if i < 5003 else "Dance; Energetic", vocal_language_tags=["ru"] if i != 5007 else ["en"])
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
    assert {t["ref"] for t in data["tracks"] + follow.json()["tracks"]} == {f"dz:{i}" for i in range(5003, 5007)}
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
