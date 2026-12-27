"""Explicit RuTracker FLAC downloads using the native transport and existing import queue."""

from __future__ import annotations

import asyncio
import base64
import hashlib
import hmac
import json
import logging
import os
import secrets
import signal
import time
from datetime import UTC, datetime, timedelta
from functools import partial
from pathlib import Path
from typing import Literal

from fastapi import APIRouter, Depends, HTTPException, Request
from pydantic import BaseModel, Field, SecretStr
from sqlalchemy import func, or_, select, update
from sqlalchemy.ext.asyncio import AsyncSession

from app.api.schemas import TorrentProgressOut, TorrentSourceOut
from app.auth import admin_user, current_user
from app.catalog.cache import cache_delete, cache_get, cache_set
from app.config import get_settings
from app.db import get_session, session_scope
from app.events import bus
from app.favorites import download_failed
from app.jobs import torrent_seeding
from app.jobs.downloads import after_import, import_downloaded, item_out, meta_from_catalog, update_item
from app.jobs.queue import enqueue, handler, notify, on_final_failure
from app.library import probe
from app.library.importer import cleanup_dir, library_abs, staging_dir_for
from app.library.owned import ACTIVE_STATUSES
from app.matching.normalize import fingerprint, normalize_artist, normalize_title
from app.models import DownloadBatch, DownloadItem, Job, Track, User
from app.providers.base import Candidate, TrackQuery
from app.services import svc

log = logging.getLogger(__name__)
router = APIRouter(prefix="/api/downloads/rutracker", tags=["downloads"])
JOB_KIND = "rutracker_track"
RELEASE_JOB_KIND = "rutracker_release"
account_lock = asyncio.Lock()
AVAILABILITY_KEY = "rutracker:availability"
WAITING = "awaiting_access"
WAIT_POLL_SECONDS = 15
WAIT_DEFAULT = "Временно недоступен сервер RuTracker."
ADMIN_REASONS = {"connect", "reauth", "challenge", "upgrade"}
access_changed = asyncio.Event()
update_torrent_item = partial(update_item, preserve_cancelled=True)


class CatalogIn(BaseModel):
    query: str = Field(min_length=1, max_length=200)


class ReleasesIn(BaseModel):
    selection: str = Field(max_length=8192)


class DownloadIn(ReleasesIn):
    accept_image: bool = False
    cue: str | None = Field(default=None, max_length=512 * 1024)


class AutomaticIn(BaseModel):
    reference: str = Field(max_length=128)
    codec: Literal["flac", "mp3"] = "flac"
    artist: str = Field(min_length=1, max_length=512)
    title: str = Field(min_length=1, max_length=512)
    album: str | None = Field(default=None, max_length=512)
    duration_s: float | None = Field(default=None, gt=0, le=24 * 3600)


class AutomaticBatchIn(BaseModel):
    tracks: list[AutomaticIn] = Field(min_length=1, max_length=1000)
    title: str = Field(default="", max_length=512)


class PlanTrack(AutomaticIn):
    group: str | None = Field(default=None, max_length=512)
    isrc: str | None = Field(default=None, max_length=32)
    disc: int | None = Field(default=None, gt=0)
    track: int | None = Field(default=None, gt=0)


class PlanIn(BaseModel):
    tracks: list[PlanTrack] = Field(min_length=1, max_length=300)
    title: str = Field(default="", max_length=512)


class TorrentPreferences(BaseModel):
    enabled: bool = True
    flac: bool = True
    mp3: bool = True
    fallback: bool = True
    reuse: bool = True
    seeding: bool = False
    seed_upload_kib: int = Field(default=256, ge=16, le=20480)
    seed_storage_gib: int = Field(default=4, ge=1, le=128)
    paused_seeds: list[str] = Field(default_factory=list)


class TorrentPreferencesPatch(BaseModel):
    enabled: bool | None = None
    flac: bool | None = None
    mp3: bool | None = None
    fallback: bool | None = None
    reuse: bool | None = None
    seeding: bool | None = None
    seed_upload_kib: int | None = Field(default=None, ge=16, le=20480)
    seed_storage_gib: int | None = Field(default=None, ge=1, le=128)


class AccountIn(BaseModel):
    action: Literal["login", "reauth", "answer", "refresh", "check", "disconnect"]
    username: str = Field(default="", max_length=128)
    password: SecretStr = Field(default=SecretStr(""), max_length=512)
    confirmation: str = Field(default="", max_length=2048)
    challenge: str = Field(default="", max_length=2048)
    answer: str = Field(default="", max_length=128)


def preferences(user: User) -> TorrentPreferences:
    return TorrentPreferences.model_validate(user.torrent_preferences or {})


def ensure_available(user: User, codec: str = "flac"):
    options = preferences(user)
    if not options.enabled or not getattr(options, codec):
        raise HTTPException(403, f"Загрузка {codec.upper()} с RuTracker выключена в настройках.")
    if not configured():
        raise HTTPException(503, "Загрузка с RuTracker не настроена в Hub.")
    return options


class LookupFailed(ValueError):
    def __init__(self, message: str, *, unavailable=False, reason=None, retry_after=None):
        super().__init__(message)
        self.unavailable = unavailable
        self.reason = reason
        self.retry_after = retry_after


class Cancelled(Exception):
    pass


def configured() -> Path | None:
    settings = get_settings()
    path = settings.rutracker_worker
    return path if path and path.is_file() and settings.rutracker_python.is_file() and settings.hub_secret_key else None


def signed(user: User, kind: str, payload: dict) -> str:
    body = base64.urlsafe_b64encode(json.dumps(
        {"user": user.id, "kind": kind, "until": int(time.time()) + 900, "value": payload},
        ensure_ascii=False, separators=(",", ":"),
    ).encode()).decode()
    mac = hmac.new(get_settings().hub_secret_key.encode(), body.encode(), hashlib.sha256).hexdigest()
    return f"{body}.{mac}"


def selected(user: User, kind: str, token: str) -> dict:
    try:
        body, mac = token.split(".", 1)
        expected = hmac.new(get_settings().hub_secret_key.encode(), body.encode(), hashlib.sha256).hexdigest()
        if not hmac.compare_digest(mac, expected):
            raise ValueError
        data = json.loads(base64.urlsafe_b64decode(body))
        if data["user"] != user.id or data["kind"] != kind or data["until"] < time.time():
            raise ValueError
        return data["value"]
    except (ValueError, KeyError, TypeError) as exc:
        raise HTTPException(400, "Выбор RuTracker устарел. Повторите поиск.") from exc


