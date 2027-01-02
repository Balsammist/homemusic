"""Keyless artist details from a public Last.fm page, verified against known recording titles."""

from __future__ import annotations

import asyncio
import hashlib
import re
import unicodedata
from urllib.parse import quote_plus, unquote_plus, urlsplit

import httpx
from selectolax.lexbor import LexborHTMLParser
from sqlalchemy import select

from app.catalog.cache import cache_get, cache_set
from app.catalog.deezer import CatalogNotFound, DeezerError
from app.catalog.lastfm_access import LastFmAccess
from app.db import session_scope
from app.models import Track
from app.net import RateLimiter, make_client
from app.services import svc

BASE = "https://www.last.fm"
UA = "HomeMusic-Hub/0.1 (https://github.com/justman-1/HomeMusic-public)"
MAX_BYTES = 2 * 1024 * 1024
TIMEOUT_S = 5
_LIMIT = RateLimiter(1)
_ACCESS = LastFmAccess("pages")


def _norm(text: str) -> str:
    # Keep punctuation and version markers. Two editions must not collapse into one guessed match.
    return " ".join(unicodedata.normalize("NFC", text).casefold().split())


def _parts(href: str) -> list[str]:
    try:
        url = urlsplit(href)
    except ValueError:
        return []
    if url.netloc not in ("", "www.last.fm") or url.scheme not in ("", "https") or not url.path.startswith("/"):
        return []
    parts = url.path.strip("/").split("/")
    if parts[0] in {"ru", "en"}:
        parts.pop(0)
    return [unquote_plus(part) for part in parts]


def parse_artist(html: bytes, artist: str, titles: set[str]) -> dict | None:
    """Accept only the named artist's own /_/ track links. Albums and recommendations do not count."""
    doc = LexborHTMLParser(html)
    heading = doc.css_first("h1")
    name = _norm(artist)
    if not name or heading is None or _norm(heading.text()) != name:
        return None
    canonical = doc.css_first('link[rel="canonical"]')
    if canonical is not None:
        parts = _parts(canonical.attributes.get("href") or "")
        if len(parts) != 2 or parts[0] != "music" or _norm(parts[1]) != name:
            return None

    matches = set()
    for anchor in doc.css('a[href*="/_/"]'):
        parts = _parts(anchor.attributes.get("href") or "")
        if len(parts) == 4 and parts[0] == "music" and _norm(parts[1]) == name and parts[2] == "_":
            matches.add(_norm(parts[3]))
    if len(matches & {_norm(t) for t in titles if t.strip()}) < 2:
        return None

    stats = {}
    for label in doc.css(".header-metadata-tnew-title"):
        field = {"listeners": "listeners", "слушатели": "listeners", "scrobbles": "playcount",
                 "прослушивания": "playcount", "скробблы": "playcount"}.get(_norm(label.text()))
        if not field:
            continue
        values = label.parent.css(".intabbr[title]")
        if len(values) == 1:
            raw = values[0].attributes.get("title") or ""
            if re.fullmatch(r"[0-9]{1,3}(?:[,\s.][0-9]{3})+|[0-9]{1,18}", raw) and len(raw) < 25:
                stats[field] = int(re.sub(r"\D", "", raw))
    tags = []
    for link in doc.css('.tag a[href*="/tag/"], .catalogue-tags a[href*="/tag/"]'):
        parts = _parts(link.attributes.get("href") or "")
        if len(parts) == 2 and parts[0] == "tag" and 0 < len(parts[1]) <= 80 and parts[1] not in tags:
            tags.append(parts[1])
            if len(tags) == 6:
                break
    bio = doc.css_first(".wiki-block .truncate-4-lines, .wiki-block-content, .wiki-content, .truncate-4-lines")
    summary = ""
    if bio is not None:
        for el in bio.css('script, style, a[href*="/+wiki"], .read-more'):
            el.decompose()
        summary = " ".join(bio.text(separator=" ").split())[:2000].strip()
    if not (summary or stats or tags):
        return None
    return {"name": artist, "url": f"{BASE}/music/{quote_plus(artist)}", "stats": stats,
            "bio": {"summary": summary}, "tags": {"tag": [{"name": tag} for tag in tags]}}


async def _titles(artist: str, artist_ref: str | None) -> set[str]:
    if not artist_ref:
        async with session_scope() as db:
            rows = await db.scalars(select(Track.title).where(Track.artist == artist).distinct().limit(100))
            titles = {_norm(title) for title in rows if title.strip()}
        if len(titles) >= 2:
            return titles
    catalog = svc.deezer
    if catalog is None:
        return set()
    if not artist_ref:
        result = await catalog.search(artist, kinds=("artist",))
        refs = {a.ref for a in result.artists if _norm(a.name) == _norm(artist)}
        if len(refs) != 1:
            return set()
        artist_ref = refs.pop()
    if not re.fullmatch(r"dz:[0-9]+", artist_ref):
        return set()
    tracks = await catalog.get_artist_top(artist_ref[3:], limit=30)
    return {t.title for t in tracks if t.artist_ref == artist_ref and _norm(t.artist) == _norm(artist)}


async def _page(artist: str) -> bytes | None:
    await _LIMIT.wait()
    if await _ACCESS.paused():
        return None
    headers = {"User-Agent": UA, "Accept": "text/html", "Accept-Language": "ru"}
    async with make_client(headers=headers, timeout=4) as client:
        async with client.stream("GET", f"{BASE}/ru/music/{quote_plus(artist)}", follow_redirects=False) as response:
            if response.status_code in (403, 429):
                await _ACCESS.refuse(response)
                return None
            if response.status_code != 200 or response.headers.get("content-type", "").split(";")[0] != "text/html":
                return None
            body = bytearray()
            async for chunk in response.aiter_bytes():
                if len(body) + len(chunk) > MAX_BYTES:
                    return None
                body.extend(chunk)
            return bytes(body)


async def lookup(artist: str, artist_ref: str | None) -> dict:
    """Return only verified, structured metadata. Never persist error pages, redirects or raw HTML."""
    artist = artist.strip()
    if not artist or artist in {".", ".."}:
        return {"status": "mismatch"}
    identity = f"{artist_ref or ''}\0{_norm(artist)}".encode()
    key = "metadata:lastfm-public:ru:v1:" + hashlib.sha256(identity).hexdigest()
    try:
        async with asyncio.timeout(TIMEOUT_S), _ACCESS.request_lock(key):
            return await _lookup(key, artist, artist_ref)
    except TimeoutError:
        return {"status": "unavailable"}


async def _lookup(key: str, artist: str, artist_ref: str | None) -> dict:
    hit = await cache_get(key)
    if hit:
        return hit
    if await _ACCESS.paused():
        return {"status": "unavailable"}
    try:
        titles = await _titles(artist, artist_ref)
        if len(titles) < 2:
            return {"status": "mismatch"}
        async with _ACCESS.lock:
            page = await _page(artist)
        if not page:
            return {"status": "unavailable"}
        data = parse_artist(page, artist, titles)
    except (TimeoutError, httpx.HTTPError, DeezerError, CatalogNotFound, ValueError):
        return {"status": "unavailable"}
    result = {"status": "ok", "artist": data} if data else {"status": "mismatch"}
    await cache_set(key, result, 86400 if data else 600)
    return result
