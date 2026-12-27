"""Personal groups preserve real taste directions and deterministic interleaving."""
from types import SimpleNamespace

from app.mixes.genres import expand
from app.mixes.personal import Direction, group_tracks, recurring_series
from app.mixes.taste import TasteTrack


def profile(*artists, geometry=None):
    tracks = {}
    for n, artist in enumerate(artists):
        key = f"dz:{n}"
        tracks[key] = TasteTrack(key=key, ref=key, artist=artist, title=f"Track {n}", score=10-n/100)
    return SimpleNamespace(tracks=tracks, geometry=geometry)


def test_artist_fallback_normalizes_case_and_supermix_interleaves():
    p = profile("Alpha", "alpha", "Beta", "Beta", "Singleton")
    groups = group_tracks(p)
    assert len(groups) == 3
    assert groups[0]["id"] == "supermix"
    assert [t.artist.lower() for t in groups[0]["members"]] == ["alpha", "beta", "alpha", "beta"]
    assert len({t.key for t in groups[0]["members"]}) == 4
    assert "singleton" not in {g["id"] for g in groups}


def test_translated_genre_tags_do_not_split_alternative_music():
    assert expand({"Alternative Music", "alternativmusik", "vaihtoehtoinen", "альтернативная музыка"}) == {"alternative"}
    assert expand({"альтернативная музыка", "alt rock", "рок"}) == {"alternative", "alternative rock", "rock"}


def test_no_decorative_groups_for_sparse_or_negative_taste():
    p = profile("Only", "Other")
    assert group_tracks(p) == []
    p.tracks["dz:1"].artist = "Only"
    p.tracks["dz:1"].score = -1
    assert group_tracks(p) == []


def test_facets_are_disjoint_bounded_and_supermix_varies_groups(monkeypatch):
    p = profile(*[f"Artist {i//2}" for i in range(16)], geometry=True)
    facets = [{"id": f"facet-{i}", "weight": 10-i, "artists": [f"Artist {i}"],
               "members": [f"dz:{2*i}", f"dz:{2*i+1}"]} for i in range(8)]
    facets[1]["members"].append("dz:0")
    monkeypatch.setattr("app.mixes.taste_select.facet_names", lambda p: facets)
    groups = group_tracks(p)
    assert len(groups) == 7 and groups[0]["id"] == "supermix"
    members = [t.key for g in groups[1:] for t in g["members"]]
    assert len(members) == len(set(members)) == 12
    assert [t.artist for t in groups[0]["members"][:6]] == [f"Artist {i}" for i in range(6)]


def test_unusable_facets_fall_back_to_actual_artist_groups(monkeypatch):
    p = profile("Alpha", "Alpha", geometry=True)
    monkeypatch.setattr("app.mixes.taste_select.facet_names", lambda p: [])
    assert [g["title"] for g in group_tracks(p)] == ["Alpha"]


async def test_hydration_restores_catalog_artwork_once_and_keeps_canonical_ref(monkeypatch):
    from app.catalog.models import CatalogTrack
    from app.mixes.personal import hydrate_tracks
    calls = []

    async def catalog(ref):
        calls.append(ref)
        return CatalogTrack(ref=ref, source="dz", id="1", artist="Alpha", title="Song",
                            duration_s=234, album_ref="dz:7", cover_url="https://example.test/art")

    monkeypatch.setattr("app.mixes.resolve.catalog_track", catalog)
    t = TasteTrack(key="nd:local", ref="dz:1", nd_song_id="local", score=1)
    groups = [{"members": [t]}, {"members": [t]}]
    records = await hydrate_tracks(groups, None)
    assert calls == ["dz:1"]
    assert records[t.key].ref == "dz:1"
    assert records[t.key].duration_s == 234
    assert records[t.key].cover_url == "https://example.test/art"
    assert t.title == ""  # Presentation hydration cannot alter taste inputs.


async def test_hydration_uses_actual_local_metadata_and_survives_unavailability():
    from app.mixes.personal import hydrate_tracks

    class Local:
        async def get_song(self, id_):
            if id_ == "missing":
                raise ConnectionError("offline")
            return {"title": "Local song", "artist": "Local artist", "duration": 192,
                    "album": "Local album", "albumId": "album", "coverArt": "art/id"}

    tracks = [TasteTrack(key=f"nd:{id_}", nd_song_id=id_, score=1) for id_ in ("song", "missing")]
    records = await hydrate_tracks([{"members": tracks}], Local())
    song = records["nd:song"]
    assert (song.title, song.artist, song.duration_s) == ("Local song", "Local artist", 192)
    assert song.album_ref == "nd:album" and song.cover_small_url == "/api/nd/cover/art%2Fid?size=300"
    assert records["nd:missing"].title == "" and records["nd:missing"].duration_s is None
    assert len(records) == 2


def test_daily_selection_is_stable_personal_and_changes_membership():
    p = profile(*(["Alpha"] * 100))
    a = group_tracks(p, day_key="1:2026-11-14")[0]["members"]
    again = group_tracks(p, day_key="1:2026-11-14")[0]["members"]
    tomorrow = group_tracks(p, day_key="1:2026-11-15")[0]["members"]
    other_user = group_tracks(p, day_key="2:2026-11-14")[0]["members"]
    assert [t.key for t in a] == [t.key for t in again]
    assert {t.key for t in a} != {t.key for t in tomorrow}
    assert [t.key for t in a] != [t.key for t in other_user]
    assert len(a) == 40 and all(t.score > 0 for t in a)