async def run_worker(operation: str, payload: dict, stage: Path | None = None, progress=None) -> dict:
    worker = configured()
    if not worker:
        raise LookupFailed("Загрузка с RuTracker не настроена в Hub.")
    args = [str(get_settings().rutracker_python), "-B", str(worker), operation]
    if stage is not None:
        args.append(str(stage / "results"))
    process = await asyncio.create_subprocess_exec(
        *args, stdin=asyncio.subprocess.PIPE, stdout=asyncio.subprocess.PIPE,
        stderr=asyncio.subprocess.DEVNULL, start_new_session=True, limit=1024 * 1024,
    )
    try:
        assert process.stdin is not None and process.stdout is not None
        process.stdin.write(json.dumps(payload, ensure_ascii=False).encode() + b"\n")
        await process.stdin.drain()
        process.stdin.close()
        timeout = {"account": 100, "availability": 19, "automatic": 420, "release_download": 420, "restore_seeds": 420}
        async with asyncio.timeout(timeout.get(operation, 290)):
            while True:
                try:
                    line = await asyncio.wait_for(process.stdout.readline(), 2)
                except TimeoutError:
                    if progress:
                        await progress(None)
                    continue
                if not line:
                    raise LookupFailed("Процесс RuTracker завершился без результата.")
                event = json.loads(line)
                if event["event"] == "error":
                    failure = LookupFailed(event["message"], unavailable=event.get("unavailable", False),
                                           reason=event.get("reason"), retry_after=event.get("retry_after"))
                    if failure.unavailable and operation not in {"account", "availability"}:
                        async with account_lock:
                            await cache_access(access_failure(failure), background_failure=True)
                    if progress and event.get("route_result"):
                        await progress({**event, "phase": "route_stopped"})
                    raise failure
                if event["event"] == "done":
                    return event["result"]
                if progress:
                    await progress(event)
    except TimeoutError as exc:
        raise LookupFailed("Истекло время операции RuTracker.") from exc
    finally:
        try:
            await asyncio.wait_for(process.wait(), 1)
        except TimeoutError:
            try:
                os.killpg(process.pid, signal.SIGTERM)
                await asyncio.wait_for(process.wait(), 3)
            except TimeoutError:
                os.killpg(process.pid, signal.SIGKILL)
                await process.wait()
            except ProcessLookupError:
                await process.wait()


async def lookup(operation, payload):
    if not configured():
        raise HTTPException(503, "Загрузка с RuTracker не настроена в Hub.")
    try:
        return await run_worker(operation, payload)
    except LookupFailed as exc:
        raise HTTPException(502, str(exc)) from exc


def access_failure(exc: LookupFailed) -> dict:
    return {"available": False, "reason": exc.reason or "temporary", "message": str(exc),
            "retry_after": exc.retry_after}


async def cache_access(state: dict, *, background_failure=False) -> None:
    now = time.time()
    if background_failure:
        previous = await cache_get(AVAILABILITY_KEY)
        if isinstance(previous, dict) and not previous["available"]:
            if previous.get("reason") in ADMIN_REASONS:
                return
            if previous.get("retry_until", 0) > now + (state.get("retry_after") or 0):
                return
    if state["available"]:
        ttl = 180
    elif state.get("reason") in ADMIN_REASONS:
        ttl = 365 * 86400
    else:
        delay = state.get("retry_after") or 0
        ttl = max(30, delay)
        state = {**state, "retry_until": now + delay}
    await cache_set(AVAILABILITY_KEY, state, ttl)


async def access_state() -> dict:
    async with account_lock:
        cached = await cache_get(AVAILABILITY_KEY)
        if isinstance(cached, dict):
            return cached
        if not configured():
            return {"available": False, "reason": "upgrade", "message": "Загрузка с RuTracker не настроена в Hub."}
        try:
            state = await run_worker("availability", {})
        except LookupFailed as exc:
            state = access_failure(exc)
        except (OSError, ValueError):
            state = {"available": False, "reason": "temporary", "message": WAIT_DEFAULT}
        await cache_access(state)
        return state


@router.get("/status")
async def status(user: User = Depends(current_user)):
    options = preferences(user)
    source = bool(configured() and options.enabled and (options.flac or options.mp3))
    state = await access_state() if source else {"available": False}
    ready = state["available"] is True
    return {"enabled": ready and options.flac, "mp3": ready and options.mp3,
            "can_queue_flac": source and options.flac, "can_queue_mp3": source and options.mp3,
            "access": "ready" if ready else state.get("reason", "temporary" if source else "disabled"),
            "message": state.get("message"), "manage_account": source and user.is_admin}


async def resume_waiting() -> None:
    async with session_scope() as s:
        ids = (await s.scalars(select(DownloadItem.id).where(DownloadItem.status == WAITING))).all()
    if not ids:
        return
    state = await access_state()
    async with session_scope() as s:
        # Acquire the write transaction before reading preferences and checking cancellation.
        await s.execute(update(DownloadItem).where(DownloadItem.id == ids[0])
                        .values(updated_at=DownloadItem.updated_at))
        groups: dict[int, list[int]] = {}
        changed = []
        jobs = (await s.scalars(select(Job).where(
            Job.kind.in_((JOB_KIND, RELEASE_JOB_KIND)), Job.status.in_(("queued", "running")),
        ))).all()
        busy_items = {item_id for job in jobs
                      for item_id in (job.payload_json.get("item_ids") or [job.payload_json.get("item_id")])}
        for item_id in ids:
            item = await s.get(DownloadItem, item_id)
            if not item or item.status != WAITING:
                continue
            user = await s.get(User, item.user_id)
            options = preferences(user) if user else None
            codec = (item.query_json.get("rutracker_auto") or {}).get("codec", "flac")
            if not options or not (options.enabled and getattr(options, codec)):
                item.status, item.error = "cancelled", f"Загрузка {codec.upper()} выключена в настройках."
                await download_failed(s, item)
            elif item.id in busy_items:
                continue
            elif not state["available"]:
                reason = state.get("message") or WAIT_DEFAULT
                if item.error == reason:
                    continue
                item.error = reason
            else:
                item.status, item.error = "queued", None
                if item.query_json.get("rutracker_grouped"):
                    groups.setdefault(item.batch_id, []).append(item.id)
                else:
                    await enqueue(s, JOB_KIND, {"item_id": item.id}, max_attempts=1, priority=-1)
            changed.append(item)
        for ids in groups.values():
            await enqueue(s, RELEASE_JOB_KIND, {"item_ids": ids}, max_attempts=1, priority=-1)
        await s.flush()
        events = [(item.user_id, item_out(item).model_dump(mode="json")) for item in changed]
    for user_id, event in events:
        bus.publish(user_id, "download", event)
    if state["available"] and events:
        notify()


