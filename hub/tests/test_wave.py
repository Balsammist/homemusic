"""«Моя волна» (app/mixes/wave.py, api/wave.py): picking (an artist once in 8 tracks, the mode's share, the session's
skips and likes, by sound), learning from the session's events, the session over the API — the first 5, the seed
first, events into the history, «Не нравится», the quiet download, the radio of a liked track, a restart.

The generators are fakes (`fake_sources`; the real ones and the filters are the mix's: test_mix_build.py,
test_mix_sources.py); Navidrome is the mock of test_mixes.py.
"""

from __future__ import annotations

import uuid
from datetime import UTC, datetime, timedelta
from pathlib import Path
from typing import Any

import pytest
import respx
from sqlalchemy import select

from app.catalog.models import CatalogTrack
from app.mixes import build, wave
from app.mixes.taste import Profile, artist_key
from tests.support import FakeDeezer, app_client
from tests.test_mixes import ND, add_user, history, user_id

NOW = datetime(2026, 10, 23, 12, 0)


def tr(n: int, artist: str | None = None) -> CatalogTrack:
    a = artist or f"Артист {n}"
    return CatalogTrack(ref=f"dz:{n}", source="dz", id=str(n), title=f"Песня {n}", artist=a, artists=[a],
                        artist_ref=f"dz:a-{a}", duration_s=200)


def cand(n: int, artist: str | None = None, *, score: float = 1.0, familiar: bool = False) -> build.Cand:
    return build.Cand(track=tr(n, artist), gens={"ytm_radio": 0}, familiar=familiar, score=score)


def state(*cands: build.Cand, played: list[str] = ()) -> wave.State:
    st = wave.State()
    st.pool = {c.track.ref: c for c in cands}
    for i, a in enumerate(played):
        c = cand(90_000 + i, a)
        st.played.append(wave._as_played(c))
    return st


def profile() -> Profile:
    return Profile(user_id=1, now=NOW)


# --- picking --------------------------------------------------------------------------------------------------------


def test_an_artist_plays_at_most_once_in_eight_tracks() -> None:
    # 3 songs of each of 8 artists; «A» and «B» played just now
    cands = [cand(i * 10 + k, f"Арт {chr(65 + i)}", score=10 - k - i / 10) for i in range(8) for k in range(3)]
    st = state(*cands, played=["Арт A", "Арт B"])

    got = wave.pick(st, profile(), "discover", {}, n=5)

    seq = ["Арт A", "Арт B", *(c.track.artist for c in got)]
    assert len(got) == 5
    assert all(len(set(seq[i:i + 8])) == len(seq[i:i + 8]) for i in range(len(seq)))  # no artist twice in 8


def test_the_gap_gives_way_when_nothing_else_is_left() -> None:
    st = state(*(cand(i, "Арт A", score=5 - i / 10) for i in range(3)), *(cand(10 + i, "Арт B") for i in range(3)),
               played=["Арт A"])

    got = [c.track.artist for c in wave.pick(st, profile(), "discover", {}, n=5)]

    assert got == ["Арт B", "Арт A", "Арт B", "Арт A", "Арт B"]  # never the same artist twice in a row


@pytest.mark.parametrize(("mode", "familiar"), [("normal", 2), ("favorites", 4), ("discover", 1)])
def test_the_mode_keeps_the_familiar_share(mode: str, familiar: int) -> None:
    st = state(*(cand(i, score=5, familiar=True) for i in range(10)), *(cand(100 + i, score=5) for i in range(10)))

    got = wave.pick(st, profile(), mode, {}, n=5)

    assert sum(c.familiar for c in got) == familiar


def test_the_artist_of_a_wave_by_an_artist_plays_once_in_three() -> None:
    cands = [cand(i, "Кино", score=10 - i / 10) for i in range(6)] + [cand(100 + i, score=5) for i in range(10)]
    st = state(*cands)
    st.seed_artist = artist_key("Кино")

    got = [c.track.artist for c in wave.pick(st, profile(), "discover", {}, n=9)]

    assert [i for i, a in enumerate(got) if a == "Кино"] == [0, 3, 6]


def test_early_skips_lower_the_artist() -> None:
    st = state(cand(1, "Скучный", score=2.0), cand(2, "Другой", score=1.6))
    st.skips[artist_key("Скучный")] = 1

    assert [c.track.ref for c in wave.pick(st, profile(), "discover", {}, n=2)] == ["dz:2", "dz:1"]


def test_sound_like_the_skipped_goes_down_like_the_liked_goes_up() -> None:
    st = state(cand(1, score=1.0), cand(2, score=1.0), cand(3, score=1.2))
    st.neg, st.pos = ["dz:skipped"], ["dz:liked"]
    vectors = {"dz:skipped": [1.0, 0.0], "dz:liked": [0.0, 1.0], "dz:1": [1.0, 0.0], "dz:2": [0.0, 1.0]}

    got = [c.track.ref for c in wave.pick(st, profile(), "discover", vectors, n=3)]

    assert got == ["dz:2", "dz:3", "dz:1"]  # dz:3 has no vector: its score only


def test_disliked_since_it_came_in_is_not_picked() -> None:
    p = profile()
    p.disliked_ids.add("dz:1")
    p.disliked_artists.add(artist_key("Нелюбимый"))
    st = state(cand(1, score=9), cand(2, "Нелюбимый", score=8), cand(3, score=1))

    assert [c.track.ref for c in wave.pick(st, p, "discover", {}, n=3)] == ["dz:3"]


def test_a_queued_track_is_not_swapped_for_a_hair_better_one() -> None:
    st = state(cand(1, score=1.0), cand(2, score=1.1))

    assert [c.track.ref for c in wave.pick(st, profile(), "discover", {}, n=1, queued={"dz:1"})] == ["dz:1"]


def test_ranking_is_stable_and_leaves_the_buffer_intact() -> None:
    from copy import deepcopy

    queued = cand(5, score=.8)
    st = state(cand(3), cand(2), cand(4, score=5))
    st.out[queued.track.ref] = queued
    before = deepcopy(st.dump())
    values = {}
    selected = wave.pick(st, profile(), "discover", {}, n=3, queued={"dz:5"}, excluded={"dz:4"}, values=values)
    assert [c.track.ref for c in selected] == ["dz:5", "dz:3", "dz:2"]
    assert values == pytest.approx({"dz:5": 1.1, "dz:3": 1., "dz:2": 1.})
    assert st.dump() == before


