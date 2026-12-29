"""Synthetic search fixtures. No real artist-name or recording overrides."""
import httpx
import pytest
from sqlalchemy import select

from app.api.search import search
from app.catalog.deezer import DeezerClient
from app.catalog.models import CatalogArtist, CatalogTrack, SearchResults
from app.catalog.search_rank import Intent, dots, profile
from app.config import CatalogCfg
from app.db import dispose, init_engine, session_scope
from app.mixes.taste_math import V2Profile
from app.models import PlayEvent, Track, User, utcnow
from app.services import svc


def song(i, artist, title, rank=0):
    return CatalogTrack(id=str(i), ref=f"dz:{i}", source="dz", artist=artist,
                        artist_ref=f"dz:{100 + i}", title=title, rank=rank)


@pytest.fixture
async def users(db_file):
    init_engine(db_file)
    try:
        async with session_scope() as s:
            first, second = [User(nd_username=n, nd_password_enc="unused") for n in ("first", "second")]
            s.add_all([first, second])
        yield first, second
    finally:
        await dispose()


def test_typography_and_partial_words_preserve_artist_and_version():
    p = V2Profile(1, utcnow())
    for query in ("nbt snow", "Snow N.B.T.", "north bridge trio snow"):
        intent = Intent(query, p)
        intent.resolve(["North Bridge Trio"])
        assert intent.artist == "North Bridge Trio" and intent.title == "snow"
        assert intent.score(song(1, intent.artist, "Snow")) > intent.score(song(2, intent.artist, "Snow (Live)"))
    assert dots("･－ －･") == dots(".- -.") == dots("•— —•")
    assert not dots("A.B-C")
    assert Intent("микс 6", p).relevance("", "Микс №6") == 100
    assert Intent("веслo", p).relevance("Группа", "Весло") > 0
    assert Intent("veslo", p).relevance("Группа", "Весло") > 0


async def test_local_suggestions_do_not_contact_catalog(users, monkeypatch):
    class NoNetwork:
        def __getattr__(self, name):
            pytest.fail(f"network call {name}")

    monkeypatch.setattr(svc, "deezer", NoNetwork())
    async with session_scope() as s:
        s.add(Track(uid="fixture", path="track.mp3", artist="Blue Little Tree",
                    title="White Clouds", nd_song_id="local", fingerprint="test"))
    async with session_scope() as s:
        out = await search("blt white", users[0], s, local_only=True)
        assert [t.nd_song_id for t in out.library] == ["local"]
        assert out.suggestions == ["Blue Little Tree white"]
        assert not (await search("   ", users[0], s)).library


async def test_personalization_is_bounded_user_specific_and_updates_after_a_rating(users):
    first, second = users
    less_popular = song(1, "Glow", "Blue", 400000)
    popular = song(2, "Rain", "Blue", 810000)
    async with session_scope() as s:
        cold = Intent("blue", await profile(s, first.id))
        assert cold.score(popular) > cold.score(less_popular)
        s.add(PlayEvent(user_id=first.id, event_id="a", ts=utcnow(), kind="like", client="pwa",
                        ref=less_popular.ref, target_data={"artist": "Glow"}))
        s.add(PlayEvent(user_id=second.id, event_id="b", ts=utcnow(), kind="finish", client="qa",
                        ref=less_popular.ref, track_metadata={"artist_credit": "Glow"}))
    async with session_scope() as s:
        warm = Intent("blue", await profile(s, first.id))
        assert warm.score(less_popular) > warm.score(popular)
        assert warm.score(popular) > warm.score(song(3, "Glow", "Blue Remix", 999999))
        other = Intent("blue", await profile(s, second.id))
        assert other.score(popular) > other.score(less_popular)
        s.add(PlayEvent(user_id=first.id, event_id="c", ts=utcnow(), kind="unlike", client="pwa",
                        ref=less_popular.ref))
    async with session_scope() as s:
        reset = Intent("blue", await profile(s, first.id))
        assert reset.score(popular) > reset.score(less_popular)
        assert len((await s.scalars(select(PlayEvent))).all()) == 3


async def test_cold_initials_recover_missing_track_and_keep_page_cursor(users, monkeypatch):
    class Catalog:
        async def search(self, q, **kwargs):
            return SearchResults(artists=[
                CatalogArtist(id="101", ref="dz:101", name=name, source="dz")
                for name in (["Bright Little Tree"] if q == "blt" else [])
            ])

        async def search_track_page(self, q, offset, limit):
            return [song(2, "Tribute", "Bright Little Tree Sunrise", 900000)], 25

        async def search_playlist_metadata(self, q):
            assert q == "Bright Little Tree sunrise"
            return [song(1, "Bright Little Tree", "Sunrise"), song(3, "Different", "Sunrise")]

    monkeypatch.setattr(svc, "deezer", Catalog())
    async with session_scope() as s:
        out = await search("blt sunrise", users[0], s)
        assert [t.ref for t in out.tracks] == ["dz:1", "dz:2"]
        assert out.tracks_next == 25 and not out.best_artist