async def access_loop() -> None:
    while True:
        access_changed.clear()
        try:
            await resume_waiting()
        except Exception:
            log.exception("RuTracker access check failed")
        try:
            await asyncio.wait_for(access_changed.wait(), WAIT_POLL_SECONDS)
        except TimeoutError:
            pass


@router.get("/settings")
async def get_preferences(user: User = Depends(current_user)):
    return settings_out(user)


def settings_out(user: User):
    return {**preferences(user).model_dump(), "configured": configured() is not None,
            "manage_account": user.is_admin}


def account_out(user: User, state: dict) -> dict:
    result = state.copy()
    credential_id = result.pop("credential_id", None)
    if result["status"] == "captcha":
        challenge = {"id": result["challenge_id"], "credential_id": credential_id}
        return {"status": "captcha", "challenge": signed(user, "account", challenge),
                "captcha_image": result["captcha_image"]}
    if credential_id and result["status"] in {"connected", "expired"}:
        result["confirmation"] = signed(user, "disconnect", {"id": credential_id})
    return result


@router.get("/account")
async def account_status(user: User = Depends(admin_user)):
    if not configured():
        return {"status": "unconfigured", "message": "На этом сервере HomeMusic не настроен загрузчик RuTracker."}
    async with account_lock:
        try:
            state = await run_worker("account", {"action": "status"})
        except LookupFailed as exc:
            state = {"status": "unavailable", "message": str(exc)}
        cached = await cache_get(AVAILABILITY_KEY)
        if state["status"] in {"connected", "disconnected", "expired"} and isinstance(cached, dict) and (
            cached.get("reason") == "challenge"
        ):
            state.update(reason="challenge", message=cached.get("message"))
    return account_out(user, state)


@router.post("/account")
async def change_account(request: Request, user: User = Depends(admin_user)):
    try:
        body = AccountIn.model_validate(await request.json())
    except ValueError:
        raise HTTPException(400, "Проверьте данные для входа в RuTracker.") from None
    data = {"action": body.action}
    if body.action == "login":
        if not body.username.strip() or not body.password.get_secret_value():
            raise HTTPException(400, "Введите логин и пароль RuTracker.")
        data.update(username=body.username.strip(), password=body.password.get_secret_value())
    elif body.action == "disconnect":
        if not body.confirmation:
            raise HTTPException(400, "Обновите статус и подтвердите удаление сохранённого входа.")
        data["credential_id"] = selected(user, "disconnect", body.confirmation)["id"]
    elif body.action in {"answer", "refresh"}:
        if body.action == "answer" and not body.answer.strip():
            raise HTTPException(400, "Введите код с картинки.")
        challenge = selected(user, "account", body.challenge)
        data.update(challenge_id=challenge["id"], credential_id=challenge.get("credential_id"),
                    answer=body.answer.strip())
    async with account_lock:
        try:
            result = await lookup("account", data)
        except HTTPException as exc:
            failure = exc.__cause__
            state = access_failure(failure) if isinstance(failure, LookupFailed) else {
                "available": False, "message": WAIT_DEFAULT}
            await cache_access(state)
            raise
        result_status = result["status"]
        if result_status == "disconnected":
            wait_message = result.get("message") or "Подключите RuTracker в настройках загрузок HomeMusic."
        else:
            wait_message = result.get("message")
        if body.action == "check" or result_status != "connected":
            await cache_access({"available": result_status == "connected" and result.get("available") is True,
                                "message": wait_message, "retry_after": result.get("retry_after"),
                                "reason": result.get("reason") or {
                                    "disconnected": "connect", "expired": "reauth", "captcha": "reauth",
                                }.get(result_status, "temporary")})
        else:
            await cache_delete(AVAILABILITY_KEY)
        access_changed.set()
    return account_out(user, result)


@router.post("/settings")
async def change_preferences(body: TorrentPreferencesPatch, user: User = Depends(current_user),
                             s: AsyncSession = Depends(get_session, scope="function")):
    row = await s.get(User, user.id)
    values = {**preferences(row).model_dump(), **body.model_dump(exclude_none=True)}
    row.torrent_preferences = values
    await s.commit()
    if not values["enabled"] or not values["seeding"]:
        await torrent_seeding.stop(user.id)
    access_changed.set()
    return settings_out(row)


@router.get("/seeding")
async def seeding(user: User = Depends(current_user)):
    options = preferences(user)
    enabled = options.enabled and options.seeding
    current = torrent_seeding.states.get(user.id, {}) if enabled else {}
    live = {row["id"]: row for row in current.get("torrents", []) if row.get("id")}
    saved = await asyncio.to_thread(torrent_seeding.archives, user.id)
    rows = [{**row, **live.get(row["id"], {}),
             "paused": row["id"] in options.paused_seeds, "enabled": enabled} for row in saved]
    return {"enabled": enabled, "error": current.get("error"), "torrents": rows,
            "size_bytes": sum(row["size_bytes"] for row in saved), "limit_bytes": options.seed_storage_gib * 1024**3}


class SeedAction(BaseModel):
    action: Literal["pause", "resume", "remove"]