async def test_batch_only_reports_delivered_features_and_waits_for_sources() -> None:
    import asyncio

    from app.mixes import vocal

    first, other = cand(1), cand(2)
    st = wave.State(language_policy=vocal.LanguagePolicy(mode="strict", languages=["ru"]),
                    buffer_revision=4, last_request_id="batch-test")
    st.out = {c.track.ref: c for c in (first, other)}
    st.last_features = {"dz:1": {"v2_score": .7}, "dz:2": {"v2_score": .6}}
    st.offered_languages = dict.fromkeys(st.out, vocal.UNKNOWN)
    rt = wave.Runtime(1, "normal", st)
    task = asyncio.create_task(asyncio.sleep(0))
    rt.tasks.add(task)
    try:
        pending = wave._batch("sid", rt, None, [first])
        assert pending.pending and pending.deficit is None
    finally:
        await task
    ready = wave._batch("sid", rt, None, [first])
    assert not ready.pending and ready.deficit == "language_candidates_exhausted"
    assert ready.buffer_revision == 4 and ready.request_id == "batch-test"
    assert ready.features == {"dz:1": {"v2_score": .7}}
    assert ready.language_observations == {"dz:1": vocal.UNKNOWN}
    assert list(st.out) == ["dz:1", "dz:2"]


def test_state_survives_its_json() -> None:
    st = state(cand(1), played=["Арт A"])
    st.out["dz:2"] = cand(2)
    st.skips, st.pos, st.heard = {"x": 1}, ["dz:1"], {"fp"}

    back = wave.State.load(st.dump())

    assert back.dump() == st.dump() and back.pool["dz:1"].track == st.pool["dz:1"].track


def test_the_pool_comes_from_the_seed_or_the_mix_generators() -> None:
    p = profile()
    seed = tr(1)

    assert set(wave.generators(p, seed, None, [])) == {"ytm_radio", "lastfm_similar", "yandex_similar", "deezer_radio"}
    assert set(wave.generators(p, None, {"ref": "dz:1", "name": "Кино"}, [])) == {"deezer_radio", "favorites",
                                                                                   "ytm_radio"}
    songs = [tr(5, "Кино")]
    assert set(wave.generators(p, None, {"ref": "dz:1", "name": "Кино", "songs": songs}, [])) == {
        "deezer_radio", "favorites", "artist_songs", "ytm_radio"}
    assert set(wave.generators(p, None, {"ref": None, "name": "Кино", "songs": songs}, [])) == {
        "artist_songs", "ytm_radio"}  # no Deezer artist: the library songs and their radios
    own = wave.generators(p, None, None, [])
    assert own.keys() == build.generators(p, []).keys() and "yandex_wave" in own  # the user's own: as a mix


def test_a_refill_takes_the_next_seeds_round_and_round() -> None:
    from app.mixes.taste import TasteTrack

    p = profile()
    for i in range(5):
        t = TasteTrack(key=f"dz:{i}", ref=f"dz:{i}", artist=f"Арт {i}", title=f"Песня {i}", score=5 - i,
                       last_event=NOW)
        p.tracks[t.key] = t
    st = wave.State(seeds_used=["dz:0"])

    rounds = [(wave.refill_generators(p, st), list(st.seeds_used)) for _ in range(3)]

    assert set(rounds[0][0]) == {"ytm_radio", "lastfm_similar"}
    assert [r[1] for r in rounds] == [["dz:0", "dz:1", "dz:2", "dz:3"], ["dz:0", "dz:1", "dz:2", "dz:3", "dz:4"],
                                      ["dz:0", "dz:1", "dz:2"]]  # three new seeds a time, then all anew


# --- learning from the events ----------------------------------------------------------------------------------------


def event(kind: str, ref: str, position: float | None = None):
    from app.models import PlayEvent

    return PlayEvent(kind=kind, ref=ref, position_s=position)


async def test_typed_subject_and_compensation_do_not_alias_a_track_in_v1_session():
    rt = wave.Runtime(user_id=1, mode="normal", state=state(), profile=profile())
    rt.state.out["dz:1"] = cand(1)
    album = event("like", "dz:1")
    album.target_type = "album"
    rollback = event("like", "dz:1")
    rollback.reverts_event_id = "failed-unlike"
    await wave.learn("s", rt, [album, rollback])
    assert not rt.state.pos and not rt.state.radios and not rt.state.played


@pytest.mark.parametrize("model", ["v1", "v2"])
async def test_observation_events_do_not_enter_legacy_wave_learning(model):
    from app.mixes.taste_math import V2Profile
    from app.models import utcnow

    p = V2Profile(user_id=1, now=NOW) if model == "v2" else profile()
    rt = wave.Runtime(user_id=1, mode="normal", state=wave.State(taste_model=model), profile=p)
    rt.state.out["dz:1"] = cand(1)
    reports = [event(kind, "dz:1") for kind in ("exposure", "select", "replay", "save")]
    for report in reports:
        report.user_id, report.event_id = 1, report.kind
        report.ts = report.received_at = utcnow()

    await wave.learn("s", rt, reports)

    assert list(rt.state.out) == ["dz:1"]
    assert not rt.state.played and not rt.state.signals and not rt.state.seen
    assert not rt.state.pos and not rt.state.neg


async def test_events_start_tracks_and_early_skips_count(monkeypatch: pytest.MonkeyPatch) -> None:
    radios: list[str] = []

    async def radio_of(t):
        radios.append(t.ref)
        return []

    monkeypatch.setattr(wave, "radio_of", radio_of)
    rt = wave.Runtime(user_id=1, mode="normal", state=state(), profile=profile())
    st = rt.state
    for n, a in ((1, "Арт A"), (2, "Арт B"), (3, "Арт C")):
        st.out[f"dz:{n}"] = cand(n, a)

    await wave.learn("s", rt, [event("start", "dz:1"), event("skip", "dz:1", 12), event("start", "dz:2"),
                               event("skip", "dz:2", 95), event("like", "dz:3")])

    assert [x.ref for x in st.played] == ["dz:1", "dz:2"] and st.played[0].kind == "skip"
    assert st.skips == {artist_key("Арт A"): 1}  # left after 30 s: no penalty
    assert st.neg == ["dz:1"] and st.pos == ["dz:3"]
    assert "dz:3" in st.out  # a ♥ of a track ahead doesn't start it
    assert st.radios == radios == ["dz:3"]  # the radio of the liked one is asked


# --- the API --------------------------------------------------------------------------------------------------------


@pytest.fixture
async def env(hub_env, tmp_path: Path, monkeypatch: pytest.MonkeyPatch):
    from app import listen
    from app.main import create_app
    from app.services import svc

    prefetched: list[list[str]] = []
    warmed: list[list[str]] = []
    monkeypatch.setattr(listen, "prefetch", lambda uid, refs: prefetched.append(list(refs)) or len(refs))
    monkeypatch.setattr(listen, "warm_light", lambda refs: warmed.append(list(refs)))
    nd = ND()
    app = create_app()
    async with app.router.lifespan_context(app):
        svc.deezer = FakeDeezer()
        with respx.mock(assert_all_called=False) as mock:
            mock.route(host="navidrome.test").mock(side_effect=nd.handler)
            async with app_client(app) as client:
                yield {"app": app, "client": client, "nd": nd, "admin": await user_id("admin"),
                       "prefetched": prefetched, "warmed": warmed}


