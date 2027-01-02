"""Daily selection with a synthetic history, private DB and stubbed retrieval."""
from sqlalchemy import select

from app.config import get_settings
from app.db import session_scope
from app.mixes import build, personal, personal_select, personal_store
from app.mixes.taste import TasteTrack, artist_key
from app.mixes.taste_math import V2Profile
from app.models import Mix, User
from tests.test_wave import NOW, cand, env, tr  # noqa: F401


def test_missing_lead_prefers_another_anchor_without_relaxing_refresh():
    first = cand(1, "First")
    second = cand(2, "Second")
    stranger = cand(3, "Visitor", score=2)
    preferred = [first.artist, second.artist, stranger.artist]
    for required in (True, False):
        draft = personal_select.Draft("Daily", {}, [stranger, first, second], 2, "normal", preferred, required)
        personal_select.allocate([draft], [first], {}, 2, {})
        assert draft.songs == ([] if required else [second, stranger])


def test_daily_artist_bonus_uses_ratings_and_repeated_listens_only():
    p = V2Profile(user_id=1, now=NOW)
    p.tracks = {str(i): TasteTrack(key=str(i), artist=name, liked=i == 0, downloaded=i == 1)
                for i, name in enumerate(["Liked", "Saved"])}
    p.artist_listens = {"repeat": 2, "once": 1, "negative": 10}
    p.artists = {"negative": -1}
    assert personal.daily_artists(p) == {artist_key("Liked"), "repeat"}


async def test_daily_keeps_low_scoring_anchors_without_expanding_supermix(env, monkeypatch):  # noqa: F811
    p = V2Profile(user_id=env["admin"], now=NOW)
    for n in (1, 2):
        track = tr(n, "Anchor")
        p.tracks[track.ref] = TasteTrack(key=track.ref, ref=track.ref, artist=track.artist, title=track.title,
                                        score=1, liked=True, track=track)
        p.by_id[track.ref] = track.ref
    # Another liked recording by a radio artist. The radio song itself is new.
    p.tracks["dz:3"] = TasteTrack(key="dz:3", ref="dz:3", artist="Visitor", liked=True)
    radio = [tr(99, "Visitor"), *(tr(n) for n in range(100, 710))]

    async def results(_):
        return [build.GenResult("direction_0", radio)]

    async def empty():
        return []

    monkeypatch.setattr(build, "run_generators", results)
    monkeypatch.setattr(build, "score", lambda c, *_: 0 if c.artist == "anchor" else 1)
    monkeypatch.setattr(personal.moods, "library_candidates", empty)
    async with session_scope() as s:
        user = await s.get(User, p.user_id)
    _, groups = await personal.directions(p, user, "normal", NOW.date(), get_settings().cfg.mixes)
    daily, = [g for g in groups if personal.kind(g.anchors) == "daily"]
    assert daily.songs[0].artist == "anchor"
    assert daily.songs[0].familiar
    assert sum(c.artist == "anchor" for c in daily.songs) <= 2
    visitor, = [c for c in daily.songs if c.artist == "visitor"]
    assert not visitor.familiar
    assert visitor.score >= 1 + personal.DAILY_ARTIST_BONUS
    assert sum(not c.familiar for c in daily.songs) >= len(daily.songs) - 2
    assert all(c.artist != "anchor" for g in groups if personal.kind(g.anchors) == "supermix" for c in g.songs)
    assert daily.daily_stats == personal.daily_stats(daily.songs, p, {"anchor", "visitor"})
    assert all(g.daily_stats is None for g in groups if personal.kind(g.anchors) != "daily")

    async with session_scope() as s:
        snapshot = await personal_store.publish(s, user_id=p.user_id, period=NOW.date(), job_id=1,
                                                basis="artists", directions=[daily])
        stored = await s.scalar(select(Mix.stats_json).where(Mix.personal_snapshot_id == snapshot.id))
        stages = stored.pop("daily_stages")
        assert stored == {"personal_edition": personal_store.EDITION_VERSION, "daily": daily.daily_stats}
        assert stages["seeds"]["tracks"] == 2
        assert stages["retrieved"]["tracks"] == len(radio) + 2
        assert stages["ranked"]["known_artists"] == 2
        assert stages["unselected_familiar"] == {}


def test_daily_stats_distinguish_new_songs_from_frequent_artists():
    p = V2Profile(user_id=1, now=NOW)
    songs = [cand(1, "Repeat"), cand(2, "Repeat"), cand(3, "Fresh"), cand(4, "Saved")]
    for c in songs[:2]:
        c.familiar = True
    for c in (songs[0], songs[-1]):
        ref = c.track.ref
        p.by_id[ref] = ref
        p.tracks[ref] = TasteTrack(key=ref, ref=ref, artist=c.track.artist,
                                   heard30=c is songs[0], liked=c is songs[-1])
    p.artist_listens = {"repeat": 6}
    assert personal.daily_stats(songs, p, personal.daily_artists(p)) == {
        "tracks": 4, "artists": 3, "known_artists": 2, "known_artist_tracks": 3,
        "new_recordings": 2, "new_by_known_artists": 1,
    }


def test_daily_balances_unknown_songs_by_familiar_artists_without_relabeling():
    known = [cand(i, f"Known {i}", familiar=True) for i in range(10)]
    more = [cand(100+i, f"Known {i}", score=.05) for i in range(10)]
    strangers = [cand(200+i, f"Stranger {i}", score=10) for i in range(20)]
    artists = {c.artist for c in known}
    d = personal_select.Draft("Daily", {}, [*known, *more, *strangers], 20, "normal",
                              preferred_artists=[known[0].artist], known_artists=artists)
    personal_select.allocate([d], [], {}, 2, {})
    assert len(d.songs) == 20 and d.songs[0].familiar
    assert sum(c.familiar for c in d.songs) == 8
    assert all(sum(c.familiar for c in d.songs[i:i+5]) == 2 for i in range(0, 20, 5))
    assert sum(c.artist in artists for c in d.songs) == 13
    assert not any(c.familiar for c in more)


def test_daily_final_constraints_do_not_change_picks():
    shared = cand(1, "Shared", familiar=True)
    lead = cand(2, "Lead", familiar=True)
    extra = cand(3, "Lead", familiar=True)
    drafts = [
        personal_select.Draft("A", {}, [shared], 1, "normal", [shared.artist]),
        personal_select.Draft("B", {}, [lead, extra, shared], 3, "normal", [lead.artist], daily_stages={}),
    ]
    personal_select.allocate(drafts, [], {}, 1, {})
    assert [d.songs for d in drafts] == [[shared], [lead]]
    assert drafts[1].daily_stages == {"unselected_familiar": {"other_mix": 1, "artist_cap": 1}}