@router.post("/seeding/restore")
async def restore_seeding(user: User = Depends(current_user)):
    options = preferences(user)
    if not configured() or not options.enabled or not options.seeding:
        raise HTTPException(409, "Включите отдачу RuTracker в настройках.")
    async with session_scope() as s:
        rows = (await s.execute(select(DownloadItem.query_json, Track.path).join(Track, DownloadItem.track_id == Track.id)
                 .where(DownloadItem.user_id == user.id, DownloadItem.provider == "rutracker",
                        DownloadItem.status.in_(("importing", "done")),
                        func.json_extract(DownloadItem.query_json, "$.rutracker_verification").is_not(None))
                 .order_by(DownloadItem.id.desc()).limit(50))).all()
    library = get_settings().library_dir.resolve()
    files, skipped = [], []
    seen = set()
    for data, path in rows:
        report = data["rutracker_verification"]
        record = report.get("recording", {})
        title = record.get("title", path)
        origin = report.get("release", {})
        key = (origin.get("topic"), report.get("torrent_path"))
        if key in seen:
            continue
        seen.add(key)
        local = library_abs(path).resolve()
        if report.get("cue_image"):
            skipped.append({"title": title, "retained": False, "error": "В медиатеке отдельный трек из образа CUE."})
        elif (report.get("status") == "confirmed" and local.is_relative_to(library) and local.is_file()
              and report.get("sha256") and key[0] and key[1]):
            size = report.get("file_bytes")
            if size is not None and size != local.stat().st_size:
                skipped.append({"title": title, "retained": False, "error": "После импорта изменился размер файла."})
                continue
            files.append({**report, "file": str(local)})
    result = await lookup("restore_seeds", {"files": files, **seed_arguments(user.id, options)}) if files else {"results": []}
    return {"results": [*result["results"], *skipped]}


@router.post("/seeding/{infohash}")
async def seed_action(infohash: str, body: SeedAction, user: User = Depends(current_user),
                      s: AsyncSession = Depends(get_session, scope="function")):
    if not torrent_seeding.valid_id(infohash):
        raise HTTPException(404, "Раздача не найдена.")
    if not (torrent_seeding.seed_dir(user.id) / infohash / "manifest.json").is_file():
        raise HTTPException(404, "Раздача не найдена.")
    row = await s.get(User, user.id)
    options = preferences(row)
    paused = set(options.paused_seeds)
    if body.action in {"pause", "remove"}:
        paused.add(infohash)
    else:
        paused.discard(infohash)
    row.torrent_preferences = {**options.model_dump(), "paused_seeds": sorted(paused)}
    await s.commit()
    if body.action == "remove":
        await torrent_seeding.forget_archive(user.id, infohash)
        await s.refresh(row)
        current = preferences(row)
        row.torrent_preferences = {**current.model_dump(),
                                   "paused_seeds": sorted(set(current.paused_seeds) - {infohash})}
        await s.commit()
    return {"ok": True}


@router.post("/catalog")
async def catalog(body: CatalogIn, user: User = Depends(current_user)):
    ensure_available(user)
    result = await lookup("catalog", body.model_dump())
    return [{"label": row["label"], "selection": signed(user, "recording", row["recording"])}
            for row in result["recordings"]]


@router.post("/releases")
async def releases(body: ReleasesIn, user: User = Depends(current_user)):
    ensure_available(user)
    recording = selected(user, "recording", body.selection)
    result = await lookup("releases", {"recording": recording})
    return [{"label": row["label"], "auto": row["auto"], "cue_image": row["cue_image"],
             "size": row["size"], "selection": signed(user, "file", row)}
            for row in result["candidates"]]


@router.post("")
async def download(body: DownloadIn, user: User = Depends(current_user),
                   s: AsyncSession = Depends(get_session, scope="function")):
    ensure_available(user)
    choice = selected(user, "file", body.selection)
    if choice["cue_image"] and not body.accept_image:
        raise HTTPException(400, "Подтвердите загрузку всего FLAC-образа.")
    request_id = hashlib.sha256(body.selection.encode()).hexdigest()
    batch = DownloadBatch(user_id=user.id, origin="rutracker", title=request_id)
    s.add(batch)
    await s.flush()
    previous = (await s.execute(select(DownloadItem.id).join(DownloadBatch)
                .where(DownloadBatch.user_id == user.id, DownloadBatch.origin == "rutracker",
                       DownloadBatch.title == request_id).limit(1))).scalar_one_or_none()
    if previous:
        await s.rollback()
        return {"item_id": previous}
    recording = choice["recording"]
    codes = recording.get("isrc") or []
    query = TrackQuery(artist=recording["artist"], title=recording["title"], album=recording["album"],
                       duration_s=round(recording["seconds"]), isrc=codes[0] if len(codes) == 1 else None)
    canonical = f"mb:{recording['catalog_id']}" if recording["source"] == "MusicBrainz" else None
    meta = {"album": recording["album"], "track_no": recording["track"], "disc_no": recording["disc"],
            "track_ref": canonical}
    file_id = hashlib.sha256(f"{choice['infohash']}\0{choice['torrent_path']}".encode()).hexdigest()
    candidate = Candidate(provider="rutracker", provider_id=file_id,
                          artist=query.artist, title=query.title, page_url=choice["release"]["url"],
                          duration_s=query.duration_s, album=query.album,
                          extra={"torrent_path": choice["torrent_path"]})
    item = DownloadItem(batch_id=batch.id, user_id=user.id, provider="rutracker",
                        chosen_candidate_json=candidate.model_dump(mode="json"),
                        query_json={"query": query.model_dump(), "meta": meta,
                                    "rutracker": {**choice, "cue_text": body.cue}})
    s.add(item)
    await s.flush()
    await enqueue(s, JOB_KIND, {"item_id": item.id}, max_attempts=1, priority=-1)
    item_id = item.id
    await s.commit()
    notify()
    return {"item_id": item_id}


async def remembered_releases(s: AsyncSession, user_id: int, artist: str) -> list[dict]:
    verification = func.json_extract(DownloadItem.query_json, "$.rutracker_verification")
    target = normalize_artist(artist).text
    rows = (await s.execute(select(DownloadItem.query_json, DownloadItem.updated_at)
            .where(DownloadItem.user_id == user_id, DownloadItem.provider == "rutracker",
                   DownloadItem.status.in_(("importing", "done")), verification.is_not(None))
            .order_by(DownloadItem.id.desc()).limit(150))).all()
    releases = {}
    recent = datetime.now(UTC).replace(tzinfo=None) - timedelta(days=30)
    for data, updated in rows:
        report = data["rutracker_verification"]
        if report["status"] != "confirmed" or normalize_artist(report.get("recording", {}).get("artist")).text != target:
            continue
        release = report.get("release", {})
        if not {"topic", "title", "url", "seeders"} <= release.keys():
            continue
        if not report.get("payload_bytes") and not release["seeders"]:
            continue
        proven = bool(report.get("payload_bytes")) and updated is not None and updated.replace(tzinfo=None) >= recent
        # The tracker count is informational. A recent verified transfer wins even
        # when the advert reported zero seeds.
        rank = (not proven, report.get("first_byte_ms") or 10**9, -release["seeders"])
        releases.setdefault(release["topic"], (rank, release))
    return [release for _, release in sorted(releases.values(), key=lambda entry: entry[0])[:3]]