def fake_sources(monkeypatch: pytest.MonkeyPatch, tracks: list[CatalogTrack],
                 radio: list[CatalogTrack] = ()) -> dict[str, Any]:
    """The pool's generators give `tracks`; the radio of a liked track gives `radio`."""
    seen: dict[str, Any] = {"seed": [], "radio": []}

    def gens(p, seed, seed_artist, seeds):
        seen["seed"].append(seed.ref if seed else seed_artist["ref"] if seed_artist else None)

        async def g():
            return list(tracks)

        return {"ytm_radio": g}

    async def radio_of(t):
        seen["radio"].append(t.ref)
        return list(radio)

    monkeypatch.setattr(wave, "generators", gens)
    monkeypatch.setattr(wave, "radio_of", radio_of)
    monkeypatch.setattr(wave, "refill_generators", lambda p, st: {})
    return seen


def ev(kind: str, ref: str, position: float | None = None) -> dict[str, Any]:
    return {"event_id": uuid.uuid4().hex, "ts": datetime.now(UTC).isoformat(), "kind": kind, "ref": ref,
            "position_s": position, "duration_s": 200, "client": "pwa"}


async def test_nothing_to_start_from(env) -> None:
    r = await env["client"].post("/api/wave/start", json={})

    assert r.status_code == 409, r.text


async def test_empty_radios_fall_back_to_positive_library_recordings(env, monkeypatch):
    from app.db import session_scope
    from app.mixes.taste import TasteTrack
    from app.models import Track

    async with session_scope() as session:
        session.add(Track(uid="local", path="local.flac", nd_song_id="local", artist="Artist",
                          title="Title", fingerprint="local", duration_s=200))
    song = TasteTrack(key="nd:local", nd_song_id="local", artist="Artist", title="Title", score=1)

    async def local_profile(*args, **kwargs):
        return Profile(user_id=env["admin"], now=NOW, tracks={song.key: song}, by_id={song.key: song.key})

    monkeypatch.setattr(wave, "build_profile", local_profile)
    fake_sources(monkeypatch, [])
    response = await env["client"].post("/api/wave/start", json={})
    assert response.status_code == 200
    assert [t["nd_song_id"] for t in response.json()["tracks"]] == ["local"]


async def test_a_wave_hands_out_five_and_learns_from_what_was_played(env, monkeypatch) -> None:
    from app.db import session_scope
    from app.library.owned import quiet
    from app.models import DownloadItem, PlayEvent

    c, me = env["client"], env["admin"]
    await history(me)
    seen = fake_sources(monkeypatch, [tr(5000 + i) for i in range(30)], radio=[tr(7000, "Из радио")])

    r = await c.post("/api/wave/start", json={})
    assert r.status_code == 200, r.text
    w = r.json()
    sid, tracks = w["session_id"], w["tracks"]
    assert w["title"] == "Моя волна" and len(tracks) == 5 and seen["seed"] == [None]
    assert len({t["artist"] for t in tracks}) == 5
    assert env["prefetched"][-1] == [t["ref"] for t in tracks if not t["owned"]]  # files picked ahead
    # their light copies (app.light) are made ahead too: a library song by its id, the others by their refs
    assert len(env["warmed"][-1]) == 5 and set(env["prefetched"][-1]) <= set(env["warmed"][-1])

    first = tracks[0]
    r = await c.post(f"/api/wave/{sid}/next", json={
        "played": [ev("start", first["ref"]), ev("finish", first["ref"], 200)],
        "queued": [t["ref"] for t in tracks[1:]]})
    assert r.status_code == 200, r.text
    w2 = r.json()
    refs = [t["ref"] for t in w2["tracks"]]
    assert w2["recorded"]["accepted"] == 2 and len(refs) == 5
    assert first["ref"] not in refs  # played: never again
    assert seen["radio"] == [first["ref"]] and "dz:7000" in refs  # the radio of the finished track joined the pool
    assert next(t for t in w2["tracks"] if t["ref"] == "dz:7000")["generator"] == "session_radio"
    async with session_scope() as s:
        events = list((await s.execute(select(PlayEvent).where(PlayEvent.user_id == me))).scalars())
        dl = (await s.execute(select(DownloadItem).where(DownloadItem.status == "queued"))).scalar_one()
    assert {e.context for e in events if e.ref == first["ref"]} == {f"wave:{sid}"}
    # played to its end: downloaded quietly (not in «Загрузки»)
    assert dl.query_json["meta"]["track_ref"] == first["ref"] and dl.query_json["wave"] == {"session": sid}
    assert quiet(dl.query_json)


async def test_an_event_sent_through_plays_first_gets_the_wave_context(env, monkeypatch) -> None:
    from app.db import session_scope
    from app.models import PlayEvent

    c = env["client"]
    await history(env["admin"])
    fake_sources(monkeypatch, [tr(5000 + i) for i in range(10)])
    w = (await c.post("/api/wave/start", json={})).json()
    e = {**ev("start", w["tracks"][0]["ref"]), "context": "other"}
    assert (await c.post("/api/plays/events", json={"events": [e]})).status_code == 200

    r = await c.post(f"/api/wave/{w['session_id']}/next", json={"played": [e]})

    assert r.json()["recorded"]["duplicates"] == 1
    async with session_scope() as s:
        row = (await s.execute(select(PlayEvent).where(PlayEvent.event_id == e["event_id"]))).scalar_one()
    assert row.context == f"wave:{w['session_id']}"


async def test_the_answer_replaces_the_queue(env, monkeypatch) -> None:
    c = env["client"]
    await history(env["admin"])
    fake_sources(monkeypatch, [tr(5000 + i) for i in range(30)])
    w = (await c.post("/api/wave/start", json={})).json()
    sid, refs = w["session_id"], [t["ref"] for t in w["tracks"]]

    # the client dropped its queue (nothing ahead): the same best tracks come again
    again = [t["ref"] for t in (await c.post(f"/api/wave/{sid}/next", json={})).json()["tracks"]]
    # it plays the first; two of the rest still queued come back, first
    played = (await c.post(f"/api/wave/{sid}/next", json={"played": [ev("start", refs[0])],
                                                        "queued": refs[3:]})).json()["tracks"]

    assert again == refs
    assert [t["ref"] for t in played][:2] == refs[3:] and refs[0] not in [t["ref"] for t in played]


async def test_dislikes_during_the_wave_keep_tracks_and_artists_out(env, monkeypatch) -> None:
    c = env["client"]
    await history(env["admin"])
    pool = [tr(5000 + i, f"Арт {i % 10}") for i in range(30)]
    fake_sources(monkeypatch, pool)
    w = (await c.post("/api/wave/start", json={})).json()
    sid, tracks = w["session_id"], w["tracks"]
    bad = tracks[1]

    # «Не нравится» the artist from the track menu, the track ahead through an event of the session
    assert (await c.post("/api/dislikes", json={"artist_ref": bad["artist_ref"], "artist": bad["artist"]})
            ).status_code == 200
    r = await c.post(f"/api/wave/{sid}/next", json={"played": [ev("dislike", tracks[2]["ref"])],
                                                     "queued": [t["ref"] for t in tracks]})

    got = r.json()["tracks"]
    assert got and all(t["artist"] != bad["artist"] for t in got)
    assert tracks[2]["ref"] not in [t["ref"] for t in got]


