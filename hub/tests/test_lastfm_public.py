"""Offline checks for keyless artist metadata. Only synthetic HTML and catalog data are used."""

from __future__ import annotations

import asyncio
import time
from unittest.mock import AsyncMock
from urllib.parse import quote_plus

import httpx
import pytest
import respx

from app.catalog import lastfm_public as public
from app.catalog.models import SearchResults
from app.net import RateLimiter
from app.services import svc
from tests.support import FakeDeezer, app_client

ARTIST = "Тест & Band"
SLUG = quote_plus(ARTIST)
URL = f"https://www.last.fm/ru/music/{SLUG}"
REF = "dz:10"
PAGE = f"""
<html lang="ru"><head><link rel="canonical" href="{URL}"></head>
<body><h1>Тест &amp; Band</h1>
<div><h4 class="header-metadata-tnew-title">Слушатели</h4><span class="intabbr" title="1&#8239;234">1K</span></div>
<div><h4 class="header-metadata-tnew-title">Scrobbles</h4><span class="intabbr" title="12,345,678">12M</span></div>
<div class="wiki-block"><div class="truncate-4-lines">Описание &amp; факты
<a href="/ru/music/{SLUG}/+wiki">Читать далее</a><script>bad()</script></div></div>
<ul><li class="tag"><a href="/ru/tag/indie+rock">Indie Rock</a></li>
<li class="tag"><a href="/tag/indie+rock">Indie Rock</a></li></ul>
<a href="/ru/music/{SLUG}/_/First+Song">First Song</a>
<a href="/music/{SLUG}/_/Second+Song">Second Song</a>
<a href="/music/{SLUG}/_/First+Song">duplicate</a>
<a href="/music/{SLUG}/Album">Album</a>
<a href="/music/Another/_/Other">Other</a></body></html>"""
TITLES = {"first song", "Second Song"}


def test_distinct_exact_recordings_and_artist_are_required():
    result = public.parse_artist(PAGE.encode(), ARTIST, TITLES)
    assert result["bio"]["summary"] == "Описание & факты"
    assert result["url"] == f"https://www.last.fm/music/{SLUG}"
    assert result["stats"] == {"listeners": 1234, "playcount": 12345678}
    assert result["tags"] == {"tag": [{"name": "indie rock"}]}
    for names in ({"First Song"}, {"First Song", "Other"}, {"First Song", "Album"},
                  {"First Song", "Second Song (Live)"}, {"First Song", "FIRST SONG"}):
        assert public.parse_artist(PAGE.encode(), ARTIST, names) is None


@pytest.mark.parametrize("bad", [
    PAGE.replace("Тест &amp; Band", "Other"),
    PAGE.replace(URL, "https://www.last.fm/music/Other"),
    PAGE.replace(URL, "https://other.test/music/Other"),
    PAGE.replace(f"/music/{SLUG}/_/Second+Song", f"https://other.test/music/{SLUG}/_/Second+Song"),
    "<html><h1>Checking your browser</h1></html>",
])
def test_unrelated_pages_are_never_accepted(bad):
    assert public.parse_artist(bad.encode(), ARTIST, TITLES) is None


@pytest.fixture
async def env(hub_env, monkeypatch):
    from app.main import create_app

    app = create_app()
    async with app.router.lifespan_context(app):
        fake = FakeDeezer()
        fake.search = AsyncMock(return_value=SearchResults(artists=[fake.artist("10", ARTIST)]))
        fake.get_artist_top = AsyncMock(return_value=[
            fake.track.model_copy(update={"title": title, "artist_ref": REF, "artist": ARTIST})
            for title in TITLES
        ])
        svc.deezer = fake
        monkeypatch.setattr(public, "_ACCESS", public.LastFmAccess("pages"))
        monkeypatch.setattr(public, "_LIMIT", RateLimiter(0))
        with respx.mock(assert_all_called=False) as mock:
            mock.route(host="navidrome.test").respond(json={"subsonic-response": {
                "status": "ok", "version": "1.16.1", "user": {"adminRole": True},
            }})
            async with app_client(app) as client:
                yield client, mock.get(URL), fake


