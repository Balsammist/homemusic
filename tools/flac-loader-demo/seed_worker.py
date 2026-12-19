"""Retain verified torrent pieces and upload them through the guarded direct route."""

import fcntl
import json
import os
from pathlib import Path
import shutil
import signal
import sqlite3
import sys
import tempfile
import threading
import time

from rutracker import Candidate, Release, Recording, audit, cleanup_log
from torrent_transport import DirectRoute, TransferStopped, add, members, torrent_library, torrent_session

MAX_BYTES = 4 * 1024**3
MAX_ARCHIVES = 8
UPLOAD_LIMIT = 256 * 1024


def retain(folder, root, candidate, sidecar, *, max_bytes=MAX_BYTES):
    lt = torrent_library()
    infohash = str(candidate.info.info_hashes().get_best())
    # The .torrent can contain the tracker's private announce URL.
    folder.mkdir(mode=0o700, parents=True, exist_ok=True)
    lock = folder / ".lock"
    descriptor = os.open(lock, os.O_CREAT | os.O_WRONLY, 0o600)
    with os.fdopen(descriptor, "w") as guard:
        fcntl.flock(guard, fcntl.LOCK_EX)
        entries = [path for path in folder.glob("*/manifest.json") if not path.parent.name.startswith(".")]
        target = folder / infohash
        selected = {candidate.member.index: candidate.member}
        if sidecar is not None:
            selected[sidecar.index] = sidecar
        # A previously retained album can gain files when another track completes.
        old = json.loads((target / "manifest.json").read_text()) if target.is_dir() else None
        before = set(old["indices"]) if old else set()
        if before.issuperset(selected):
            return True
        if not old and len(entries) >= MAX_ARCHIVES:
            return False
        stored = sum(file.stat().st_size for manifest in entries for file in (manifest.parent / "data").rglob("*")
                     if file.is_file())
        files = [root / member.path for index, member in selected.items() if index not in before]
        extra = sorted(root.glob(".*.parts")) if not old else []
        if stored + sum(file.stat().st_size for file in files + extra) > max_bytes:
            return False
        torrent = lt.bencode(lt.create_torrent(candidate.info).generate())
        restored = lt.torrent_info(torrent)
        if str(restored.info_hashes().get_best()) != infohash:
            return False
        if not old:
            with tempfile.TemporaryDirectory(prefix=".seed-", dir=folder) as directory:
                build = Path(directory) / infohash
                (build / "data").mkdir(parents=True)
                for file in files + extra:
                    retain_file(file, build / "data" / file.relative_to(root))
                (build / "release.torrent").write_bytes(torrent)
                publish_manifest(build, set(selected), candidate)
                build.rename(target)
                for path in [target, *target.rglob("*")]:
                    audit("CREATE", path, "Оригинальные куски раздачи для отдачи")
        else:
            for file in files:
                dest = target / "data" / file.relative_to(root)
                retain_file(file, dest)
                audit("CREATE", dest, "Добавлен проверенный файл к раздаче")
            publish_manifest(target, before | selected.keys(), candidate)
            audit("MODIFY", target / "manifest.json", "Обновлены файлы раздачи для отдачи")
    return True


def retain_file(source, dest):
    dest.parent.mkdir(parents=True, exist_ok=True)
    if dest.exists():
        return
    try:
        os.link(source, dest)
    except OSError:
        shutil.copyfile(source, dest)


def publish_manifest(folder, indices, candidate):
    pending = folder / ".manifest.json"
    pending.write_text(json.dumps({"indices": sorted(indices), "title": candidate.release.title,
                                  "source": candidate.release.url}, ensure_ascii=False))
    pending.replace(folder / "manifest.json")


def settings(database, account):
    if not database:
        return {}
    uri = Path(database).resolve().as_uri() + "?mode=ro"
    try:
        with sqlite3.connect(uri, uri=True, timeout=2) as connection:
            row = connection.execute("SELECT torrent_preferences FROM users WHERE id=?", (account,)).fetchone()
        return json.loads(row[0]) if row and row[0] else {"enabled": False}
    except (OSError, sqlite3.Error, ValueError):
        return {"enabled": False}


def saved_count(target):
    try:
        return max(0, int((target / "uploaded").read_text()))
    except (OSError, ValueError):
        return 0


def store_count(target, value):
    if not target.is_dir() or value <= saved_count(target):
        return
    scratch = target / ".uploaded"
    scratch.write_text(str(value))
    scratch.replace(target / "uploaded")
    audit("MODIFY", target / "uploaded", "Суммарные байты отдачи")


def archive_size(target):
    return sum(file.stat().st_size for file in (target / "data").rglob("*") if file.is_file())