@router.post("/preview", response_model=TorrentSourceOut)
async def preview(body: AutomaticIn, user: User = Depends(current_user)):
    options = ensure_available(user, body.codec)
    async with session_scope() as s:
        remembered = await remembered_releases(s, user.id, body.artist) if options.reuse else []
    query, _ = await current_track_metadata(body.reference, TrackQuery(
        artist=body.artist, title=body.title, album=body.album,
        duration_s=round(body.duration_s) if body.duration_s else None))
    result = await lookup("preview", {**body.model_dump(), **query.model_dump(), "remembered": remembered})
    return result["candidate"]


@router.post("/plan")
async def plan_download(body: PlanIn, user: User = Depends(current_user)):
    codec = body.tracks[0].codec
    options = ensure_available(user, codec)
    if any(track.codec != codec for track in body.tracks):
        raise HTTPException(400, "Выберите один формат для загрузки.")
    grouped: dict[str, list[tuple[int, PlanTrack]]] = {}
    for index, track in enumerate(body.tracks):
        key = track.group or f"{normalize_artist(track.artist).text}\0{track.album or ''}"
        grouped.setdefault(key, []).append((index, track))
    planned = []
    summaries = []
    deadline = asyncio.get_running_loop().time() + 210
    for group in grouped.values():
        records = {index: track for index, track in group}
        first = group[0][1]
        async with session_scope() as s:
            remembered = await remembered_releases(s, user.id, first.artist) if options.reuse else []
        try:
            if len(group) == 1:
                remaining = max(0.01, deadline - asyncio.get_running_loop().time())
                query, _ = await current_track_metadata(first.reference, TrackQuery(
                    artist=first.artist, title=first.title, album=first.album, isrc=first.isrc,
                    duration_s=round(first.duration_s) if first.duration_s else None))
                result = await asyncio.wait_for(
                    lookup("preview", {**first.model_dump(), **query.model_dump(), "remembered": remembered}),
                    min(remaining, 75))
                source = result["candidate"]
                picked = [{"id": group[0][0], "candidate": source, "selection": result["selection"]}]
                absent = []
                release = source["release"]
                size = source["size_bytes"]
            else:
                remaining = max(0.01, deadline - asyncio.get_running_loop().time())
                result = await asyncio.wait_for(
                    lookup("release_preview", {"codec": codec, "remembered": remembered,
                                               "tracks": [{**track.model_dump(), "id": index}
                                                          for index, track in group]}), min(remaining, 84))
                picked, absent = result["tracks"], result["missing"]
                entry = result["release"]
                release, size = entry.get("title") if isinstance(entry, dict) else entry, result["size_bytes"]
            selections = [{"track": records[int(row["id"])].model_dump(),
                           "selection": row["selection"], "source": TorrentSourceOut.model_validate(row["candidate"]).model_dump()}
                          for row in picked]
            if selections:
                planned.append({"tracks": selections, "fixed": len(body.tracks) > 1})
            summaries.append({"album": first.album, "release": release, "size_bytes": size,
                              "tracks": [{"title": row["track"]["title"], "source": row["source"]} for row in selections],
                              "missing": absent})
        except (HTTPException, TimeoutError) as error:
            problem = error.detail if isinstance(error, HTTPException) else "RuTracker не успел вернуть состав релиза."
            summaries.append({"album": first.album, "tracks": [], "error": problem,
                              "missing": [{"id": index, "title": track.title} for index, track in group]})
    if not planned:
        return {"groups": summaries, "selection": None}
    key = "torrent-plan:" + secrets.token_hex(24)
    await cache_set(key, {"groups": planned, "title": body.title, "codec": codec}, 900)
    return {"groups": summaries, "selection": signed(user, "plan", {"key": key})}


@router.post("/confirm")
async def confirm_download(body: ReleasesIn, user: User = Depends(current_user),
                           s: AsyncSession = Depends(get_session, scope="function")):
    token = selected(user, "plan", body.selection)
    plan = await cache_get(token["key"])
    if plan is None:
        raise HTTPException(409, "Проверка устарела. Обновите сведения о раздаче.")
    ensure_available(user, plan["codec"])
    ids = []
    any_created = False
    for group in plan["groups"]:
        first = group["tracks"][0]["track"]
        title = first.get("album") if len(plan["groups"]) > 1 else plan["title"]
        batch = DownloadBatch(user_id=user.id, origin="rutracker", title=title or first["title"])
        s.add(batch)
        await s.flush()
        pending = []
        grouped = len(group["tracks"]) > 1
        for row in group["tracks"]:
            item_id, created = await queue_automatic(s, user, batch, AutomaticIn.model_validate(row["track"]),
                selection=row["selection"], candidate=row["source"], grouped=grouped,
                fixed=group["fixed"], plan_key=token["key"])
            ids.append(item_id)
            if created:
                any_created = True
                pending.append(item_id)
        if grouped and pending:
            await enqueue(s, RELEASE_JOB_KIND, {"item_ids": pending}, max_attempts=1, priority=-1)
        if not pending:
            await s.delete(batch)
    if any_created:
        await s.commit()
        notify()
    else:
        await s.rollback()
    if not ids:
        raise HTTPException(409, "В плане нет доступных треков.")
    return {"item_ids": list(dict.fromkeys(ids)), "item_id": ids[0]}