async def test_a_wave_by_track_starts_with_it(env, monkeypatch) -> None:
    c = env["client"]
    seen = fake_sources(monkeypatch, [tr(5000 + i) for i in range(10)])

    r = await c.post("/api/wave/start", json={"seed": {"ref": "dz:100"}, "mode": "discover"})

    assert r.status_code == 200, r.text
    w = r.json()
    assert w["title"] == "Волна по треку «Группа крови»" and w["seed"]["ref"] == "dz:100"
    assert w["tracks"][0]["ref"] == "dz:100" and w["tracks"][0]["generator"] == "seed"
    assert seen["seed"] == ["dz:100"] and len(w["tracks"]) == 5  # no history needed


async def test_a_wave_by_search_file_keeps_the_file_and_continues_after_restart(env, monkeypatch) -> None:
    from app import listen
    from app.services import svc
    from tests.support import cand as file_candidate

    c = env["client"]
    file = file_candidate("serenade", "https://hitmoz.test/audio/serenade.mp3", title="Serenade").model_copy(
        update={"artist": "Travis Scott", "cover_url": "https://hitmoz.test/cover.jpg"})
    ref = "file:hitmoz:serenade"
    await listen.remember_files([file])
    # An unreleased song can have no catalog record. Its exact file still starts the wave.
    svc.deezer = None
    seen = fake_sources(monkeypatch, [tr(5000 + i) for i in range(10)])

    response = await c.post("/api/wave/start", json={"seed": {"ref": ref}})

    assert response.status_code == 200, response.text
    out = response.json()
    first = out["tracks"][0]
    assert out["seed"]["ref"] == ref and out["title"] == "Волна по треку «Serenade»"
    assert (first["ref"], first["source"], first["artist"], first["title"]) == (
        ref, "file", "Travis Scott", "Serenade")
    assert first["cover_url"] == file.cover_url and first["generator"] == "seed"
    assert seen["seed"] == [ref] and ref in env["prefetched"][-1]
    await wave.reset()
    response = await c.post(f"/api/wave/{out['session_id']}/next", json={
        "played": [ev("start", ref)], "queued": [t["ref"] for t in out["tracks"][1:]]})
    assert response.status_code == 200, response.text
    assert response.json()["recorded"]["accepted"] == 1
    assert response.json()["tracks"] and all(t["ref"] != ref for t in response.json()["tracks"])


async def test_a_wave_rejects_an_unknown_search_file(env) -> None:
    response = await env["client"].post("/api/wave/start", json={"seed": {"ref": "file:hitmoz:unknown"}})
    assert response.status_code == 404, response.text
    assert "повторите поиск" in response.json()["detail"]


async def test_a_wave_by_a_navidrome_artist_takes_its_songs_and_its_deezer_artist(env, monkeypatch) -> None:
    from tests.test_mixes import add_track

    c, nd = env["client"], env["nd"]
    await add_track(100)  # nd100 is Deezer's dz:100
    nd.artists["ar1"] = {"id": "ar1", "name": "Кино", "album": [{"id": "al1"}, {"id": "al2"}]}
    nd.albums["al1"] = {"id": "al1", "song": [
        {"id": "nd100", "title": "Песня 100", "artist": "Кино", "artistId": "ar1"},
        {"id": "s2", "title": "Кукушка", "artist": "Кино", "artistId": "ar1", "duration": 400},
        {"id": "s3", "title": "Чужая", "artist": "Другой", "artistId": "ar9"}]}  # a compilation's other artist
    nd.albums["al2"] = {"id": "al2", "song": [
        {"id": "s4", "title": "Вместе", "artist": "Кино feat. Гость", "artistId": "ar7",
         "artists": [{"id": "ar1"}, {"id": "ar8"}]}]}
    from app.services import svc

    async def search(q, kinds=("artist", "album", "track"), limit=10):
        from app.catalog.models import SearchResults

        return SearchResults(artists=[svc.deezer.artist("2", "Кино-2"), svc.deezer.artist("1", "КИНО")])

    monkeypatch.setattr(svc.deezer, "search", search)
    got: list[dict[str, Any]] = []
    fake_sources(monkeypatch, [tr(5000 + i) for i in range(10)])
    fake = wave.generators
    monkeypatch.setattr(wave, "generators", lambda p, seed, artist, seeds: got.append(artist) or fake(
        p, seed, artist, seeds))

    r = await c.post("/api/wave/start", json={"seed": {"nd_artist_id": "ar1"}, "mode": "discover"})

    assert r.status_code == 200, r.text
    w = r.json()
    assert w["title"] == "Волна: Кино" and w["seed"] == {"artist_ref": "dz:1", "artist": "Кино", "nd_artist_id": "ar1"}
    assert got[0]["ref"] == "dz:1"  # the exact name among Deezer's artists
    assert {t.ref for t in got[0]["songs"]} == {"dz:100", "nd:s2", "nd:s4"}  # not the compilation's other artist
    st = wave._rt[w["session_id"]].state
    assert st.seed_artist == artist_key("Кино")
    assert (await c.post("/api/wave/start", json={"seed": {"nd_artist_id": "nope"}})).status_code == 404


async def test_artist_from_library_track_resolves_and_survives_restart(env, monkeypatch) -> None:
    c, nd = env["client"], env["nd"]
    nd.songs["song"] = {"id": "song", "artistId": "ar1"}
    nd.songs["noartist"] = {"id": "noartist"}
    nd.artists["ar1"] = {"id": "ar1", "name": "Кино", "album": []}
    fake_sources(monkeypatch, [tr(5000 + i) for i in range(10)])
    response = await c.post("/api/wave/start", json={"seed": {"nd_song_id": "song", "by_artist": True}})
    assert response.status_code == 200, response.text
    out = response.json()
    assert out["seed"]["nd_artist_id"] == "ar1"
    await wave.reset()
    next_response = await c.post(f"/api/wave/{out['session_id']}/next", json={})
    assert next_response.status_code == 200 and next_response.json()["seed"]["nd_artist_id"] == "ar1"
    for song in ("missing", "noartist"):
        assert (await c.post("/api/wave/start", json={"seed": {"nd_song_id": song, "by_artist": True}})).status_code == 404


