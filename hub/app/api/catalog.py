"""Spotify-like artist and album pages with library ownership (FR-4)."""

from __future__ import annotations

import asyncio
import hashlib
import json
import logging
import unicodedata

import httpx
from fastapi import APIRouter, Depends, HTTPException, Query
from sqlalchemy.ext.asyncio import AsyncSession

from app.api.schemas import AlbumOut, ArtistPageOut, TrackOut
from app.auth import current_user, user_navidrome
from app.catalog.deezer import CatalogNotFound, DeezerError
from app.catalog.models import ArtistPage, CatalogAlbum, CatalogTrack, split_ref
from app.db import get_session
from app.library.owned import annotate_albums, annotate_tracks
from app.models import User
from app.services import svc

router = APIRouter(prefix="/api/catalog", tags=["catalog"])
log = logging.getLogger(__name__)


def _split(ref: str) -> tuple[str, str]:
    try:
        return split_ref(ref)
    except ValueError as e:
        raise HTTPException(400, "Неверная ссылка на каталог") from e


async def get_artist_page(ref: str) -> ArtistPage:
    src, id_ = _split(ref)
    try:
        if src == "dz" and svc.deezer:
            return await svc.deezer.get_artist_page(id_)
        if src == "hm" and svc.hitmoz_catalog:
            return await svc.hitmoz_catalog.get_artist(id_)
    except HTTPException:
        raise
    except Exception as e:
        if type(e).__name__ == "CatalogNotFound":
            raise HTTPException(404, "Исполнитель не найден") from e
        raise HTTPException(502, f"Каталог недоступен: {e}") from e
    raise HTTPException(404, "Исполнитель не найден")


async def get_album(ref: str) -> CatalogAlbum:
    src, id_ = _split(ref)
    try:
        if src == "dz" and svc.deezer:
            return await svc.deezer.get_album(id_)
        if src == "hm" and svc.hitmoz_catalog:
            return await svc.hitmoz_catalog.get_album(id_)
    except Exception as e:
        if type(e).__name__ == "CatalogNotFound":
            raise HTTPException(404, "Альбом не найден") from e
        raise HTTPException(502, f"Каталог недоступен: {e}") from e
    raise HTTPException(404, "Альбом не найден")


@router.get("/artist-album-counts", response_model=dict[str, int])
async def artist_album_counts(
    name: list[str] = Query(default=[], max_length=8),
    ref: list[str] = Query(default=[], max_length=8),
    user: User = Depends(current_user),
):
    deezer = svc.deezer
    if deezer is None:
        return {}

    def artist_key(value: str) -> str:
        return unicodedata.normalize("NFC", " ".join(value.split()).casefold())

    async def count(value: str, is_ref: bool) -> int | None:
        async def lookup() -> int | None:
            if is_ref:
                artist_id = value.removeprefix("dz:")
                if not value.startswith("dz:") or not artist_id.isascii() or not artist_id.isdigit():
                    return None
            else:
                if not value.strip() or len(value) > 300:
                    return None
                result = await deezer.search(value, kinds=("artist",), limit=8)
                key = artist_key(value)
                matches = {a.id for a in result.artists if artist_key(a.name) == key}
                if len(matches) != 1:
                    return None
                artist_id = matches.pop()
            return sum(album.record_type == "album" for album in await deezer.get_artist_albums(artist_id))

        try:
            return await asyncio.wait_for(lookup(), timeout=12)
        except (CatalogNotFound, DeezerError, httpx.HTTPError, TimeoutError):
            log.debug("Artist album count unavailable for %r", value, exc_info=True)
            return None

    names = list(dict.fromkeys(name))
    refs = list(dict.fromkeys(ref))
    counts = await asyncio.gather(*(count(value, False) for value in names), *(count(value, True) for value in refs))
    return {value: n for value, n in zip(names + refs, counts, strict=True) if n is not None}


@router.get("/artist/{ref}", response_model=ArtistPageOut)
async def artist(ref: str, user: User = Depends(current_user), s: AsyncSession = Depends(get_session, scope="function")):
    page = await get_artist_page(ref)
    albums = await annotate_albums(s, page.albums, user.id)
    albums.sort(key=lambda a: (a.release_date is not None, a.release_date), reverse=True)
    return ArtistPageOut(
        artist=page.artist,
        top_tracks=await annotate_tracks(s, page.top_tracks, user.id),
        albums=[a for a in albums if a.record_type == "album"],
        singles=[a for a in albums if a.record_type in ("single", "ep")],
        compilations=[a for a in albums if a.record_type == "compile"],
    )