async def test_symbolic_artist_via_playlist_credits_and_partial_catalog_failure(users, monkeypatch):
    def response(req):
        if req.url.path == "/search/playlist":
            return httpx.Response(200, json={"data": [{"id": 1, "title": "Collection Morse Code Songs"}]})
        if req.url.path == "/playlist/1/tracks":
            return httpx.Response(200, json={"data": [
                {"id": 2, "title": ".- -.", "artist": {"id": 42, "name": "－･ ･－"}},
                {"id": 3, "title": "Noise", "artist": {"id": 43, "name": "Another Artist"}},
            ]})
        if req.url.path == "/search/album":
            return httpx.Response(404)
        return httpx.Response(200, json={"data": []})

    async with httpx.AsyncClient(transport=httpx.MockTransport(response)) as client, session_scope() as s:
        monkeypatch.setattr(svc, "deezer", DeezerClient(CatalogCfg(), client))
        out = await search("азбука морзе", users[0], s)
        assert out.best_artist and [a.ref for a in out.artists] == ["dz:42"]
        assert out.errors and [t.ref for t in out.tracks] == ["dz:2"]


async def test_verified_lowercase_initials_survive_credit_lookup_failure(users, monkeypatch):
    class Catalog:
        async def search(self, q, **kwargs):
            if q != "bot":
                return SearchResults()
            artist = CatalogArtist(id="101", ref="dz:101", source="dz", name="Blue Ocean Trio")
            return SearchResults(artists=[artist])

        async def search_track_page(self, q, offset, limit):
            tracks = [song(1, "Blue Ocean Trio", "Silent City")] if q == "Blue Ocean Trio silent" else []
            return tracks, None

        async def search_playlist_metadata(self, q):
            raise TimeoutError

    monkeypatch.setattr(svc, "deezer", Catalog())
    async with session_scope() as s:
        out = await search("bot silent", users[0], s)
        assert [a.name for a in out.artists] == ["Blue Ocean Trio"]
        assert out.track_order == ["dz:1"]


async def test_submit_reads_current_tags_after_local_completion(users, monkeypatch):
    monkeypatch.setattr(svc, "deezer", None)
    async with session_scope() as s:
        s.add(Track(uid="entry", path="entry.mp3", artist="North Wind", title="Small",
                    nd_song_id="entry", fingerprint="test"))
    async with session_scope() as s:
        assert (await search("small", users[0], s, local_only=True)).library
        row = await s.scalar(select(Track))
        row.title = "Large"
    async with session_scope() as s:
        assert (await search("large", users[0], s)).track_order == ["nd:entry"]
        assert not (await search("small", users[0], s, local_only=True)).library


async def test_expanded_search_works_when_primary_tracks_time_out(users, monkeypatch):
    class Catalog:
        async def search(self, q, **kwargs):
            return SearchResults()

        async def search_track_page(self, q, offset, limit):
            if q == "nbt sunrise":
                raise TimeoutError
            assert q == "North Bridge Trio sunrise"
            return [song(4, "North Bridge Trio", "Sunrise")], None

    monkeypatch.setattr(svc, "deezer", Catalog())
    async with session_scope() as s:
        s.add(Track(uid="first", path="first.mp3", artist="North Bridge Trio",
                    title="Fog", nd_song_id="first", fingerprint="test"))
    async with session_scope() as s:
        out = await search("nbt sunrise", users[0], s)
        assert out.errors and out.track_order == ["dz:4"]


async def test_search_collections_are_scoped_and_openable(users, monkeypatch):
    from app.api.schemas import PlaylistOut
    from app.mixes import personal_store
    from app.models import Mix, PersonalMixSeries, PersonalMixSnapshot

    async def playlists(user):
        return [PlaylistOut(id="my-playlist", name="Night drive")]

    monkeypatch.setattr("app.api.search.list_playlists", playlists)
    monkeypatch.setattr(svc, "deezer", None)
    first, second = users
    async with session_scope() as s:
        snap = PersonalMixSnapshot(user_id=first.id, period=utcnow().date(), job_id=88, basis="artists")
        series = PersonalMixSeries(id="night", user_id=first.id, custom_title="Night lights")
        s.add_all([snap, series])
        await s.flush()
        s.add(Mix(user_id=first.id, mode="normal", title="Fixture title", personal_snapshot_id=snap.id,
                  personal_series_id=series.id, stats_json={"personal_edition": personal_store.EDITION_VERSION}))
    async with session_scope() as s:
        local = await search("night", first, s, local_only=True)
        assert [(c.kind, c.title) for c in local.collections] == [("mix", "Night lights")]
        full = await search("night", first, s)
        assert {c.title for c in full.collections} == {"Night lights", "Night drive"}
        assert not (await search("night", second, s, local_only=True)).collections
        assert not (await search("unrelated", first, s)).collections