async def test_a_session_outlives_a_restart_but_not_another_user(env, monkeypatch) -> None:
    c = env["client"]
    await history(env["admin"])
    fake_sources(monkeypatch, [tr(5000 + i) for i in range(30)])
    w = (await c.post("/api/wave/start", json={})).json()
    sid, first = w["session_id"], w["tracks"][0]["ref"]
    await c.post(f"/api/wave/{sid}/next", json={"played": [ev("start", first)]})

    await wave.reset()  # the Hub restarted: the session loads from its row, the profile is made again
    r = await c.post(f"/api/wave/{sid}/next", json={})

    assert r.status_code == 200, r.text
    assert len(r.json()["tracks"]) == 5 and first not in [t["ref"] for t in r.json()["tracks"]]
    assert (await c.post("/api/wave/nope/next", json={})).status_code == 404
    from app.db import session_scope
    from app.models import User

    async with session_scope() as s:
        other = await s.get(User, await add_user("other"))
    for _ in range(2):  # from memory and from the row
        with pytest.raises(wave.WaveError):
            await wave.next_batch(other, sid, [], [])
        await wave.reset()


async def test_an_idle_session_is_over(env, monkeypatch) -> None:
    from app.db import session_scope
    from app.models import WaveSession

    c = env["client"]
    await history(env["admin"])
    fake_sources(monkeypatch, [tr(5000 + i) for i in range(10)])
    sid = (await c.post("/api/wave/start", json={})).json()["session_id"]
    await wave.reset()
    async with session_scope() as s:
        (await s.get(WaveSession, sid)).updated_at = datetime.now(UTC).replace(tzinfo=None) - timedelta(days=2)

    assert (await c.post(f"/api/wave/{sid}/next", json={})).status_code == 404


async def test_settle_clears_finished_tasks_before_their_callbacks_run(monkeypatch):
    """A completed gather may return without yielding to scheduled discard callbacks."""
    import asyncio
    from types import SimpleNamespace

    class GuardedTasks(set):
        # Bound the old synchronous busy loop so this regression fails without hanging pytest.
        checks = 0

        def __bool__(self):
            self.checks += 1
            assert self.checks <= 2, "settle keeps revisiting completed tasks without yielding"
            return len(self) > 0

    task = asyncio.get_running_loop().create_future()
    task.set_result(None)
    tasks = GuardedTasks([task])
    task.add_done_callback(tasks.discard)
    monkeypatch.setitem(wave._rt, "finished-task-test", SimpleNamespace(tasks=tasks))

    await wave.settle("finished-task-test")

    assert len(tasks) == 0


async def test_v2_wave_refreshes_profile_pins_model_and_does_not_relearn_after_restart(env, monkeypatch):
    from app.config import get_settings
    from app.db import session_scope
    from app.models import WaveSession

    cfg = get_settings().cfg.mixes
    monkeypatch.setattr(cfg, "taste_model", "v2")
    c, me = env["client"], env["admin"]
    await history(me)
    fake_sources(monkeypatch, [tr(5000 + i) for i in range(30)])
    result = await c.post("/api/wave/start", json={})
    assert result.status_code == 200, result.text
    initial = result.json()
    sid, first = initial["session_id"], initial["tracks"][0]["ref"]
    outcome = ev("finish", first, 200)
    result = await c.post(f"/api/wave/{sid}/next", json={"played": [outcome]})
    assert result.status_code == 200, result.text
    await wave.settle(sid)
    async with session_scope() as s:
        saved = (await s.get(WaveSession, sid)).state_json
    assert saved["taste_model"] == "v2" and saved["positive_weights"] == {first: 2}
    old_profile = wave._rt[sid].profile
    # A separate menu action, not submitted through wave.next, must affect its old queued pool.
    bad = result.json()["tracks"][0]["ref"]
    assert (await c.post("/api/dislikes", json={"ref": bad})).status_code == 200
    changed = await c.post(f"/api/wave/{sid}/next", json={})
    assert changed.status_code == 200, changed.text
    assert bad not in [t["ref"] for t in changed.json()["tracks"]]
    assert wave._rt[sid].profile is not old_profile
    monkeypatch.setattr(cfg, "taste_model", "v1")
    await wave.reset()
    replay = await c.post(f"/api/wave/{sid}/next", json={"played": [outcome]})
    assert replay.status_code == 200, replay.text
    assert replay.json()["recorded"]["duplicates"] == 1
    await wave.settle(sid)
    async with session_scope() as s:
        restored = (await s.get(WaveSession, sid)).state_json
    assert restored["taste_model"] == "v2" and restored["positive_weights"] == saved["positive_weights"]


async def test_event_id_cannot_be_moved_between_wave_sessions(env, monkeypatch):
    from app.db import session_scope
    from app.models import PlayEvent

    c = env["client"]
    await history(env["admin"])
    fake_sources(monkeypatch, [tr(5000 + i) for i in range(30)])
    first = (await c.post("/api/wave/start", json={})).json()
    second = (await c.post("/api/wave/start", json={})).json()
    e = ev("skip", first["tracks"][0]["ref"], 10)
    assert (await c.post(f"/api/wave/{first['session_id']}/next", json={"played": [e]})).status_code == 200
    assert (await c.post(f"/api/wave/{second['session_id']}/next", json={"played": [e]})).status_code == 200
    assert not wave._rt[second["session_id"]].state.skips
    async with session_scope() as s:
        row = (await s.execute(select(PlayEvent).where(PlayEvent.event_id == e["event_id"]))).scalar_one()
    assert row.context == f"wave:{first['session_id']}"


async def test_legacy_state_bootstraps_seen_journal_without_replaying_old_skip(env, monkeypatch):
    from app.db import session_scope
    from app.models import WaveSession

    c = env["client"]
    await history(env["admin"])
    fake_sources(monkeypatch, [tr(5000 + i) for i in range(30)])
    first = (await c.post("/api/wave/start", json={})).json()
    sid = first["session_id"]
    e = ev("skip", first["tracks"][0]["ref"], 10)
    assert (await c.post(f"/api/wave/{sid}/next", json={"played": [e]})).status_code == 200
    await wave.settle(sid)
    before = dict(wave._rt[sid].state.skips)
    async with session_scope() as s:
        row = await s.get(WaveSession, sid)
        row.state_json = {k: v for k, v in row.state_json.items() if k not in ("seen", "version", "taste_model")}
    await wave.reset()
    again = await c.post(f"/api/wave/{sid}/next", json={"played": [e]})
    assert again.status_code == 200, again.text
    assert wave._rt[sid].state.skips == before and wave._rt[sid].state.taste_model == "v1"


# --- analytics (INSIGHTS.md 6.2–6.5): what is kept of a session, never read by the wave --------------------------


async def wave_row(sid: str):
    from app.db import session_scope
    from app.models import WaveSession

    async with session_scope() as s:
        return await s.get(WaveSession, sid)


async def wave_items(sid: str) -> list:
    from app.db import session_scope
    from app.models import WaveItem

    async with session_scope() as s:
        return list((await s.execute(select(WaveItem).where(WaveItem.session_id == sid)
                                     .order_by(WaveItem.position))).scalars())