async def queue_automatic(s: AsyncSession, user: User, batch: DownloadBatch, body: AutomaticIn, *,
                          selection=None, candidate=None, grouped=False, fixed=False, plan_key=None) -> tuple[int, bool]:
    artist, title = body.artist.strip(), body.title.strip()
    if not artist or not title:
        raise HTTPException(400, "Нет названия трека или исполнителя.")
    values = [body.reference, artist, title, body.album]
    identity = [*values, body.codec]
    if selection:
        identity.extend((selection["infohash"], selection["torrent_path"]))
    key = hashlib.sha256(json.dumps(identity, ensure_ascii=False).encode()).hexdigest()
    keys = [key]
    if body.codec == "flac" and not selection:
        keys.append(hashlib.sha256(json.dumps(values, ensure_ascii=False).encode()).hexdigest())
    # The caller already acquired the SQLite write lock by inserting the batch.
    previous = await s.execute(
        select(DownloadItem.id, DownloadItem.status, Track.path)
        .join(DownloadBatch).outerjoin(Track, Track.id == DownloadItem.track_id)
        .where(DownloadBatch.user_id == user.id, DownloadBatch.origin == "rutracker",
               or_(DownloadBatch.title.in_(keys),
                   func.json_extract(DownloadItem.query_json, "$.rutracker_key") == key),
               or_(DownloadItem.status.in_((*ACTIVE_STATUSES, "done")),
                   func.json_extract(DownloadItem.query_json, "$.rutracker_plan") == plan_key
                   if plan_key else False))
        .order_by(DownloadItem.id.desc())
    )
    for item_id, status, path in previous:
        if status != "done" or (path and library_abs(path).is_file()):
            return item_id, False
    query = TrackQuery(artist=artist, title=title, album=body.album,
                       duration_s=round(body.duration_s) if body.duration_s else None)
    data = {"query": query.model_dump(), "meta": {"album": body.album, "track_ref": body.reference or None},
            "rutracker_auto": body.model_dump(), "rutracker_key": key, "rutracker_plan": plan_key,
            "rutracker_batch_title": batch.title}
    if selection:
        data.update(rutracker_selection=selection, rutracker_fixed=fixed, rutracker_grouped=grouped,
                    torrent_progress={"phase": "confirmed", "candidate": candidate})
    item = DownloadItem(batch_id=batch.id, user_id=user.id, provider="rutracker", query_json=data)
    s.add(item)
    await s.flush()
    if not grouped:
        await enqueue(s, JOB_KIND, {"item_id": item.id}, max_attempts=1, priority=-1)
    return item.id, True


@router.post("/auto")
async def automatic_download(body: AutomaticIn, user: User = Depends(current_user),
                             s: AsyncSession = Depends(get_session, scope="function")):
    ensure_available(user, body.codec)
    batch = DownloadBatch(user_id=user.id, origin="rutracker", title=body.album or body.title)
    s.add(batch)
    await s.flush()
    item_id, created = await queue_automatic(s, user, batch, body)
    if created:
        await s.commit()
        notify()
    else:
        await s.rollback()
    return {"item_id": item_id}


@router.post("/auto/batch")
async def automatic_batch(body: AutomaticBatchIn, user: User = Depends(current_user),
                          s: AsyncSession = Depends(get_session, scope="function")):
    for codec in {track.codec for track in body.tracks}:
        ensure_available(user, codec)
    batch = DownloadBatch(user_id=user.id, origin="rutracker", title=body.title)
    s.add(batch)
    await s.flush()
    items = [await queue_automatic(s, user, batch, track) for track in body.tracks]
    if any(created for _, created in items):
        await s.commit()
        notify()
    else:
        await s.rollback()
    return {"item_ids": list(dict.fromkeys(item_id for item_id, _ in items))}


async def current_track_metadata(reference: str, query: TrackQuery) -> tuple[TrackQuery, dict]:
    if reference.startswith("dz:") and svc.deezer:
        try:
            track = await asyncio.wait_for(svc.deezer.get_track(reference[3:]), timeout=6)
            if track.ref == reference:
                return query.model_copy(update={"isrc": track.isrc}), meta_from_catalog(track)
        except Exception:
            pass
    return query, {}


async def owned_flac(query: TrackQuery, meta: dict) -> tuple[int, bool] | None:
    async with session_scope() as s:
        tracks = (await s.execute(select(Track).where(
            Track.fingerprint == fingerprint(query.artist, query.title), Track.codec == "flac",
        ).order_by(Track.id.desc()))).scalars()
        for track in tracks:
            if normalize_title(track.title).version != normalize_title(query.title).version:
                continue
            if query.isrc and track.isrc and query.isrc != track.isrc:
                continue
            if meta.get("deezer_track_id") and track.deezer_track_id == meta["deezer_track_id"]:
                matched = True
            else:
                matched = bool(query.duration_s and track.duration_s and abs(query.duration_s - track.duration_s) <= 3
                               and query.album and track.album and query.album.casefold() == track.album.casefold())
            if matched and library_abs(track.path).is_file():
                return track.id, bool(track.nd_song_id)
    return None


def seed_arguments(user_id: int, options: TorrentPreferences) -> dict:
    if not options.seeding:
        return {}
    return {"_seed": {"directory": str(torrent_seeding.seed_dir(user_id)),
                      "database": str(get_settings().db_path), "user_id": user_id}}


@router.post("/release-batches/{batch_id}/retry")
async def retry_release(batch_id: int, user: User = Depends(current_user),
                        s: AsyncSession = Depends(get_session, scope="function")):
    # First acquire the write transaction so two retry clicks cannot enqueue the same items.
    from sqlalchemy import update
    await s.execute(update(DownloadBatch).where(DownloadBatch.id == batch_id, DownloadBatch.user_id == user.id)
                    .values(title=DownloadBatch.title))
    rows = (await s.scalars(select(DownloadItem).where(DownloadItem.batch_id == batch_id,
                            DownloadItem.user_id == user.id, DownloadItem.provider == "rutracker")
                            .order_by(DownloadItem.id))).all()
    if not rows or not all((row.query_json or {}).get("rutracker_fixed") for row in rows):
        raise HTTPException(404, "Подтверждённая раздача релиза не найдена.")
    failed_rows = [row for row in rows if row.status in {"failed", "needs_review"}]
    if not failed_rows:
        return {"queued": 0}
    codec = failed_rows[0].query_json["rutracker_auto"]["codec"]
    ensure_available(user, codec)
    for row in failed_rows:
        row.status, row.error, row.progress = "queued", None, 0
    await enqueue(s, RELEASE_JOB_KIND, {"item_ids": [row.id for row in failed_rows]}, max_attempts=1, priority=-1)
    await s.commit()
    notify()
    return {"queued": len(failed_rows)}


