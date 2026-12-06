from __future__ import annotations

import asyncio
from pathlib import Path

import httpx
import pytest
from sqlalchemy import select

from app.catalog import enrich
from app.catalog.models import CatalogTrack
from app.catalog.musicbrainz import MusicBrainzClient, normalize_isrc
from app.catalog.recordings import bind_source, identities, matches_recording, store_recording
from app.config import CatalogCfg
from app.db import dispose, init_engine, session_scope
from app.models import Recording, RecordingISRC, Track

MBID = "f2c21d20-7d1b-4a9c-9b2b-0230ee939ab6"
OTHER = "5a3e1171-a751-4585-ba17-231090cb5b01"
WORK = "3f244303-afd8-46f1-b5bc-09fe01cac463"
ISRC = "GBAYE9200070"


def track(**overrides):
    fields = dict(source="dz", ref="dz:42", id="42", artist="Radiohead", title="Creep", duration_s=238, isrc=ISRC)
    return CatalogTrack(**{**fields, **overrides})


def recording(**overrides):
    return {
        "id": MBID, "title": "Creep", "length": 239000,
        "artist-credit": [{"name": "Radiohead"}], "isrcs": [ISRC],
        **overrides,
    }


@pytest.fixture
async def database(db_file: Path):
    init_engine(db_file)
    try:
        yield
    finally:
        await dispose()


class Catalog:
    records = [recording()]
    detail = recording()
    work = {"languages": ["eng", "und", "fra"]}

    async def lookup_isrc(self, isrc):
        assert isrc == ISRC
        return self.records

    async def lookup_recording(self, mbid):
        assert mbid == MBID
        return self.detail

    async def lookup_work(self, mbid):
        assert mbid == WORK
        return self.work


def test_normalize_isrc():
    assert normalize_isrc("gb-aye-92-00070") == ISRC
    assert normalize_isrc("gb-aye-xx-00070") is None
    assert normalize_isrc("GBAYE９200070") is None


@pytest.mark.parametrize("overrides", [
    {"title": "Creep (Live)"}, {"title": "Creep (Remix)"}, {"title": "Creep (Instrumental)"},
    {"title": "Creep (Radio Edit)"}, {"artist": "A cover band"}, {"title": "Creeps"},
    {"duration_s": 235}, {"duration_s": None}, {"title": "Creep..."},
    {"artists": ["Radiohead", "Another artist"]},
])
def test_reject_conflicting_recording_metadata(overrides):
    assert not matches_recording(track(**overrides), recording())


def test_positive_identity_and_disambiguation():
    assert matches_recording(track(), recording())
    assert not matches_recording(track(), recording(disambiguation="live"))
    assert matches_recording(track(title="Creep (Live)"), recording(disambiguation="live"))


async def test_verified_aliases_retries_and_missing_playback_identity(database):
    client = Catalog()
    local = track(source="nd", id="local", ref="nd:local")
    file = track(source="file", id="exact", ref="file:exact")
    assert dict(await enrich.enrich_batch(client, [track(), local, file, track()])) == {
        "verified": 3, "playback_only": 1,
    }
    async with session_scope() as db:
        assert await identities(db, {"nd:local", "dz:42", "file:exact", f"mb:{MBID}"}) == {
            "nd:local": MBID, "dz:42": MBID, f"mb:{MBID}": MBID,
        }
        assert [(r.isrc, r.mbid) for r in (await db.scalars(select(RecordingISRC))).all()] == [(ISRC, MBID)]


async def test_ambiguous_isrc_quarantines_old_source_and_never_picks_first(database):
    client = Catalog()
    assert await enrich.enrich_one(client, track()) == "verified"
    client.records = [recording(), recording(id=OTHER, title="Another song")]
    assert await enrich.enrich_one(client, track()) == "ambiguous_isrc"
    assert await enrich.enrich_one(client, track(source="nd", id="b", ref="nd:b")) == "ambiguous_isrc"
    client.records = [recording()]
    assert await enrich.enrich_one(client, track()) == "source_conflict"
    async with session_scope() as db:
        assert await identities(db, {"dz:42", "nd:b"}) == {}


async def test_provider_declared_isrc_must_also_be_present_in_recording_detail(database):
    client = Catalog()
    client.detail = recording(isrcs=[])
    assert await enrich.enrich_one(client, track()) == "incompatible"
    async with session_scope() as db:
        assert await identities(db, {"dz:42"}) == {}
        assert await db.get(Recording, MBID) is None


async def test_independent_conflicting_isrc_claim_hides_existing_alias(database):
    assert await enrich.enrich_one(Catalog(), track()) == "verified"
    async with session_scope() as db:
        await store_recording(db, recording(id=OTHER), {})
        assert await identities(db, {"dz:42", f"mb:{MBID}", f"mb:{OTHER}"}) == {
            f"mb:{MBID}": MBID, f"mb:{OTHER}": OTHER,
        }