async def test_a_start_keeps_where_and_by_what_client_it_was_started(env, monkeypatch) -> None:
    c = env["client"]
    await history(env["admin"])
    fake_sources(monkeypatch, [tr(5000 + i) for i in range(10)])
    body = {"mode": "discover", "origin": "home_card", "client": "pwa-app", "restart_of": "0123456789abcdef"}

    r = await c.post("/api/wave/start", json=body)
    plain = await c.post("/api/wave/start", json={})

    assert r.status_code == 200 and plain.status_code == 200, r.text
    row = await wave_row(r.json()["session_id"])
    assert (row.origin, row.client, row.restart_of, row.taste_model) == ("home_card", "pwa-app",
                                                                         "0123456789abcdef", "v1")
    assert row.request_json == body and row.next_calls == 0 and row.cleared_at is None
    old = await wave_row(plain.json()["session_id"])
    assert (old.origin, old.client, old.restart_of, old.request_json) == (None, None, None, {})


@pytest.mark.parametrize("origin", ["home card", "Home_card", "1home", "a" * 33, ""],
                         ids=["space", "capitals", "digit_first", "too_long", "empty"])
async def test_a_bad_origin_is_refused(env, origin: str) -> None:
    r = await env["client"].post("/api/wave/start", json={"origin": origin})

    assert r.status_code == 422, r.text


async def test_an_old_session_is_cleared_to_a_summary_not_deleted(env, monkeypatch) -> None:
    from app.db import session_scope
    from app.models import WaveSession

    c = env["client"]
    await history(env["admin"])
    fake_sources(monkeypatch, [tr(5000 + i) for i in range(30)])
    old = (await c.post("/api/wave/start", json={})).json()["session_id"]
    fresh = (await c.post("/api/wave/start", json={})).json()["session_id"]
    async with session_scope() as s:
        row = await s.get(WaveSession, old)
        row.updated_at = datetime.now(UTC).replace(tzinfo=None) - timedelta(days=8)
        row.state_json = {**row.state_json, "started": 3, "skips": {"a": 1}}

    assert (await c.post("/api/wave/start", json={})).status_code == 200  # a start clears the old ones

    cleared = await wave_row(old)
    assert cleared is not None and cleared.cleared_at is not None
    assert cleared.state_json["cleared"] is True and cleared.state_json["started"] == 3
    assert not {"pool", "out", "played", "seen", "signals"} & set(cleared.state_json)
    assert len(await wave_items(old)) == 5  # what it handed out stays
    assert "pool" in (await wave_row(fresh)).state_json and (await wave_row(fresh)).cleared_at is None
    # over, from memory as from the row; its summary still loads
    assert (await c.post(f"/api/wave/{old}/next", json={})).status_code == 404
    await wave.reset()
    assert (await c.post(f"/api/wave/{old}/next", json={})).status_code == 404
    assert wave.State.load(cleared.state_json).started == 3


async def test_handed_out_tracks_are_recorded_once_and_counted_again(env, monkeypatch) -> None:
    c = env["client"]
    await history(env["admin"])
    fake_sources(monkeypatch, [tr(5000 + i) for i in range(30)])
    w = (await c.post("/api/wave/start", json={})).json()
    sid, first = w["session_id"], [t["ref"] for t in w["tracks"]]

    items = await wave_items(sid)
    assert [x.ref for x in items] == first and [x.position for x in items] == [0, 1, 2, 3, 4]
    assert all(x.handed_count == 1 and x.generator == "ytm_radio" and x.value is not None and x.user_id == env["admin"]
               for x in items)
    assert all(x.title == f"Песня {x.ref[3:]}" and x.key == x.ref and x.gens == {"ytm_radio": int(x.ref[3:]) - 5000}
               for x in items)

    r = await c.post(f"/api/wave/{sid}/next", json={"played": [ev("skip", first[0], 5)], "queued": first[1:]})
    assert r.status_code == 200, r.text
    second = [t["ref"] for t in r.json()["tracks"]]

    items = {x.ref: x for x in await wave_items(sid)}
    again = set(second) & set(first)
    assert again and all(items[ref].handed_count == 2 for ref in again)
    assert items[first[0]].handed_count == 1  # played: not handed out again
    assert sorted(items[ref].position for ref in set(second) - set(first)) == list(range(5, 5 + len(set(second) - set(first))))
    assert (await wave_row(sid)).next_calls == 1


async def test_a_failing_analytics_write_does_not_break_the_wave(env, monkeypatch) -> None:
    from app.mixes import wave_store

    c = env["client"]
    await history(env["admin"])
    fake_sources(monkeypatch, [tr(5000 + i) for i in range(30)])

    async def broken(*args, **kwargs):
        raise RuntimeError("disk full")

    monkeypatch.setattr(wave_store, "save_items", broken)
    r = await c.post("/api/wave/start", json={})

    assert r.status_code == 200, r.text
    sid = r.json()["session_id"]
    assert len(r.json()["tracks"]) == 5 and len((await wave_row(sid)).state_json["out"]) == 5
    assert await wave_items(sid) == []
    nxt = await c.post(f"/api/wave/{sid}/next", json={})
    assert nxt.status_code == 200 and len(nxt.json()["tracks"]) == 5, nxt.text


async def test_launch_fields_of_the_wave_events_are_stored(env, monkeypatch) -> None:
    from app.db import session_scope
    from app.models import PlayEvent

    c = env["client"]
    await history(env["admin"])
    fake_sources(monkeypatch, [tr(5000 + i) for i in range(10)])
    w = (await c.post("/api/wave/start", json={})).json()
    sid = w["session_id"]
    e = {**ev("start", w["tracks"][0]["ref"]), "launch_id": f"wave:{sid}", "launch_origin": "wave"}

    r = await c.post(f"/api/wave/{sid}/next", json={"played": [e, {**ev("start", w["tracks"][1]["ref"]),
                                                                    "launch_origin": "Bad origin"}]})

    assert r.status_code == 200 and r.json()["recorded"]["accepted"] == 1, r.text
    async with session_scope() as s:
        row = (await s.execute(select(PlayEvent).where(PlayEvent.event_id == e["event_id"]))).scalar_one()
    assert (row.context, row.launch_id, row.launch_origin) == (f"wave:{sid}", f"wave:{sid}", "wave")


async def test_append_batches_keep_all_buffered_refs_across_restart(env, monkeypatch):
    c = env["client"]
    await history(env["admin"])
    fake_sources(monkeypatch, [tr(5000 + i) for i in range(40)])
    response = await c.post("/api/wave/start", json={})
    assert response.status_code == 200
    w = response.json()
    sid = w["session_id"]
    buffered = [t["ref"] for t in w["tracks"]]
    for batch in range(4):
        if batch == 2:
            wave._rt.pop(sid)  # reload the persisted session, without played events
        # A bounded client report must not forget the earlier handed-out buffer.
        response = await c.post(f"/api/wave/{sid}/next", json={"append": True, "queued": buffered[-5:]})
        assert response.status_code == 200, response.text
        refs = [t["ref"] for t in response.json()["tracks"]]
        assert len(refs) == 5 and not set(refs).intersection(buffered)
        buffered.extend(refs)
    assert len(set(buffered)) == 25
    assert set(buffered) == set(wave._rt[sid].state.out)