async def test_public_metadata_endpoint_uses_catalog_tracks_and_caches_verified_fields(env):
    client, page, fake = env
    page.respond(html=PAGE)
    params = {"artist": ARTIST}
    for _ in range(2):
        response = await client.get("/api/catalog/lastfm-artist", params=params)
        assert response.status_code == 200, response.text
        assert response.json()["artist"]["stats"]["playcount"] == 12345678
    assert page.call_count == 1 and fake.get_artist_top.await_count == 1
    request = page.calls[0].request
    assert request.headers["user-agent"].startswith("HomeMusic-Hub/")
    assert not request.url.query and "authorization" not in request.headers and "cookie" not in request.headers
    # The cached name-only result must never apply to a second artist with the same name.
    assert (await public.lookup(ARTIST, "dz:999"))["status"] == "mismatch"
    assert page.call_count == 1


async def test_ambiguous_catalog_and_insufficient_titles_do_not_trigger_a_page_request(env):
    _, page, fake = env
    fake.search.return_value = SearchResults(artists=[fake.artist("10", ARTIST), fake.artist("11", ARTIST)])
    assert await public.lookup(ARTIST, None) == {"status": "mismatch"}
    fake.get_artist_top.return_value = fake.get_artist_top.return_value[:1]
    assert await public.lookup(ARTIST, REF) == {"status": "mismatch"}
    assert not page.called


async def test_library_titles_work_without_deezer(env):
    from app.db import session_scope
    from app.models import Track

    _, page, fake = env
    async with session_scope() as db:
        for i, title in enumerate(TITLES):
            db.add(Track(uid=f"test-{i}", path=f"qa/{i}.mp3", artist=ARTIST, title=title, fingerprint=f"test-{i}"))
    page.respond(html=PAGE)
    assert (await public.lookup(ARTIST, None))["status"] == "ok"
    assert not fake.search.called


@pytest.mark.parametrize("code", [403, 429])
async def test_refusal_and_request_limits_pause_additional_fetches(env, code):
    _, page, _ = env
    page.respond(status_code=code, headers={"Retry-After": "90"})
    assert (await public.lookup(ARTIST, REF))["status"] == "unavailable"
    assert public._ACCESS.until > time.monotonic() + (86395 if code == 403 else 895)
    public._ACCESS = public.LastFmAccess("pages")
    assert (await public.lookup(ARTIST, None))["status"] == "unavailable"
    assert page.call_count == 1


async def test_recovery_from_outage_redirect_wrong_mime_or_large_page(env, monkeypatch):
    _, page, _ = env
    for response in (
        httpx.Response(503), httpx.Response(302, headers={"location": "https://other.test"}),
        httpx.Response(200, text=PAGE), httpx.Response(200, html=PAGE + (" " * 500)),
    ):
        monkeypatch.setattr(public, "MAX_BYTES", len(PAGE.encode()) + 1)
        page.mock(return_value=response)
        assert (await public.lookup(ARTIST, REF))["status"] == "unavailable"
    page.respond(html=PAGE)
    assert (await public.lookup(ARTIST, REF))["status"] == "ok"


async def test_deadline_includes_catalog_lookup(env, monkeypatch):
    _, page, fake = env

    async def blocked(*args, **kwargs):
        await asyncio.Event().wait()

    fake.get_artist_top.side_effect = blocked
    monkeypatch.setattr(public, "TIMEOUT_S", 0.05)
    assert await asyncio.wait_for(public.lookup(ARTIST, REF), 1) == {"status": "unavailable"}
    assert not page.called


async def test_cached_artist_still_available_during_extended_pause(env):
    _, page, _ = env
    page.respond(html=PAGE)
    result = await public.lookup(ARTIST, REF)
    assert result["status"] == "ok"
    await public._ACCESS.refuse(httpx.Response(403, headers={"Retry-After": "172800"}))
    assert public._ACCESS.until > time.monotonic() + 172790
    assert await public.lookup(ARTIST, REF) == result
    assert page.call_count == 1


async def test_concurrent_public_requests_share_catalog_and_page(env):
    _, page, fake = env

    async def delayed(request):
        await asyncio.sleep(0.15)
        return httpx.Response(200, html=PAGE)

    page.mock(side_effect=delayed)
    results = await asyncio.gather(*(public.lookup(ARTIST, REF) for _ in range(6)))
    assert all(item == results[0] and item["status"] == "ok" for item in results)
    assert page.call_count == fake.get_artist_top.await_count == 1