def seed(folder, route, cancel, emit, connect=None, preferences=lambda: {}):
    with torrent_session(route) as (lt, session):
        session.apply_settings({"unchoke_slots_limit": 4})
        active = {}
        last_upload_limit = None
        last_save = time.monotonic()
        try:
            while not cancel.is_set():
                route.monitor(session)
                options = preferences()
                if not options.get("enabled", True) or not options.get("seeding", True):
                    break
                upload_limit = int(options.get("seed_upload_kib", UPLOAD_LIMIT // 1024)) * 1024
                if upload_limit != last_upload_limit:
                    session.apply_settings({"upload_rate_limit": upload_limit})
                    last_upload_limit = upload_limit
                paused = set(options.get("paused_seeds", []))
                session.pop_alerts()
                archive_files = {file.parent: file for file in folder.glob("*/manifest.json")
                                 if not file.parent.name.startswith(".")}
                for target in list(active.keys() - archive_files.keys()):
                    session.remove_torrent(active.pop(target)[0])
                for target, manifest in archive_files.items():
                    try:
                        record = json.loads(manifest.read_text())
                        indices = tuple(record["indices"])
                        if target in active and active[target][1] == indices:
                            continue
                        info = lt.torrent_info((target / "release.torrent").read_bytes())
                        available = {member.index for member in members(info)}
                        if not set(indices) <= available or str(info.info_hashes().get_best()) != target.name:
                            continue
                        params = lt.add_torrent_params()
                        params.ti = info
                        params.flags |= lt.torrent_flags.upload_mode
                        params.file_priorities = [4 if index in indices else 0 for index in range(info.num_files())]
                        if previous := active.pop(target, None):
                            store_count(target, previous[3] + previous[0].status().total_payload_upload)
                            session.remove_torrent(previous[0])
                        handle = add(lt, session, params, target / "data")
                        handle.set_max_uploads(4)
                        if target.name not in paused:
                            handle.resume()
                        if connect:
                            connect(handle)
                        active[target] = (handle, indices, record, saved_count(target), archive_size(target))
                    except (ValueError, KeyError, OSError, RuntimeError):
                        continue
                entries = []
                clock = time.monotonic()
                save = clock - last_save >= 10
                for target, (handle, _, record, before, size) in active.items():
                    status = handle.status()
                    is_paused = target.name in paused
                    if bool(status.flags & lt.torrent_flags.paused) != is_paused:
                        handle.pause() if is_paused else handle.resume()
                    total = before + status.total_payload_upload
                    if save:
                        store_count(target, total)
                    entries.append({"id": target.name, "release": record["title"], "source": record["source"],
                                    "peers": status.num_peers, "upload_rate": status.upload_payload_rate,
                                    "uploaded_bytes": total, "size_bytes": size, "ready": status.is_finished,
                                    "paused": is_paused,
                                    "error": "Сохранённые блоки недоступны" if status.errc.value() else None})
                if save:
                    last_save = clock
                emit(torrents=entries)
                cancel.wait(2)
        finally:
            session.pause()
            for target, (handle, _, _, before, _) in active.items():
                store_count(target, before + handle.status().total_payload_upload)

def restore(job, request, retain_callback):
    """Reuse only an unchanged original with independently verified BitTorrent pieces."""
    import hashlib

    source = Path(request["file"])
    release = Release(**request["release"])
    recording = Recording(**request["recording"])
    job.ensure_output()
    info = job.release_info(release, timeout=30)
    infohash = str(info.info_hashes().get_best())
    if request.get("infohash") and request["infohash"] != infohash:
        raise ValueError("Раздача обновилась.")
    member = next((entry for entry in members(info) if entry.path == request["torrent_path"]), None)
    if member is None or member.size != source.stat().st_size:
        raise ValueError("Файл в медиатеке отличается от оригинала по размеру.")
    candidate = Candidate(release, recording, member, info, "release_tracklist")
    with tempfile.TemporaryDirectory(prefix=".legacy-seed-", dir=job.output) as directory:
        root = Path(directory)
        audit("CREATE", root, "Проверка старого файла перед отдачей")
        try:
            copy = root / member.path
            copy.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(source, copy)
            with copy.open("rb") as handle:
                if hashlib.file_digest(handle, "sha256").hexdigest() != request["sha256"]:
                    raise ValueError("Файл в медиатеке изменился после импорта.")
                if not request.get("infohash") and not verify_whole_pieces(handle, info, member):
                    raise ValueError("Не удалось сверить целые блоки старой раздачи.")
            return retain_callback(root, candidate, None)
        finally:
            cleanup_log(root)


def verify_whole_pieces(handle, info, member):
    import hashlib

    length = info.piece_length()
    start = (member.offset + length - 1) // length
    end = (member.offset + member.size) // length
    if start >= end:
        return False
    handle.seek(start * length - member.offset)
    for index in range(start, end):
        expected = info.hash_for_piece(index)
        if isinstance(expected, str):
            expected = bytes.fromhex(expected)
        if hashlib.sha1(handle.read(length), usedforsecurity=False).digest() != bytes(expected):
            return False
    return True


def main():
    cancel = threading.Event()
    signal.signal(signal.SIGTERM, lambda *_: cancel.set())
    try:
        seed(Path(sys.argv[1]), DirectRoute(os.environ.get("HOMEMUSIC_TORRENT_INTERFACE", "wlan0")), cancel,
             lambda **event: print(json.dumps(event, ensure_ascii=False), flush=True),
             preferences=lambda: settings(*sys.argv[2:4]) if len(sys.argv) >= 4 else {})
    except TransferStopped as error:
        print(json.dumps({"error": str(error)}, ensure_ascii=False), flush=True)


if __name__ == "__main__":
    main()