def test_append_sequencing_respects_artists_already_buffered():
    st = state(cand(1, "Repeated", score=10), cand(2, "Fresh", score=1))
    tracks = wave.pick(st, profile(), "normal", {}, n=1,
                       preceding=(artist_key("Repeated"),))
    assert tracks[0].track.ref == "dz:2"


async def test_personal_worker_publishes_stable_snapshots_with_local_identity(env, monkeypatch):
    from datetime import date
    from types import SimpleNamespace

    from sqlalchemy import update

    from app.catalog.models import CatalogTrack
    from app.db import session_scope
    from app.mixes import genres, personal_store
    from app.mixes.taste import TasteTrack
    from app.mixes.taste_math import V2Profile
    from app.models import Job, Mix

    prepared = []
    tracks = {f"nd:{i}": TasteTrack(key=f"nd:{i}", nd_song_id=str(i), artist=f"Artist {i//2}",
                                  title=f"Track {i}", score=1, liked=True) for i in range(4)}
    p = V2Profile(user_id=env["admin"], now=NOW, tracks=tracks, by_id={key: key for key in tracks})

    async def build_profile(*args, **kwargs):
        return p

    async def prepare(profile):
        prepared.append(profile)
        profile.geometry = SimpleNamespace(facets=[
            SimpleNamespace(id=f"direction-{len(prepared)}-{n}", weight=1,
                            members=[f"nd:{n*2}", f"nd:{n*2+1}"], center=[])
            for n in range(2)])
        profile.artist_names = {}

    for i in range(4):
        env["nd"].songs[str(i)] = {"id": str(i), "title": f"Track {i}", "artist": f"Artist {i//2}",
                                  "duration": 180 + i, "albumId": f"local-album-{i // 2}", "coverArt": f"cover-{i}"}
    monkeypatch.setattr(personal_store, "build_profile", build_profile)
    monkeypatch.setattr(personal_store, "period_at", lambda hour, now=None: NOW.date())
    monkeypatch.setattr("app.mixes.taste_select.prepare", prepare)
    async def more():
        return [CatalogTrack(ref=f"hm:{index}", source="hm", id=str(index), title=f"Catalog song {index}",
                             artist=f"Catalog artist {index}", album_title=f"Catalog album {index}", duration_s=200)
                for index in range(130)]

    p.artists.update({artist_key(f"Catalog artist {i}"): 1. for i in range(80)})

    async def evidence(refs):
        return {ref: {"ambient"} for ref in refs & {f"hm:{i}" for i in range(80)}}

    monkeypatch.setattr(build, "generators", lambda p, seeds: {"stash": more})
    monkeypatch.setattr(genres, "evidence", evidence)
    client = env["client"]
    assert (await client.get("/api/mixes/personal")).json()["groups"] == []
    assert prepared == []
    assert (await client.post("/api/mixes/personal/refresh")).json() == {"queued": True}
    assert (await client.post("/api/mixes/personal/refresh")).json() == {"queued": False}
    async with session_scope() as s:
        job = await s.scalar(select(Job).where(Job.kind == personal_store.KIND))
    await personal_store.handle_build(job)
    response = await client.get("/api/mixes/personal")
    assert response.status_code == 200, response.text
    body = response.json()
    assert prepared == [p] and body["basis"] == "taste_facets"
    assert body["next_refresh_at"] > 0 and len(body["day"]) == 10
    assert [g["kind"] for g in body["groups"]] == ["supermix", "daily", "daily", "mood"]
    assert body["groups"][-1]["mood"] == "calm"
    taken = set()
    for group in body["groups"]:
        artists = {t["artist"] for t in group["tracks"]}
        assert not taken.intersection(artists)
        taken.update(artists)
        if group["kind"] != "daily":
            continue
        assert group["description"] == group["tracks"][0]["artist"]
        assert all(t["owned"] and t["nd_song_id"] == t["id"] for t in group["tracks"])
        assert all(t["duration_s"] >= 180 and t["cover_small_url"].startswith("/api/nd/cover/")
                   and t["album_ref"].startswith("nd:local-album-") for t in group["tracks"])
    assert (await client.get("/api/mixes/personal")).json() == body
    assert prepared == [p]
    assert (await client.get("/api/mixes/today")).json()["mix"] is None
    group_id = body["groups"][1]["id"]
    rename = await client.patch(f"/api/mixes/personal/{group_id}", json={"title": "Моя подборка"})
    assert rename.status_code == 200
    async with session_scope() as s:
        original = await s.get(Job, job.id)
        original.status = "done"
    assert (await client.post("/api/mixes/personal/not-a-mix/refresh")).status_code == 404
    assert (await client.post(f"/api/mixes/personal/{group_id}/refresh")).json() == {"queued": True}
    assert (await client.post(f"/api/mixes/personal/{group_id}/refresh")).json() == {"queued": False}
    before = (await client.get("/api/mixes/personal")).json()
    async with session_scope() as s:
        targeted = await s.scalar(select(Job).where(Job.kind == personal_store.KIND, Job.id > job.id))
    await personal_store.handle_build(targeted)
    refreshed = (await client.get("/api/mixes/personal")).json()
    assert refreshed["snapshot_id"] == body["snapshot_id"]
    assert refreshed["groups"][1]["mix_id"] != before["groups"][1]["mix_id"]
    assert refreshed["groups"][1]["title"] == "Моя подборка"
    assert {t["artist"] for t in refreshed["groups"][1]["tracks"]} == {"Artist 0"}
    assert [g for g in refreshed["groups"] if g["id"] != group_id] == [
        g for g in before["groups"] if g["id"] != group_id]
    await personal_store.handle_build(targeted)
    assert (await client.get("/api/mixes/personal")).json() == refreshed
    later = Job(id=targeted.id + 1, payload_json={**job.payload_json, "period": "2099-01-01"})
    await personal_store.handle_build(later)
    rebuilt = (await client.get("/api/mixes/personal")).json()
    assert rebuilt["snapshot_id"] > body["snapshot_id"]
    assert len(prepared) == 3
    assert {g["id"] for g in rebuilt["groups"]} == {g["id"] for g in body["groups"]}
    assert next(g["title"] for g in rebuilt["groups"] if g["id"] == group_id) == "Моя подборка"
    # The generators still return the same pool, but the daily edition should rotate it.
    assert {t["ref"] for t in rebuilt["groups"][0]["tracks"]} != {
        t["ref"] for t in body["groups"][0]["tracks"]
    }
    async with session_scope() as s:
        assert await personal_store.publish(s, user_id=env["admin"], period=NOW.date(), job_id=later.id + 1,
                                            basis="artists", directions=[]) is None
    assert (await client.get("/api/mixes/personal")).json() == rebuilt

    async def insufficient(refs):
        return {ref: {"ambient"} for ref in refs & {"hm:0"}}

    monkeypatch.setattr(genres, "evidence", insufficient)
    await personal_store.handle_build(Job(id=later.id + 1, payload_json=later.payload_json))
    assert (await client.get("/api/mixes/personal")).json() == rebuilt

    # Previously published rows cannot prove edition-wide disjointness.
    async with session_scope() as s:
        await s.execute(update(Mix).where(Mix.personal_snapshot_id == rebuilt["snapshot_id"]).values(stats_json={}))
        old_job = dict(later.payload_json)
        old_job.pop("edition")
        s.add(Job(id=later.id, kind=personal_store.KIND, status="done", payload_json=old_job))
    legacy = (await client.get("/api/mixes/personal")).json()
    assert legacy["groups"] == [] and legacy["snapshot_id"] is None and legacy["building"]
    assert (await client.post(f"/api/mixes/personal/{group_id}/refresh")).status_code == 404
    async with session_scope() as s:
        previous_refresh = await s.get(Job, targeted.id)
        previous_refresh.status = "done"
        assert await personal_store.request(s, env["admin"], date.fromisoformat(old_job["period"]))


