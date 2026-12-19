"""Supervise the direct BitTorrent uploader outside the Hub Python environment."""

from __future__ import annotations

import asyncio
import json
import fcntl
import os
import re
import shutil
import uuid
from pathlib import Path

from sqlalchemy import select

from app.config import get_settings
from app.db import session_scope
from app.models import User

states: dict[int, dict] = {}
running: dict[int, asyncio.Task] = {}
maintenance: set[int] = set()


def seed_dir(user_id: int) -> Path:
    return get_settings().data_dir / "torrent-seed" / str(user_id)


def archives(user_id: int) -> list[dict]:
    result = []
    for manifest in seed_dir(user_id).glob("*/manifest.json"):
        target = manifest.parent
        if not valid_id(target.name) or target.is_symlink():
            continue
        try:
            info = json.loads(manifest.read_text())
            size = sum(path.stat().st_size for path in (target / "data").rglob("*") if path.is_file())
            uploaded = target / "uploaded"
            result.append({"id": target.name, "release": info["title"], "source": info["source"],
                           "size_bytes": size, "uploaded_bytes": int(uploaded.read_text()) if uploaded.is_file() else 0})
        except (OSError, ValueError, KeyError):
            continue
    return result


def valid_id(value: str) -> bool:
    return bool(re.fullmatch(r"[a-f0-9]{40}|[a-f0-9]{64}", value))


def remove_archive(user_id: int, infohash: str) -> bool:
    folder = seed_dir(user_id)
    if not valid_id(infohash) or not folder.is_dir():
        return False
    target = folder / infohash
    with os.fdopen(os.open(folder / ".lock", os.O_CREAT | os.O_WRONLY, 0o600), "w") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        if target.is_symlink() or not (target / "manifest.json").is_file():
            return False
        trash = folder / (".delete-" + uuid.uuid4().hex)
        target.rename(trash)
        shutil.rmtree(trash)
    return True


async def forget_archive(user_id: int, infohash: str) -> bool:
    maintenance.add(user_id)
    try:
        await stop(user_id)
        return await asyncio.to_thread(remove_archive, user_id, infohash)
    finally:
        maintenance.discard(user_id)


async def stop(user_id: int):
    task = running.pop(user_id, None)
    if task:
        task.cancel()
        await asyncio.gather(task, return_exceptions=True)
    states.pop(user_id, None)


async def supervise(user_id: int, worker: Path):
    while True:
        process = None
        try:
            process = await asyncio.create_subprocess_exec(
                str(get_settings().rutracker_python), "-B", str(worker), str(seed_dir(user_id)),
                str(get_settings().db_path), str(user_id),
                stdout=asyncio.subprocess.PIPE, stderr=asyncio.subprocess.DEVNULL,
            )
            while line := await asyncio.wait_for(process.stdout.readline(), 30):
                event = json.loads(line)
                states[user_id] = {"torrents": [], **event}
        except (OSError, ValueError, TimeoutError):
            states[user_id] = {"torrents": [], "error": "Состояние отдачи недоступно."}
        finally:
            if process and process.returncode is None:
                try:
                    process.terminate()
                    await asyncio.wait_for(process.wait(), 4)
                except ProcessLookupError:
                    pass
                except TimeoutError:
                    process.kill()
                    await process.wait()
        await asyncio.sleep(30)


async def loop():
    try:
        while True:
            worker = get_settings().rutracker_worker
            active = set()
            if worker and (script := worker.with_name("seed_worker.py")).is_file():
                async with session_scope() as s:
                    ids = (await s.scalars(select(User.id).where(
                        User.torrent_preferences["seeding"].as_boolean().is_(True),
                        User.torrent_preferences["enabled"].as_boolean().is_(True)))).all()
                active = {user_id for user_id in ids if any(seed_dir(user_id).glob("*/manifest.json"))}
                for user_id in active - running.keys() - maintenance:
                    running[user_id] = asyncio.create_task(supervise(user_id, script))
            for user_id in list(running.keys() - active):
                await stop(user_id)
            await asyncio.sleep(4)
    finally:
        await asyncio.gather(*(stop(user_id) for user_id in list(running)))
