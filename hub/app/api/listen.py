"""Listening to catalog tracks before downloading them (see app/listen.py)."""

from __future__ import annotations

import asyncio
from urllib.parse import quote

from fastapi import APIRouter, Depends, HTTPException, Request
from fastapi.responses import FileResponse, Response, StreamingResponse
from sqlalchemy import select
from starlette.background import BackgroundTask

from app import listen
from app.api.schemas import ListenOut, ListenPrefetchIn, ListenPrefetchOut
from app.auth import current_user
from app.db import session_scope
from app.models import Track, User
from app.providers.base import file_ref

router = APIRouter(prefix="/api/listen", tags=["listen"])


def _preview_requested(preview: bool = False, full: bool = False) -> bool:
    # Existing clients send full=1. Only an explicit preview=1 may select a clip.
    if full and preview:
        raise HTTPException(400, "Выберите полную версию или превью")
    return preview


async def _choose(ref: str, *, preview: bool = False) -> listen.Choice:
    try:
        return await listen.choose_preview(ref) if preview else await listen.choose(ref)
    except listen.ListenError as e:
        raise HTTPException(e.status, str(e)) from e


async def _library_metadata(c: listen.Choice) -> dict:
    if c.kind != "library" or not c.path:
        return {}
    async with session_scope() as session:
        track = (await session.execute(
            select(Track).where(Track.path == c.path.relative_to(listen.get_settings().library_dir).as_posix())
            .limit(1)
        )).scalar_one_or_none()
    try:
        size = (await asyncio.to_thread(c.path.stat)).st_size
    except OSError:
        size = None
    return {
        "source_ref": f"nd:{c.nd_song_id}" if c.nd_song_id else c.ref,
        "provider": track.source if track else None,
        "bitrate_kbps": track.bitrate_kbps if track else None,
        "codec": track.codec if track else None,
        "format": c.path.suffix.lower().lstrip(".") or None,
        "size_bytes": size,
        "downloaded": True,
    }


async def _listen_info(c: listen.Choice) -> ListenOut:
    cand = c.candidate
    fields = {
        "source_ref": file_ref(cand.provider, cand.provider_id) if cand else c.ref,
        "provider": cand.provider if cand else None,
        "bitrate_kbps": cand.bitrate_kbps if cand else None,
        "format": cand.extra.get("audio_ext") if cand else None,
        "size_bytes": cand.extra.get("size_bytes") if cand else None,
    }
    fields.update(await _library_metadata(c))
    stream_url = f"/api/listen/stream?ref={quote(c.ref, safe='')}"
    return ListenOut(
        ref=c.ref,
        kind=c.kind,
        artist=c.artist,
        title=c.title,
        duration_s=c.duration_s,
        page_url=cand.page_url if cand else None,
        nd_song_id=c.nd_song_id,
        stream_url=stream_url + ("&preview=1" if c.kind == "preview" else ""),
        **fields,
    )


@router.get("", response_model=ListenOut)
async def resolve(ref: str, preview: bool = Depends(_preview_requested), user: User = Depends(current_user)):
    """Pick a full recording by default. Only preview=1 requests a Deezer clip."""
    return await _listen_info(await _choose(ref, preview=preview))


@router.get("/source-info", response_model=ListenOut)
async def source_info(ref: str, user: User = Depends(current_user)):
    """Report metadata for an exact library entry without opening an audio stream."""
    if not ref.startswith("nd:"):
        raise HTTPException(400, "Требуется ссылка на запись из библиотеки")
    return await _listen_info(await _choose(ref))


@router.post("/prefetch", response_model=ListenPrefetchOut)
async def prefetch(body: ListenPrefetchIn, user: User = Depends(current_user)):
    """The tracks on the user's screen, top first: the Hub picks their files in the background (replaces the
    previous list)."""
    return ListenPrefetchOut(queued=listen.prefetch(user.id, body.refs))


@router.get("/stream")
async def stream(ref: str, request: Request, q: str | None = None, preview: bool = Depends(_preview_requested),
                 compare: bool = False, user: User = Depends(current_user)):
    """Audio of the chosen file (Range → 206): the library file, the server copy of the picked file (read while
    it downloads), the copy of a file of a source without plain HTTP audio, or a Deezer clip only with `preview=1`.
    `q=mobile`: the light variant for a metered network (Opus copy of a heavy file, `app.light`); the answer says
    which variant it is in `X-HomeMusic-Variant`."""
    rng = request.headers.get("range") or ""
    # the app loads the next tracks of its queue ahead (`X-HomeMusic-Prefetch`): that is no listen yet, its
    # `start` event is (app/api/plays.py), and its server copy waits for those of played tracks
    ahead = request.headers.get("x-homemusic-prefetch") == "1"
    try:
        m = await listen.open_media(ref, rng or None, ahead=ahead, quality=q, preview=preview, comparison=compare)
    except listen.ListenError as e:
        raise HTTPException(e.status, str(e)) from e
    if m.choice.kind == "full" and not ahead and not compare and (not rng or rng.startswith("bytes=0-")):
        from app.imports.core import listened

        await listened(user.id, ref)  # a track of an economy import is downloaded once listened to
    variant = {"X-HomeMusic-Listen-Kind": m.choice.kind}
    if m.variant:
        variant["X-HomeMusic-Variant"] = m.variant
    if m.path is not None:
        return FileResponse(m.path, media_type=m.media_type, headers={"Cache-Control": "no-store", **variant})
    headers = {**m.headers, "accept-ranges": "bytes", "cache-control": "no-store", **variant}
    if m.body is None:
        return Response(status_code=m.status, headers=headers)
    return StreamingResponse(m.body, status_code=m.status, headers=headers, media_type=m.media_type,
                             background=BackgroundTask(m.close) if m.close else None)