def test_measured_continuity_prefers_nearby_sound_without_forcing_it():
    st = state(cand(1, "Near", score=1), cand(2, "Far", score=1.1))
    vectors = {"previous": [1., 0.], "dz:1": [1., 0.], "dz:2": [0., 1.]}
    got = wave.pick(st, profile(), "discover", vectors, n=1, previous_key="previous")
    assert got[0].track.ref == "dz:1"
    # No measured vectors: retain the existing score order.
    assert wave.pick(st, profile(), "discover", {}, n=1, previous_key="previous")[0].track.ref == "dz:2"
    # A small continuity bonus cannot defeat a substantially better candidate.
    st.pool["dz:2"].score = 2
    assert wave.pick(st, profile(), "discover", vectors, n=1, previous_key="previous")[0].track.ref == "dz:2"


def test_continuity_does_not_override_artist_spacing_or_familiar_mode():
    st = state(cand(1, "Same", score=1), cand(2, "Fresh", score=1))
    vectors = {"previous": [1., 0.], "dz:1": [1., 0.], "dz:2": [0., 1.]}
    got = wave.pick(st, profile(), "normal", vectors, n=1,
                    preceding=(artist_key("Same"),), previous_key="previous")
    assert got[0].track.ref == "dz:2"
    st.pool["dz:2"].familiar = True
    assert wave.pick(st, profile(), "favorites", vectors, n=1, previous_key="previous")[0].track.ref == "dz:2"


async def test_catalog_track_metadata_endpoint_preserves_identity_without_audio(env, monkeypatch):
    from app.services import svc
    calls = []

    async def get_track(id_):
        calls.append(id_)
        return CatalogTrack(ref=f"dz:{id_}", source="dz", id=id_, title="Known song", artist="Artist",
                            duration_s=201, album_ref="dz:album", cover_url="https://example.test/cover")

    monkeypatch.setattr(svc.deezer, "get_track", get_track)
    response = await env["client"].get("/api/catalog/track/dz:123456789")
    assert response.status_code == 200, response.text
    body = response.json()
    assert body["ref"] == "dz:123456789" and body["album_ref"] == "dz:album"
    assert body["duration_s"] == 201 and body["cover_url"] == "https://example.test/cover"
    assert calls == ["123456789"] and env["prefetched"] == []


async def test_start_returns_first_ready_batch_while_slow_source_continues(env, monkeypatch):
    import asyncio

    from app.config import get_settings

    await history(env["admin"])
    release = asyncio.Event()
    async def fast():
        return [tr(9100+i, f"Ready artist {i}") for i in range(5)]
    async def slow():
        await release.wait()
        return [tr(9200+i, f"Later artist {i}") for i in range(20)]
    monkeypatch.setattr(wave, "generators", lambda *args: {"ytm_radio": fast, "lastfm": slow})
    monkeypatch.setattr(get_settings(), "wave_wait_s", 30)
    try:
        response = await asyncio.wait_for(env["client"].post("/api/wave/start", json={}), timeout=5)
        assert response.status_code == 200
        body=response.json()
        assert len(body["tracks"]) == 5 and body["pending"]
    finally:
        release.set()
    await wave.settle(body["session_id"])
    assert len(wave._rt[body["session_id"]].state.pool) >= 20


async def test_file_metadata_uses_exact_remembered_artwork_without_audio(env, monkeypatch):
    from app import listen
    from app.providers.base import Candidate

    async def remembered(ref):
        return Candidate(provider="hitmoz", provider_id="exact", artist="Artist", title="File song",
                         page_url="https://example.test/song/exact", cover_url="https://example.test/exact-cover")

    monkeypatch.setattr(listen, "file_candidate", remembered)
    response = await env["client"].get("/api/catalog/track/file:hitmoz:exact")
    assert response.status_code == 200, response.text
    body = response.json()
    assert body["ref"] == "file:hitmoz:exact" and body["source"] == "file"
    assert body["cover_url"] == "https://example.test/exact-cover" and body["album_ref"] is None
    mismatch = await env["client"].get("/api/catalog/track/file:hitmoz:other")
    assert mismatch.status_code == 404
    assert env["prefetched"] == []


def test_search_anchor_spacing_and_related_tracks_across_three_batches():
    own = [cand(i, "Seed", score=.9) for i in range(1, 7)]
    related = [cand(i, score=.96) for i in range(10, 14)]
    for c in related:
        c.gens = {wave.RELATED_ARTISTS: 0}
    st = state(*own, *related, *(cand(i) for i in range(20, 40)))
    st.search_continuation = st.unique_recordings = True
    st.seed_artist = artist_key("Seed")
    st.anchor_key = "dz:0"
    selected = []
    for _ in range(3):
        selected.extend(wave.pick(st, profile(), "discover", {}, n=5,
                                  preceding=tuple(c.artist for c in selected),
                                  excluded={c.track.ref for c in selected}))
    assert len({c.track.ref for c in selected}) == 15
    assert [i for i, c in enumerate(selected, 1) if c.artist == st.seed_artist] == [3, 6, 9, 12, 15]
    assert selected[:2] == related[:2]
    assert not st.played


def test_search_context_respects_skips_and_does_not_leak_into_other_modes():
    seed = cand(1, "Seed", score=.9)
    st = state(seed, cand(2), played=["A", "B"])
    st.seed_artist = seed.artist
    st.anchor_key = "dz:0"

    def first():
        return wave.pick(st, profile(), "discover", {}, n=1)[0].track.ref

    assert first() == "dz:2"
    st.search_continuation = True
    assert first() == "dz:1"
    st.skips[seed.artist] = 1
    assert first() == "dz:2"