@router.get("/album/{ref}", response_model=AlbumOut)
async def album(ref: str, user: User = Depends(current_user), s: AsyncSession = Depends(get_session, scope="function")):
    a = await get_album(ref)
    return (await annotate_albums(s, [a], user.id))[0]


@router.get("/youtube-views")
async def youtube_views(artist: str = Query(min_length=1, max_length=300),
                        title: str = Query(min_length=1, max_length=300),
                        duration_s: int | None = Query(None, gt=0),
                        user: User = Depends(current_user)) -> dict[str, int | str] | None:
    from app.catalog.cache import cached
    from app.providers.base import ProviderError, TrackQuery
    from app.providers.ytdlp import YtdlpProvider

    provider = svc.providers.get("ytdlp")
    if not isinstance(provider, YtdlpProvider):
        return None
    query = TrackQuery(artist=artist.strip(), title=title.strip(), duration_s=duration_s)
    if not query.artist or not query.title:
        return None
    identity = json.dumps([query.artist.casefold(), query.title.casefold(), duration_s], ensure_ascii=False)
    key = f"metadata:youtube-views:v1:{hashlib.sha256(identity.encode()).hexdigest()}"

    async def lookup() -> dict[str, int | str] | None:
        result = await asyncio.wait_for(provider.official_view_count(query), timeout=12)
        if result is None:
            return None
        url, views = result
        return {"url": url, "view_count": views}

    try:
        return await cached(key, 6 * 60 * 60, lookup)
    except (TimeoutError, ProviderError):
        return None


@router.get("/track/{ref}", response_model=TrackOut)
async def track(ref: str, user: User = Depends(current_user), s: AsyncSession = Depends(get_session, scope="function")):
    """Metadata only: visible library rows can hydrate without resolving audio."""
    from app.catalog.cache import cache_get
    from app.mixes.personal import hydrate_tracks
    from app.mixes.taste import TasteTrack

    src, ident = _split(ref)
    cached = await cache_get(f"mix:track:{ref}")
    if cached:
        record = CatalogTrack.model_validate(cached)
        if record.ref != ref:
            raise HTTPException(502, "Кэш метаданных содержит другую идентичность")
    elif src == "dz" and svc.deezer:
        try:
            record = await svc.deezer.get_track(ident)
        except Exception as error:
            status = 404 if type(error).__name__ == "CatalogNotFound" else 502
            raise HTTPException(status, "Трек не найден" if status == 404 else "Каталог временно недоступен") from error
    elif src == "hm" and svc.hitmoz_catalog:
        try:
            record = await svc.hitmoz_catalog.get_track(ident)
        except ValueError as error:
            raise HTTPException(400, "Неверная ссылка на трек") from error
        except Exception as error:
            raise HTTPException(502, "Источник метаданных временно недоступен") from error
    elif src == "file":
        from app.listen import file_candidate
        from app.providers.base import file_ref

        candidate = await file_candidate(ref)
        if candidate is None or file_ref(candidate.provider, candidate.provider_id) != ref:
            raise HTTPException(404, "Метаданные файла недоступны")
        if not candidate.cover_url and (provider := svc.providers.get(candidate.provider)):
            try:
                enriched = await provider.enrich(candidate)
                if file_ref(enriched.provider, enriched.provider_id) == ref:
                    candidate = enriched
            except Exception as error:
                raise HTTPException(502, "Источник метаданных временно недоступен") from error
        record = CatalogTrack(ref=ref, source="file", id=ident, title=candidate.title,
                              artist=candidate.artist, duration_s=candidate.duration_s,
                              album_title=candidate.album, cover_url=candidate.cover_url,
                              cover_small_url=candidate.cover_url)
    elif src == "nd":
        member = TasteTrack(key=ref, nd_song_id=ident)
        async with user_navidrome(user) as nd:
            records = await hydrate_tracks([{"members": [member]}], nd)
        record = records[ref]
        if not record.title:
            raise HTTPException(404, "Трек не найден")
    else:
        raise HTTPException(404, "Метаданные трека недоступны")
    result = (await annotate_tracks(s, [record], user.id))[0]
    if src == "nd":
        result.owned, result.nd_song_id = True, ident
    return result