async def test_conflicting_concurrent_writers_preserve_both_claims_and_quarantine_source(database):
    async def write(mbid):
        async with session_scope() as db:
            await store_recording(db, recording(id=mbid), {})
            await bind_source(db, "dz:42", mbid, isrc=ISRC)

    await asyncio.gather(write(MBID), write(OTHER))
    async with session_scope() as db:
        assert await identities(db, {"dz:42"}) == {}
        assert set(await db.scalars(select(RecordingISRC.mbid).where(RecordingISRC.isrc == ISRC))) == {MBID, OTHER}


async def test_feature_observations_lastfm_opt_out_and_instrumental(database, monkeypatch):
    async def tags(mbid):
        assert mbid == MBID
        return [{"name": "alternative rock", "count": 100}, {"name": "90s", "count": 10}]

    monkeypatch.setattr(enrich, "lastfm_recording_tags", tags)
    client = Catalog()
    relation = {"type": "performance", "target-type": "work", "work": {"id": WORK}}
    client.detail = recording(relations=[relation])
    await enrich.enrich_one(client, track(), lastfm=True)
    async with session_scope() as db:
        metadata = (await db.get(Recording, MBID)).metadata_json
        assert metadata["work_languages"] == [
            {"source": "musicbrainz_work", "work_mbid": WORK, "raw": ["eng", "und", "fra"],
             "languages": ["en", "fr"], "confidence": 0.55},
        ]
        assert metadata["genres"] == ["rock/alternative"]
        assert metadata["lastfm_track_tags"][-1]["name"] == "90s"
    client.detail = recording(relations=[{**relation, "attributes": ["instrumental"]}])
    await enrich.enrich_one(client, track())
    async with session_scope() as db:
        metadata = (await db.get(Recording, MBID)).metadata_json
        assert metadata["work_languages"] == []
        assert metadata["genres"] == ["rock/alternative"]


async def test_optional_provider_failure_keeps_verified_alias_and_preexisting_data(database, monkeypatch):
    async def tags(mbid):
        return [{"name": "rock", "count": 20}]

    client = Catalog()
    monkeypatch.setattr(enrich, "lastfm_recording_tags", tags)
    assert await enrich.enrich_one(client, track(), lastfm=True) == "verified"

    async def unavailable(mbid):
        raise enrich.SourceDown("temporarily unavailable")

    monkeypatch.setattr(enrich, "lastfm_recording_tags", unavailable)
    assert await enrich.enrich_one(client, track(), lastfm=True) == "verified_features_pending"
    async with session_scope() as db:
        assert await identities(db, {"dz:42"}) == {"dz:42": MBID}
        assert (await db.get(Recording, MBID)).metadata_json["genres"] == ["rock"]


async def test_transport_cache_negative_and_retryable_provider_failure(database):
    paths = []

    def reply(req):
        paths.append(req.url.path)
        assert req.headers["user-agent"] == "HomeMusic test"
        if "/isrc/" in req.url.path:
            return httpx.Response(200, json={"recordings": [recording()]})
        if "/work/" in req.url.path:
            return httpx.Response(404)
        raise httpx.ConnectError("temporarily unavailable", request=req)

    async with httpx.AsyncClient(transport=httpx.MockTransport(reply)) as transport:
        catalog = MusicBrainzClient(CatalogCfg(musicbrainz_user_agent="HomeMusic test"), transport)
        catalog._limiter.interval = 0
        assert (await catalog.lookup_isrc(ISRC))[0]["id"] == MBID
        assert (await catalog.lookup_isrc(ISRC))[0]["id"] == MBID
        assert await catalog.lookup_work(WORK) == await catalog.lookup_work(WORK) == {}
        assert dict(await enrich.enrich_batch(catalog, [track()])) == {"provider_error": 1}
    assert paths.count(f"/ws/2/isrc/{ISRC}") == 1
    assert paths.count(f"/ws/2/work/{WORK}") == 1
    async with session_scope() as db:
        assert await identities(db, {"dz:42"}) == {}


async def test_library_cursor_advances_across_unindexed_local_tracks(database):
    async with session_scope() as db:
        for index, song_id in enumerate((None, "local-1", "local-2")):
            db.add(Track(uid=str(index), path=str(index), artist="Radiohead", title="Creep",
                         fingerprint="radiohead|creep", nd_song_id=song_id))
    async with session_scope() as db:
        cursor, tracks = await enrich._local_batch(db, 0, 2)
        assert [t.ref for t in tracks] == ["nd:local-1"]
        final, tracks = await enrich._local_batch(db, cursor, 2)
        assert [t.ref for t in tracks] == ["nd:local-2"]
        assert await enrich._local_batch(db, final, 2) == (final, [])