@handler(RELEASE_JOB_KIND)
async def execute_release(job: Job):
    ids = list(dict.fromkeys(int(item_id) for item_id in job.payload_json["item_ids"]))
    async with session_scope() as s:
        rows = (await s.scalars(select(DownloadItem).where(DownloadItem.id.in_(ids)))).all()
        pending = {row.id: row.query_json for row in rows
                   if row.status in {"queued", "searching", "downloading", "tagging"}
                   or (row.status == "importing" and row.track_id is None)}
        if not pending:
            return
        user = await s.get(User, rows[0].user_id)
        if user is None:
            return
        user_id, options = user.id, preferences(user)
    codec = next(iter(pending.values()))["rutracker_auto"]["codec"]
    stage = staging_dir_for("rutracker-release", job.id)

    async def progress(event):
        async with session_scope() as s:
            statuses = dict((await s.execute(select(DownloadItem.id, DownloadItem.status)
                            .where(DownloadItem.id.in_(pending)))).all())
            account = await s.get(User, user_id)
        active = [item_id for item_id in pending if statuses.get(item_id) not in {None, "cancelled"}]
        if not active:
            raise Cancelled
        if not account or not preferences(account).enabled or not getattr(preferences(account), codec):
            for item_id in active:
                await update_torrent_item(item_id, status="cancelled", error=f"Загрузка {codec.upper()} выключена в настройках.")
            raise Cancelled
        if not event:
            return
        event_id = event.get("id")
        for item_id in active:
            if event_id is not None and str(event_id) != str(item_id):
                continue
            data = pending[item_id]
            previous = data.get("torrent_progress") or {}
            telemetry = {**previous, **{k: v for k, v in event.items() if k in TorrentProgressOut.model_fields}}
            telemetry.setdefault("phase", "preparing")
            if telemetry["phase"] == "transfer":
                telemetry.pop("message", None)
                fraction = (telemetry.get("received_bytes") or 0) / max(1, telemetry.get("total_bytes") or 1)
            else:
                fraction = None
            data["torrent_progress"] = telemetry
            await update_torrent_item(item_id, status="downloading" if fraction is not None else "searching",
                              query_json=dict(data), **({"progress": min(fraction, 1)} if fraction is not None else {}))

    try:
        await progress({"phase": "preparing", "message": "Готовим общую раздачу релиза…"})
        state = await access_state()
        if not state["available"]:
            raise LookupFailed(state.get("message") or WAIT_DEFAULT, unavailable=True)
        result = await run_worker("release_download",
                                  {"codec": codec, **seed_arguments(user_id, options),
                                   "tracks": [{"id": item_id, "selection": data["rutracker_selection"]}
                                              for item_id, data in pending.items()]}, stage, progress)
        finished = {int(row["id"]): row for row in result["tracks"]}
        for item_id in pending:
            row = finished.get(item_id, {"error": "Загрузчик не вернул файл трека."})
            if row.get("error"):
                await update_torrent_item(item_id, status="needs_review", error=row["error"][:500])
            else:
                try:
                    await execute(job, item_id=item_id, result=row, shared_stage=stage)
                except Exception:
                    log.exception("RuTracker release import failed for item %s", item_id)
                    await mark_failed(item_id, "Импорт выбранного трека завершился ошибкой.")
    except Cancelled:
        return
    except LookupFailed as exc:
        for item_id, data in pending.items():
            if exc.unavailable:
                await park_download(item_id, exc, data={**data, "rutracker_grouped": True})
            else:
                await update_torrent_item(item_id, status="needs_review", error=str(exc)[:500])
    finally:
        cleanup_dir(stage)


async def park_download(item_id: int, exc: LookupFailed, *, data: dict) -> None:
    telemetry = {**data.get("torrent_progress", {}), "phase": WAITING}
    for field in ("download_rate", "upload_rate"):
        telemetry.pop(field, None)
    await update_torrent_item(item_id, status=WAITING, error=str(exc)[:500], progress=0,
                              query_json={**data, "torrent_progress": telemetry})
    access_changed.set()


