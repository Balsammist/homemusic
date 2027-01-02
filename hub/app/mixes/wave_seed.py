"""Resolve a wave seed from a local file, the library or a catalog."""

from __future__ import annotations

import asyncio
import logging
import random
from typing import Any

from sqlalchemy import select

from app.catalog.models import CatalogTrack, split_ref
from app.db import session_scope
from app.mixes.resolve import catalog_track, library_track
from app.mixes.taste import artist_key
from app.mixes.wave_error import WaveError
from app.models import Track, User
from app.services import svc

log = logging.getLogger(__name__)

ARTIST_SONGS_MAX = 60  # the seed artist's library songs put in the pool
ARTIST_ALBUMS_MAX = 30  # ... read from this many of their albums


async def _artist_songs(nd, artist_id: str, name: str) -> list[CatalogTrack]:
    """The Navidrome artist's songs, as catalog-like tracks (their Deezer record when the Hub has one)."""
    artist = await nd.get_artist(artist_id)
    albums = [a["id"] for a in artist.get("album") or [] if a.get("id")][:ARTIST_ALBUMS_MAX]
    found = await asyncio.gather(*(nd.get_album(a) for a in albums), return_exceptions=True)
    key = artist_key(name)
    songs: dict[str, dict[str, Any]] = {}
    for album in found:
        if isinstance(album, BaseException):
            continue
        for x in album.get("song") or []:
            ids = {x.get("artistId"), *(a.get("id") for a in x.get("artists") or [])}
            if x.get("id") and (artist_id in ids or artist_key(x.get("artist")) == key):
                songs.setdefault(x["id"], x)
    picked = random.sample(list(songs), min(ARTIST_SONGS_MAX, len(songs)))
    async with session_scope() as s:
        rows = {t.nd_song_id: t for t in (await s.execute(select(Track).where(Track.nd_song_id.in_(picked)))).scalars()}
    out = []
    for sid in picked:
        if (t := rows.get(sid)) is not None:
            out.append(library_track(t))
        else:
            x = songs[sid]
            out.append(CatalogTrack(ref=f"nd:{sid}", source="nd", id=sid, title=x.get("title") or "",
                                    artist=x.get("artist") or name, artists=[x.get("artist") or name],
                                    album_title=x.get("album"), duration_s=x.get("duration")))
    return out


async def _catalog_artist(name: str, songs: list[CatalogTrack]) -> str | None:
    """The Deezer artist of a library artist: from a song's catalog record, else the search by the exact name."""
    if svc.deezer is None:
        return None
    key = artist_key(name)
    for t in songs:
        if t.source != "dz":
            continue
        full = await catalog_track(t.ref)
        if full is not None and full.artist_ref and artist_key(full.artist) == key:
            return full.artist_ref
    try:
        found = await svc.deezer.search(name, kinds=("artist",), limit=5)
    except Exception as e:  # The wave goes on with the library songs.
        log.warning("wave: Deezer artist search %r failed: %s", name, e)
        return None
    return next((a.ref for a in found.artists if artist_key(a.name) == key), None)


async def _seed(seed: dict[str, Any], user: User | None = None) -> tuple[CatalogTrack | None, dict[str, Any] | None]:
    """The track or the artist a wave starts from."""
    if seed.get("by_artist"):
        nd_id = seed.get("nd_song_id")
        ref = seed.get("ref") or ""
        if ref.startswith("nd:"):
            nd_id = ref[3:]
        if nd_id and user is not None:
            from app.auth import user_navidrome

            nd = user_navidrome(user)
            try:
                artist_id = (await nd.get_song(nd_id)).get("artistId")
            except Exception as e:
                raise WaveError(404, "Исполнитель трека не найден") from e
            finally:
                await nd.aclose()
            if artist_id:
                return await _seed({"nd_artist_id": artist_id}, user)
        elif ref.startswith("dz:"):
            track = await catalog_track(ref)
            if track and track.artist_ref:
                return await _seed({"artist_ref": track.artist_ref}, user)
        raise WaveError(404, "Исполнитель трека не найден")
    if nd := seed.get("nd_song_id"):
        async with session_scope() as s:
            t = (await s.execute(select(Track).where(Track.nd_song_id == nd).limit(1))).scalar_one_or_none()
            lt = library_track(t) if t is not None else None
        if lt is None:
            raise WaveError(404, "Песни нет в библиотеке")
        if lt.source == "dz" and (full := await catalog_track(lt.ref)) is not None:
            lt = full  # the artist's ref for its radio
        return lt, None
    if ref := seed.get("ref"):
        if ref.startswith("nd:"):
            return await _seed({"nd_song_id": ref[3:]}, user)
        if ref.startswith("file:"):
            from app import listen

            c = await listen.file_candidate(ref)
            if c is None or not c.artist.strip() or not c.title.strip():
                raise WaveError(404, "Файл не найден: повторите поиск")
            return CatalogTrack(ref=ref, source="file", id=c.provider_id, title=c.title, artist=c.artist,
                                artists=[c.artist], album_title=c.album, duration_s=c.duration_s,
                                explicit=c.explicit, cover_url=c.cover_url, cover_small_url=c.cover_url), None
        if not ref.startswith("dz:") or (t := await catalog_track(ref)) is None:
            raise WaveError(404, "Трек не найден в каталоге")
        return t, None
    if (ref := seed.get("artist_ref")) and svc.deezer is not None:
        try:
            a = await svc.deezer.get_artist(split_ref(ref)[1])
        except Exception as e:
            raise WaveError(404, "Исполнитель не найден") from e
        return None, {"ref": a.ref, "name": a.name}
    if (nd_id := seed.get("nd_artist_id")) and user is not None:
        from app.auth import user_navidrome

        nd = user_navidrome(user)
        try:
            name = (await nd.get_artist(nd_id)).get("name")
            if not name:
                raise WaveError(404, "Исполнитель не найден")
            songs = await _artist_songs(nd, nd_id, name)
        except WaveError:
            raise
        except Exception as e:
            raise WaveError(404, "Исполнитель не найден") from e
        finally:
            await nd.aclose()
        return None, {"ref": await _catalog_artist(name, songs), "name": name, "nd_artist_id": nd_id, "songs": songs}
    raise WaveError(400, "Нужен ref, nd_song_id, artist_ref или nd_artist_id")