def test_recurring_series_matches_changed_clusters_independent_of_position():
    previous = {
        "first": {"tracks": ["a", "b"], "artists": ["alpha"]},
        "second": {"tracks": ["c", "d"], "artists": ["beta"]},
    }
    current = [Direction("Beta today", {"tracks": ["d", "f"], "artists": ["beta"]}, []),
               Direction("Alpha today", {"tracks": ["b", "e"], "artists": ["alpha"]}, []),
               Direction("Another Alpha", {"tracks": ["new"], "artists": ["alpha"]}, []),
               Direction("Gamma", {"tracks": ["g"], "artists": ["gamma"]}, [])]
    assert recurring_series(current, previous) == {0: "second", 1: "first"}


def test_editions_own_credits_albums_and_recordings_and_space_repeats():
    from app.catalog.models import CatalogTrack
    from app.mixes.build import Cand
    from app.mixes.personal_select import Draft, allocate, keys

    def song(source, id_, artist, title, *, album=None, credits=None, isrc=None):
        return Cand(CatalogTrack(ref=f"{source}:{id_}", source=source, id=id_, artist=artist,
                                 title=title, artists=credits or [], album_title=album, isrc=isrc),
                    {"favorites": 0}, score=10)

    lead = song("dz", "1", "Lead", "First", album="Collected Works", isrc="USAAA2400001")
    second = song("dz", "2", "Second", "Second")
    third = song("dz", "3", "Third", "Third")
    repeat = song("dz", "4", "Lead", "Another", album="Collected Works")
    lead_pool = [repeat, lead, second, third]
    rejected = [
        song("hm", "1", "Different artist", "Provider title", isrc="US-AAA-24-00001"),
        song("hm", "2", "Local spelling", "Different name"),
        song("hm", "3", "Different artist", "Another recording", album="COLLECTED WORKS (Remastered)"),
        song("hm", "4", "Different artist", "New recording", credits=["Different artist", "LEAD"]),
        song("hm", "6", "Another provider", "Third label", isrc="USAAA2400002"),
    ]
    clean = song("hm", "5", "Other", "Clean")
    rejected[1].track.isrc = "USAAA2400002"
    verified = {lead.track.ref: "verified-recording", rejected[1].track.ref: "verified-recording"}
    primary = Draft("Old title", {}, lead_pool, 6, "normal", ["lead", "second", "third"])
    neighbor = Draft("Mood", {}, [*rejected, clean], 6, "normal")
    allocate([primary, neighbor], [], verified, 2, {})
    assert primary.songs[0].artist == "lead"
    assert primary.title == "Lead / Second / Third"
    assert {c.artist for c in primary.songs[:3]} == {"lead", "second", "third"}
    assert neighbor.songs == [clean]
    assert not set().union(*(keys(c, verified) for c in primary.songs)) & keys(clean, verified)

    refresh = Draft("Mood", {}, [*rejected, clean], 6, "normal")
    allocate([refresh], primary.songs, verified, 2, {})
    assert refresh.songs == neighbor.songs


async def test_direction_radio_reaches_fifty_with_two_per_artist_and_bounded_requests():
    import asyncio
    from collections import Counter

    from app.catalog.models import CatalogTrack
    from app.mixes.build import Cand
    from app.mixes.personal import direction_candidates
    from app.mixes.personal_select import Draft, allocate

    def song(artist, index):
        key = f"{artist}-{index}"
        return CatalogTrack(ref=f"dz:{key}", source="dz", id=key, artist=artist, title=f"Song {index}")

    class Catalog:
        calls = []

        async def get_artist_related(self, key):
            return [SimpleNamespace(id=str(n)) for n in (0, 1, 1, *range(2, 20))]

        async def get_artist_top(self, key, limit):
            self.calls.append(("top", key))
            return [song(f"Lead {key}", n) for n in range(limit)]

        async def get_artist_radio(self, key):
            self.calls.append(("radio", key))
            return [song(f"Lead {key}", 0), *(song(f"Peer {key} {n}", 1) for n in range(8))]

    catalog = Catalog()
    results = await direction_candidates(catalog, "0", asyncio.Semaphore(3))
    assert len(set(catalog.calls)) == len(catalog.calls) == 13
    assert len(results) == len({track.ref for track in results})
    daily = Draft("Daily", {}, [Cand(t) for t in results], 50, "normal", ["lead 0"])
    allocate([daily], [], {}, 2, {})
    assert len(daily.songs) == 50
    assert max(Counter(c.artist for c in daily.songs).values()) == 2


async def test_direction_keeps_fast_tracks_when_radio_fails_and_related_hangs(monkeypatch):
    import asyncio

    from app.mixes.personal import direction_candidates

    track = SimpleNamespace(ref="dz:1", artist="Lead", title="Song")

    class Catalog:
        async def get_artist_related(self, key):
            await asyncio.Event().wait()

        async def get_artist_top(self, key, limit):
            return [track]

        async def get_artist_radio(self, key):
            raise ConnectionError("offline")

    slots = asyncio.Semaphore(3)
    monkeypatch.setattr("app.mixes.personal.DIRECTION_BUDGET_S", .05)
    assert await direction_candidates(Catalog(), "0", slots) == [track]
    assert not slots.locked()