@handler(JOB_KIND)
async def execute(job: Job, *, item_id=None, result=None, shared_stage=None):
    item_id = item_id or int(job.payload_json["item_id"])
    async with session_scope() as s:
        item = await s.get(DownloadItem, item_id)
        if item is None or item.status in {"done", "cancelled", WAITING} or (
            item.status == "importing" and item.track_id is not None
        ):
            return
        data, user_id = item.query_json, item.user_id
        user = await s.get(User, user_id)
        if user is None:
            return
        options = preferences(user)
        candidate = Candidate(**item.chosen_candidate_json) if item.chosen_candidate_json else None
    codec = (data.get("rutracker_auto") or {}).get("codec", "flac")
    if not options.enabled or not getattr(options, codec):
        await update_torrent_item(item_id, status="cancelled", error=f"Загрузка {codec.upper()} выключена в настройках.")
        return
    stage = shared_stage or staging_dir_for("rutracker", item_id)
    seeding_args = seed_arguments(user_id, options)
    previous = data.get("torrent_progress") or {}
    telemetry = {"phase": "preparing", "message": "Готовим загрузку RuTracker…"}
    if previous.get("candidate"):
        telemetry["candidate"] = previous["candidate"]
    if result is not None:
        telemetry.update(previous)
    if result is None:
        if not await update_torrent_item(item_id, status="searching", progress=0, error=None,
                                         query_json={**data, "torrent_progress": telemetry}):
            return

    async def progress(event):
        async with session_scope() as s:
            current = await s.get(DownloadItem, item_id)
            if current is None or current.status == "cancelled":
                raise Cancelled
            account = await s.get(User, user_id)
            active_options = preferences(account) if account else None
        if active_options is None or not active_options.enabled or not getattr(active_options, codec):
            await update_torrent_item(item_id, status="cancelled", error=f"Загрузка {codec.upper()} выключена в настройках.")
            raise Cancelled
        if not event:
            return
        phase = event.get("phase")
        attempts = telemetry.get("attempts", [])
        if phase == "connecting" and event.get("candidate"):
            telemetry.clear()
        if phase == "attempt_failed":
            release = (event.get("candidate") or {}).get("release")
            detail = event.get("message", "Раздача недоступна.")
            attempts = [*attempts, f"{release}: {detail}" if release else detail][-8:]
            event = {**event, "message": f"Проверяем запасные раздачи · {detail}"}
        if phase == "transfer":
            telemetry.pop("message", None)
        if phase is None and event.get("message"):
            phase = "checking" if telemetry.get("received_bytes") else "preparing"
        fields = TorrentProgressOut.model_fields
        telemetry.update({k: v for k, v in event.items() if k in fields and k not in {"phase", "attempts"}})
        if attempts or event.get("attempts"):
            telemetry["attempts"] = attempts or event["attempts"]
        telemetry["phase"] = phase or telemetry["phase"]
        # Keep old workers compatible during rolling restart.
        fraction = event.get("progress")
        if phase == "transfer" and event.get("total_bytes"):
            fraction = event["received_bytes"] / event["total_bytes"]
        state = "downloading" if phase in {"transfer", "connecting", "checking"} or fraction is not None else "searching"
        await update_torrent_item(item_id, status=state, progress=fraction if fraction is not None else (0 if phase == "connecting" else current.progress),
                          query_json={**data, "torrent_progress": dict(telemetry)})

    try:
        query = TrackQuery(**data["query"])
        auto = data.get("rutracker_auto")
        selection = data.get("rutracker_selection")
        if auto:
            query, extra = await current_track_metadata(auto["reference"], query)
            data["meta"] = {**data["meta"], **extra}
        if result is None and auto and not selection and codec == "flac" and (
            own := await owned_flac(query, data["meta"])
        ):
            await progress(None)
            track_id, linked = own
            updated = await update_torrent_item(item_id, status="done" if linked else "importing", progress=1,
                                                track_id=track_id, warnings=["FLAC уже есть в библиотеке"])
            if updated:
                await after_import(user_id, linked)
            return
        if result is None:
            state = await access_state()
            if not state["available"]:
                raise LookupFailed(state.get("message") or WAIT_DEFAULT, unavailable=True)
            await progress(None)
        if result is None and auto:
            async with session_scope() as s:
                remembered = await remembered_releases(s, user_id, query.artist) if options.reuse else []
            result = await run_worker("automatic", {**auto, **query.model_dump(), "remembered": remembered,
                                                    "selection": selection,
                                                    "fallback": options.fallback and not selection,
                                                    **seeding_args}, stage, progress)
        elif result is None:
            result = await run_worker("download", {**data["rutracker"], **seeding_args}, stage, progress)
        await progress(None)
        report = result["report"]
        if telemetry.get("candidate"):
            audio = report.get("audio", {})
            telemetry["candidate"] = {**telemetry["candidate"],
                                      **{k: audio[k] for k in ("bits", "sample_rate_hz") if k in audio}}
        telemetry.update(phase="verified", message=None, download_rate=None, upload_rate=None)
        data = {**data, "torrent_progress": telemetry}
        if report["status"] != "confirmed":
            await update_torrent_item(item_id, query_json={**data, "rutracker_verification": report},
                              status="needs_review", error=" · ".join(report["checks"]))
            return
        path = await asyncio.to_thread(Path(result["file"]).resolve, strict=True)
        if not path.is_relative_to(stage.resolve()) or path.suffix.casefold() != f".{codec}":
            raise LookupFailed("Результат RuTracker вне рабочей папки загрузки.")
        if auto:
            recording = report["recording"]
            query = query.model_copy(update={"duration_s": query.duration_s or round(recording["seconds"]),
                                             "isrc": query.isrc or next(iter(recording.get("isrc") or []), None)})
            data["query"] = query.model_dump()
            data["meta"] = {"album": recording["album"], "track_no": recording["track"],
                            "disc_no": recording["disc"],
                            **{key: value for key, value in data["meta"].items() if value is not None}}
            if selection:
                data["meta"].update(album=recording["album"], track_no=recording["track"], disc_no=recording["disc"])
            candidate = Candidate(provider="rutracker", provider_id=report["sha256"],
                                  artist=query.artist, title=query.title, page_url=report["release"]["url"],
                                  duration_s=query.duration_s, album=query.album,
                                  extra={"torrent_path": report["torrent_path"]})
        if candidate is None:
            raise LookupFailed(f"Не найден источник подтверждённого {codec.upper()}.")
        await update_torrent_item(item_id, query_json={**data, "rutracker_verification": report},
                          chosen_candidate_json=candidate.model_dump(mode="json"))
        cfg = get_settings().cfg
        checked = await probe.postcheck(path, query.duration_s, cfg.matching.duration_tolerance_s,
                                        cfg.postcheck.silence_warn_s)
        if not checked.ok or not checked.info or checked.info.codec != codec:
            await update_torrent_item(item_id, status="needs_review", error=checked.reason or "Формат файла не совпал.")
            return
        await progress(None)
        await import_downloaded(item_id, user_id, query, data["meta"], candidate, path, checked, False,
                                warning="RuTracker · " + " · ".join(report["checks"]))
    except Cancelled:
        return
    except LookupFailed as exc:
        if exc.unavailable:
            await park_download(item_id, exc, data={**data, "torrent_progress": telemetry})
        else:
            await update_torrent_item(item_id, status="needs_review", error=str(exc)[:500])
    finally:
        if shared_stage is None:
            cleanup_dir(stage)


async def mark_failed(item_id: int, reason: str):
    async with session_scope() as s:
        item = await s.get(DownloadItem, item_id)
        if item is None or item.status in {"done", "cancelled", "needs_review"}:
            return
        if item.status == "importing" and item.track_id is not None:
            return
    await update_torrent_item(item_id, status="failed", error=reason)


@on_final_failure(RELEASE_JOB_KIND)
async def release_failed(job: Job, _error: Exception):
    for item_id in job.payload_json["item_ids"]:
        await mark_failed(int(item_id), "Операция RuTracker завершилась ошибкой.")


@on_final_failure(JOB_KIND)
async def failed(job: Job, _error: Exception):
    await mark_failed(int(job.payload_json["item_id"]), "Операция RuTracker завершилась ошибкой.")
