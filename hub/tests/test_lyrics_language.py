from __future__ import annotations

import httpx

from app.catalog.lyrics_language import UA, backfill_batch, detect_vocals, lookup
from app.catalog.models import CatalogTrack
from app.db import session_scope
from app.mixes import vocal
from app.models import Recording, RecordingSource, Track
from app.net import RateLimiter
from tests.test_wave import env  # noqa: F401 - isolated HTTP API and database


ENGLISH = """
When the last train leaves the city I will walk the empty street
Every window holds a story that the morning cannot keep
Through the rain I hear the river and the bells across the square
There is no one at the station but your coat is hanging there
"""
RUSSIAN = """
Когда последний поезд уйдёт, я пойду через пустые улицы
В каждом окне осталась история, которую хранит тишина
Под дождём я слышу шум реки и звон колоколов над площадью
На станции давно никого, но твоё пальто ещё висит у двери
"""


def release() -> CatalogTrack:
    return CatalogTrack(ref="dz:100", id="100", source="dz", title="Last train", artist="Artist",
                        album_title="Release", duration_s=241, isrc="GBAYE9701368")


def result(**values):
    return {"title": "Last train", "trackName": "Last train", "artistName": "Artist",
            "albumName": "Release", "duration": 241, "plainLyrics": ENGLISH, **values}


def test_text_detection_handles_english_russian_mixed_and_low_signal():
    assert detect_vocals(ENGLISH).vocal_languages == ["en"]
    assert detect_vocals(RUSSIAN).vocal_languages == ["ru"]
    assert detect_vocals(ENGLISH + RUSSIAN).vocal_languages == ["en", "ru"]
    assert detect_vocals("[Chorus]\nla la la\nla la la").status == "unknown"


async def test_provider_requires_credit_duration_and_release_for_exact_evidence():
    def respond(req):
        assert req.headers["user-agent"] == UA
        if req.url.path.endswith("/get-cached"):
            return httpx.Response(200, json=result(trackName="Last train (Live)"))
        return httpx.Response(200, json=[
            result(duration=234), result(trackName="Last train (Live)"),
            result(artistName="Another Artist"), result(albumName="Compilation"),
        ])

    async with httpx.AsyncClient(headers={"User-Agent": UA}, transport=httpx.MockTransport(respond)) as client:
        found = await lookup(client, RateLimiter(0), release())
    assert found.vocal_languages == ["en"]
    assert not vocal.LanguagePolicy(mode="strict", languages=["en"]).accepts(found)


async def test_cross_release_agreement_and_conflict():
    rows = [result(albumName="Compilation A"), result(albumName="Compilation B")]

    def respond(req):
        return httpx.Response(404) if req.url.path.endswith("/get-cached") else httpx.Response(200, json=rows)

    async with httpx.AsyncClient(transport=httpx.MockTransport(respond)) as client:
        found = await lookup(client, RateLimiter(0), release())
        assert vocal.LanguagePolicy(mode="strict", languages=["en"]).accepts(found)
        rows[1]["plainLyrics"] = RUSSIAN
        assert (await lookup(client, RateLimiter(0), release())).status == "unknown"


async def test_background_labels_exact_local_recording_and_wave_uses_it(env):
    c = env["client"]

    class Catalog:
        async def get_track(self, identifier):
            return release().model_copy(update={"ref": f"dz:{identifier}", "id": identifier})

    async with session_scope() as db:
        db.add_all([
            Track(uid=str(i), nd_song_id=f"item-{i}", path=f"{i}.flac", artist="Artist",
                  title="Last train" if i == 100 else "Last train (Live)", duration_s=241,
                  fingerprint=f"train:{i}", deezer_track_id=str(i), isrc="GBAYE9701368")
            for i in (100, 101)
        ])
    calls = []

    def respond(req):
        calls.append(req)
        return httpx.Response(200, json=result())

    async with httpx.AsyncClient(transport=httpx.MockTransport(respond)) as client:
        assert await backfill_batch(client, Catalog(), RateLimiter(0)) == {"vocal": 1, "unknown": 1}
        assert await backfill_batch(client, Catalog(), RateLimiter(0)) == {}
    assert len(calls) == 1
    refs = await vocal.observations(1, {"nd:item-100", "nd:item-101", "dz:100"})
    assert refs.keys() == {"nd:item-100", "dz:100"}
    response = await c.get("/api/wave/vocal-language", params={"ref": "nd:item-100"})
    assert response.json()["language_source"] == "lrclib_original"
    strict = vocal.LanguagePolicy(mode="strict", languages=["en"])
    assert [t.ref for t in await vocal.library_candidates(1, strict)] == ["nd:item-100"]


async def test_musicbrainz_work_signal_stays_soft_and_manual_override_wins(env):
    c = env["client"]
    mbid = "fb20f8cb-55ab-47a0-a811-f4dfaf1cdfc8"
    async with session_scope() as db:
        db.add(Recording(mbid=mbid, metadata_json={"work_languages": [{"languages": ["en"]}]}))
        await db.flush()
        db.add(RecordingSource(ref=f"mb:{mbid}", mbid=mbid, evidence="mbid"))
    params = {"ref": f"mb:{mbid}"}
    observation = vocal.VocalObservation.model_validate((await c.get("/api/wave/vocal-language", params=params)).json())
    assert observation.language_source == "musicbrainz_work"
    assert not vocal.LanguagePolicy(mode="strict", languages=["en"]).accepts(observation)
    await c.put("/api/wave/vocal-language", params=params, json={"status": "vocal", "vocal_languages": ["ru"]})
    observed = (await c.get("/api/wave/vocal-language", params=params)).json()
    assert observed["language_source"] == "manual" and observed["vocal_languages"] == ["ru"]
