"""JSON-line bridge for Hub's Python environment, which lacks the libtorrent binding."""

from dataclasses import asdict
from contextlib import nullcontext
from functools import partial
import json
import math
import re
from pathlib import Path
import shutil
import signal
import sqlite3
import sys
import tempfile

from rutracker import (FlacSearch, Query, Recording, Release, TrackerLoginRequired, TrackerUnavailable, album_title, audit, automatic,
                       candidate_sidecar, cleanup_log, contains, cue_image_tracks, disc_rip_position,
                       identity_receipt, matching_cue, norm, read_cue, release_candidates, title_parts,
                       version_detail)
from torrent_transport import (MAX_AUDIO_BYTES, TransferStopped, boundary_bytes, fetch, fetch_files,
                               selected_files, torrent_library)


MAX_RELEASE_TRACKS = 300
MAX_CUE_PREVIEW_BOUNDARY = 2 * 1024 ** 2
MAX_CUE_PREVIEW_SWARMS = 2
STOP_ROUTE_RESULTS = {"changed", "cancelled", "wrong_or_unknown_country",
                      "unavailable", "probe_failed", "socket_unavailable"}


def emit(**event):
    print(json.dumps(event, ensure_ascii=False), flush=True)


def rule(candidate):
    value = identity_receipt(candidate)
    value["size"] = candidate.member.size
    return value


def selection(candidate):
    return {**rule(candidate), "codec": Path(candidate.member.path).suffix[1:].casefold()}


def status(message, **details):
    # Structured transport events describe byte progress, including when it stalls.
    if message.startswith("Загрузка "):
        return
    phase = ("connecting" if "маршрут" in message else "checking" if
             message.startswith(("Проверяем FLAC", "Проверяем MP3", "Сверяем")) else "preparing")
    emit(event="progress", phase=phase, message=message, **details)


def candidate_details(choice, *, cue_verified=False):
    declared = re.search(r"(?<!\d)(16|24|32)\s*(?:bit|бит)?\s*[/x×-]\s*(44[.,]1|48|88[.,]2|96|176[.,]4|192)"
                         r"(?!\d)", choice.member.path + " " + choice.release.title, re.IGNORECASE)
    sidecar = candidate_sidecar(choice)
    return {"source": choice.release.url, "release": choice.release.title,
            "size_bytes": choice.member.size + (sidecar.size if sidecar else 0),
            "audio_size_bytes": choice.member.size, "reported_seeds": choice.release.seeders,
            "cue_image": choice.cue, "format": Path(choice.member.path).suffix[1:].upper(),
            "cue_verified": cue_verified if choice.cue else None,
            "torrent_path": choice.member.path, "infohash": torrent_hash(choice.info),
            "declared_bits": int(declared[1]) if declared else None,
            "declared_sample_rate_hz": round(float(declared[2].replace(",", ".")) * 1000) if declared else None}


def transfer_progress(**stats):
    emit(event="progress", phase="transfer", **stats)


def download_choice(job, choice, *, transfer=fetch, cue_text=None, retain=None):
    emit(event="progress", phase="connecting", message="Проверяем прямой маршрут BitTorrent…",
         candidate=candidate_details(choice))
    options = {"retain": retain} if retain else {}
    return job.get(choice, status, cue_text=cue_text, transfer=transfer, telemetry=transfer_progress, **options)


def normalized_isrc(value):
    return re.sub(r"[^A-Z0-9]", "", (value or "").upper())


def recordings(job, body):
    title, versions = title_parts(body["title"])
    query = Query(title, body["artist"], tuple(sorted(versions)), version_detail(body["title"]))
    album, seconds, isrc = body.get("album"), body.get("duration_s"), normalized_isrc(body.get("isrc"))
    try:
        rows = job.catalog.lookup(query)
    except ValueError:
        rows = []
    def verified_isrc(row):
        return isrc and any(isrc == normalized_isrc(value) for value in row.isrc)

    rows = [row for row in rows if set(row.version) - {"studio"} == versions - {"studio"}
            and (not seconds or abs(row.seconds - seconds) <= 3) and (not isrc or not row.isrc or verified_isrc(row))]
    rows.sort(key=lambda row: (not verified_isrc(row),
                               bool(album and norm(album) != norm(row.album)),
                               abs(row.seconds - (seconds or row.seconds))))
    if album and seconds and not any(norm(row.album) == norm(album) for row in rows):
        rows.insert(0, Recording(body["title"], body["artist"], album, query.version, seconds,
                                 "HomeMusic", body.get("reference") or "", isrc=(isrc,) if isrc else ()))
    return rows


def codec_for(body):
    codec = body.get("codec", "flac")
    if codec not in {"flac", "mp3"}:
        raise ValueError("Формат RuTracker не поддерживается.")
    return codec


def torrent_hash(info):
    return str(info.info_hashes().get_best())


def load_choice(release, info, pending, selected, codec, *, bind_cue_path=True):
    if torrent_hash(info) != selected["infohash"]:
        raise ValueError("Раздача обновилась. Повторите поиск файла.")
    matches = [item for item in release_candidates(info, release, pending, codec)
               if item.member.path == selected["torrent_path"] and item.member.size == selected["size"]
               and item.cue == selected["cue_image"]
               and (not bind_cue_path or item.cue_path == selected.get("cue_path"))]
    if len(matches) != 1 or not 0 < matches[0].member.size <= MAX_AUDIO_BYTES:
        raise ValueError("Выбранный файл изменился. Повторите поиск.")
    return matches[0]


def validate_recording(pending, track):
    name, versions = title_parts(track["title"])
    expected, _ = title_parts(pending.title)
    detail = version_detail(track["title"])
    seconds = track.get("duration_s")
    isrc = normalized_isrc(track.get("isrc"))
    if (norm(pending.artist) != norm(track["artist"]) or norm(name) != norm(expected)
            or versions - {"studio"} != set(pending.version) - {"studio"}
            or (detail and not contains(f"{pending.title} {pending.album} {pending.note}", detail))
            or (isrc and pending.isrc and not any(isrc == normalized_isrc(value) for value in pending.isrc))
            or not math.isfinite(pending.seconds) or pending.seconds <= 0
            or (seconds and abs(seconds - pending.seconds) > 3)):
        raise ValueError("Подтверждённый выбор относится к другой записи. Повторите поиск.")


def candidate_order(choice, remembered_order):
    confidence = (choice.cue, choice.basis != "release_tracklist", choice.cue and not choice.cue_path)
    availability = (choice.release.seeders <= 0, -choice.release.seeders, choice.member.size)
    if remembered_order:
        priority = remembered_order.get(choice.release.topic, len(remembered_order))
        return (*confidence, priority, *availability)
    return (availability[0], *confidence, *availability[1:])


def discover(job, row, remembered, *, search=True, codec="flac"):
    available = job.find_releases(row, status, exhaustive=True, remembered=remembered, search=search, codec=codec)
    remembered_order = {item.topic: rank for rank, item in enumerate(remembered)}
    return sorted((choice for choice in available if 0 < choice.member.size <= MAX_AUDIO_BYTES),
                  key=lambda choice: candidate_order(choice, remembered_order))


def preview(job, body, *, transfer=fetch_files):
    codec = codec_for(body)
    remembered = [Release(**values) for values in body.get("remembered", [])]
    failures = []
    sheets = {}
    cue_attempts = 0
    for row in recordings(job, body)[:3]:
        for search in ([False, True] if remembered else [True]):
            try:
                choices = discover(job, row, remembered if not search else [], search=search, codec=codec)
            except TrackerUnavailable:
                raise
            except ValueError as error:
                if job.cancel.is_set():
                    raise
                if search:
                    failures.append(str(error))
                continue
            for chosen in choices:
                if chosen.cue and cue_attempts < MAX_CUE_PREVIEW_SWARMS:
                    cue_attempts += inspect_cue_sidecars(job, [chosen], sheets, transfer)
                verified = cue_state(chosen, sheets)
                if verified is False:
                    continue
                selected = selection(chosen)
                return {"candidate": {**candidate_details(chosen, cue_verified=verified is True), "selection": selected},
                        "selection": selected}
    raise ValueError(failures[0] if failures else f"Подходящая {codec.upper()}-раздача не найдена.")


def release_tracks(body):
    tracks = body.get("tracks", [])
    if (not isinstance(tracks, list) or not 1 <= len(tracks) <= MAX_RELEASE_TRACKS
            or any(not isinstance(track, dict) or type(track.get("id")) not in (str, int)
                   or track["id"] == "" for track in tracks)):
        raise ValueError("Передайте список треков одного релиза.")
    if len({track["id"] for track in tracks}) != len(tracks):
        raise ValueError("Трек повторяется в списке релиза.")
    return tracks


def release_recording(track):
    duration = track.get("duration_s")
    if (not track.get("artist") or not track.get("album") or not track.get("title")
            or not isinstance(duration, (int, float)) or not math.isfinite(duration) or duration <= 0):
        return None
    _, versions = title_parts(track["title"])
    return Recording(track["title"], track["artist"], track["album"], tuple(sorted(versions)), duration,
                     "HomeMusic", track.get("reference") or str(track["id"]),
                     isrc=(track["isrc"],) if track.get("isrc") else (),
                     disc=track.get("disc"), track=track.get("track"))


def cue_state(choice, sheets):
    text = sheets.get((torrent_hash(choice.info), choice.cue_path)) if choice.cue_path else None
    if not text:
        return None
    try:
        cue_image_tracks(text, choice.member.path)
    except ValueError:
        # A mismatched or damaged external sheet may accompany a valid
        # embedded CUE. Leave the image provisional until it can be checked.
        return None
    try:
        matching_cue(text, choice)
    except ValueError:
        return False
    return True


def inspect_cue_sidecars(job, choices, sheets, transfer):
    info = choices[0].info
    infohash = torrent_hash(info)
    sidecars = {}
    for choice in choices:
        if choice.cue_path and (infohash, choice.cue_path) not in sheets:
            sheets[infohash, choice.cue_path] = None
            member = candidate_sidecar(choice)
            if member:
                sidecars[member] = None
    if not sidecars:
        return 0
    size = sum(member.size for member in sidecars)
    if boundary_bytes(info, sidecars, size) > MAX_CUE_PREVIEW_BOUNDARY:
        return 0
    status("Проверяем список треков CUE…")
    with tempfile.TemporaryDirectory(prefix=".cue-preview-", dir=job.output) as directory:
        root = Path(directory)
        audit("CREATE", root, "Временные CUE без приоритета аудиофайлов")
        try:
            transfer(info, sidecars, root, job.route(), job.cancel, timeout=7, idle_timeout=6)
            for member in sidecars:
                try:
                    sheets[infohash, member.path] = read_cue(root / member.path)
                except (ValueError, OSError):
                    continue
        except TransferStopped as error:
            if job.cancel.is_set() or error.details.get("result") == "changed":
                raise
        except (ValueError, OSError, RuntimeError):
            pass
        finally:
            cleanup_log(root)
    return 1


def release_choices(choices, tracks, rows, sheets, remembered_order):
    # Index by torrent and recording before ranking coverage. Keeping topic
    # with the hash binds the result to the same RuTracker release as well.
    by_release = {}
    for choice in choices:
        if choice.basis == "file_title_and_artist" or not 0 < choice.member.size <= MAX_AUDIO_BYTES:
            continue
        if cue_state(choice, sheets) is False:
            continue
        key = (choice.release.topic, torrent_hash(choice.info))
        by_release.setdefault(key, {}).setdefault(choice.recording, []).append(choice)

    plans = []
    for indexed in by_release.values():
        chosen = []
        used_files = {}
        for track, row in zip(tracks, rows):
            matches = indexed.get(row, ())
            if not matches:
                continue
            position = (row.disc, row.track)
            ranked = sorted(matches, key=lambda item: (
                item.cue, disc_rip_position(item.member.path) != position if all(position) else False))
            top = ranked[0]
            if len(ranked) > 1:
                # If title, edition and available disc position do not
                # distinguish two paths, leave this track unresolved.
                other = ranked[1]
                if top.cue == other.cue and (
                    not all(position) or disc_rip_position(top.member.path) != position
                    or disc_rip_position(other.member.path) == position
                ):
                    continue
            if top.member in used_files and (not top.cue or not used_files[top.member]):
                continue
            used_files[top.member] = top.cue
            chosen.append((track["id"], top))
        if chosen:
            companions = {choice.member: candidate_sidecar(choice) for _, choice in chosen}
            first = chosen[0][1]
            size = sum(member.size for member in selected_files(first.info, companions))
            coverage = -len(chosen)
            cue_count = sum(choice.cue for _, choice in chosen)
            availability = (first.release.seeders <= 0, -first.release.seeders, size, first.release.topic)
            if remembered_order:
                rank = (coverage, cue_count, remembered_order.get(first.release.topic, len(remembered_order)),
                        *availability)
            else:
                rank = (coverage, availability[0], cue_count, *availability[1:])
            plans.append((rank, chosen, size))
    if plans:
        _, chosen, size = min(plans, key=lambda plan: plan[0])
        return chosen, size
    return [], 0


def release_preview(job, body, *, transfer=fetch_files):
    codec = codec_for(body)
    tracks = release_tracks(body)
    rows = [release_recording(track) for track in tracks]
    valid = tuple(dict.fromkeys(row for row in rows if row is not None))
    chosen, size = [], 0
    sheets = {}
    cue_attempts = 0
    if valid:
        remembered = [Release(**values) for values in body.get("remembered", [])]
        remembered_order = {item.topic: rank for rank, item in enumerate(remembered)}
        for search in ([False, True] if remembered else [True]):
            try:
                choices = job.find_releases(valid[0], status, exhaustive=True, remembered=remembered,
                                            search=search, codec=codec, inspect_recordings=valid)
            except TrackerUnavailable:
                raise
            except ValueError:
                if job.cancel.is_set():
                    raise
                continue
            proposed, proposed_size = release_choices(choices, tracks, rows, sheets, remembered_order)
            while proposed and cue_attempts < MAX_CUE_PREVIEW_SWARMS:
                tested = inspect_cue_sidecars(job, [choice for _, choice in proposed], sheets, transfer)
                if not tested:
                    break
                cue_attempts += tested
                proposed, proposed_size = release_choices(choices, tracks, rows, sheets, remembered_order)
            if len(proposed) >= len(chosen):
                chosen, size = proposed, proposed_size
            if len(chosen) == len(tracks) and (not search or chosen[0][1].release.seeders > 0):
                break
    ids = {track_id for track_id, _ in chosen}
    first = chosen[0][1] if chosen else None
    return {"release": asdict(first.release) if first else None,
            "infohash": torrent_hash(first.info) if first else None, "size_bytes": size,
            "tracks": [{"id": track_id, "candidate": candidate_details(choice, cue_verified=cue_state(choice, sheets) is True),
                        "selection": selection(choice)}
                       for track_id, choice in chosen],
            "missing": [{key: track[key] for key in ("id", "title", "artist") if key in track}
                        for track in tracks if track["id"] not in ids]}


def auto_download(job, body, retain=None):
    codec = codec_for(body)
    remembered = [Release(**values) for values in body.get("remembered", [])]
    errors = []
    selected = body.get("selection")
    max_attempts = 5 if body.get("fallback", not selected) else 1
    attempted = set()
    visited_editions = set()
    retry_choice = None

    def failed(choice, reason):
        errors.append(reason)
        emit(event="progress", phase="attempt_failed", message=reason, candidate=candidate_details(choice))

    def attempt(choice, idle_timeout):
        nonlocal retry_choice
        if job.cancel.is_set():
            raise ValueError("Загрузка отменена.")
        try:
            path, report = download_choice(job, choice, transfer=partial(fetch, idle_timeout=idle_timeout, timeout=100), retain=retain)
        except ValueError as exc:
            error = getattr(exc.__cause__, "details", {})
            route = error.get("route", error)
            if route.get("result") in STOP_ROUTE_RESULTS:
                raise
            if retry_choice is None and choice.release.seeders > 0 and error.get("payload_bytes") == 0:
                retry_choice = choice
            failed(choice, str(exc))
            return None
        if report["status"] == "confirmed":
            return {"file": str(path / f"track.{codec}"), "report": report}
        failed(choice, "; ".join(report["checks"]) or "Запись не подтверждена.")
        return None

    if selected:
        release, pending = parse_selection(selected, codec)
        validate_recording(pending, body)
        choice = load_choice(release, job.release_info(release, timeout=30), pending, selected, codec)
        attempted.add((torrent_hash(choice.info), choice.member.path))
        if result := attempt(choice, 35):
            return result
        if max_attempts == 1:
            raise ValueError(errors[-1])

    for row in recordings(job, body):
        edition = norm(row.album)
        if edition in visited_editions:
            continue
        if len(visited_editions) == 3 or len(attempted) >= max_attempts:
            break
        visited_editions.add(edition)
        for cached in ([True, False] if remembered else [False]):
            try:
                candidates = discover(job, row, remembered if cached else [], search=not cached, codec=codec)
            except TrackerUnavailable:
                raise
            except ValueError as exc:
                if not cached:
                    errors.append(str(exc))
                continue
            for choice in candidates:
                key = (torrent_hash(choice.info), choice.member.path)
                if key in attempted:
                    continue
                attempted.add(key)
                if result := attempt(choice, 35):
                    return result
                if len(attempted) >= max_attempts:
                    break
            if len(attempted) >= max_attempts:
                break
    if max_attempts > 1 and retry_choice is not None:
        status("Повторяем раздачу с заявленными пирами…")
        if result := attempt(retry_choice, 45):
            return result
    if errors:
        emit(event="progress", phase="exhausted", attempts=list(dict.fromkeys(errors))[-8:])
    raise ValueError(errors[-1] if errors else f"Подходящая {codec.upper()}-раздача не найдена.")


def parse_selection(selected, codec):
    try:
        release = Release(**selected["release"])
        pending = Recording(**selected["recording"])
        hash_value = selected["infohash"]
        if (selected["codec"] != codec or not isinstance(release.topic, str)
                or not re.fullmatch(r"[0-9]{1,14}", release.topic)
                or not re.fullmatch(r"(?:[a-f0-9]{40}|[a-f0-9]{64})", hash_value)
                or not isinstance(selected["torrent_path"], str)
                or type(selected["size"]) is not int or type(selected["cue_image"]) is not bool
                or not math.isfinite(pending.seconds) or pending.seconds <= 0):
            raise ValueError
    except (KeyError, TypeError, ValueError):
        raise ValueError("Подтверждённый выбор RuTracker недействителен. Повторите поиск.") from None
    return release, pending


def release_download(job, body, retain=None, *, transfer=fetch_files):
    codec = codec_for(body)
    tracks = release_tracks(body)
    parsed = [parse_selection(track.get("selection"), codec) for track in tracks]
    release = parsed[0][0]
    torrent = tracks[0]["selection"]["infohash"]
    if any(other != release or track["selection"]["infohash"] != torrent
           for track, (other, _) in zip(tracks, parsed)):
        raise ValueError("Выбранные треки должны относиться к одной раздаче.")
    info = job.release_info(release, timeout=30)
    choices = []
    for track, (_, pending) in zip(tracks, parsed):
        if track.get("title") and track.get("artist"):
            validate_recording(pending, track)
        choice = load_choice(release, info, pending, track["selection"], codec)
        if choice.basis == "file_title_and_artist":
            raise ValueError("Трек не подтверждён списком файлов выбранного релиза.")
        choices.append(choice)
    selected_audio = {choice.member: candidate_sidecar(choice) for choice in choices}
    seen = {}
    for choice in choices:
        if choice.member in seen and (not choice.cue or not seen[choice.member]):
            raise ValueError("Один файл раздачи назначен нескольким трекам.")
        seen[choice.member] = choice.cue
    total = sum(member.size for member in selected_files(info, selected_audio))
    # Allow for the original payload, published tracks and the current CUE slice.
    largest_image = max((choice.member.size for choice in choices if choice.cue), default=0)
    if shutil.disk_usage(job.output).free < total * 2 + largest_image:
        raise ValueError("Недостаточно места для файлов выбранной раздачи.")
    status("Проверяем прямой маршрут BitTorrent…")
    route = job.route()
    results = []
    with tempfile.TemporaryDirectory(prefix=".release-transfer-", dir=job.output) as directory:
        root = Path(directory)
        audit("CREATE", root, "Временная папка передачи выбранного релиза")
        try:
            stats = transfer(info, selected_audio, root, route, job.cancel, timeout=340, telemetry=transfer_progress)
            progress_by_file = stats.pop("file_progress_bytes")
            priorities = stats.pop("priorities")
            for track, choice in zip(tracks, choices):
                if job.cancel.is_set():
                    raise ValueError("Загрузка отменена.")
                sidecar = selected_audio[choice.member]
                indices = [str(file.index) for file in (choice.member, sidecar) if file is not None]
                report = {**identity_receipt(choice), **stats, "codec": codec, "file_bytes": choice.member.size,
                          "file_progress_bytes": {index: progress_by_file[index] for index in indices},
                          "priorities": {index: priorities[index] for index in indices}}
                try:
                    with tempfile.TemporaryDirectory(prefix=".release-verify-", dir=job.output) as work:
                        verification = Path(work)
                        audit("CREATE", verification, "Проверка записи из выбранной раздачи")
                        try:
                            path, report = job.verify_download(
                                root / choice.member.path, root, choice, report, sidecar,
                                partial(status, id=track["id"]), retain=retain, slice_dir=verification,
                            )
                        finally:
                            cleanup_log(verification)
                except (ValueError, OSError, RuntimeError) as exc:
                    try:
                        job.failed_download(report, route, exc)
                    except ValueError as failure:
                        results.append({"id": track["id"], "error": str(failure)})
                    continue
                results.append({"id": track["id"], "file": str(path / f"track.{codec}"), "report": report})
        finally:
            cleanup_log(root)
    return {"tracks": results}


def keep_seed_if_enabled(folder, database, user_id, root, candidate, sidecar):
    from seed_worker import retain
    try:
        uri = Path(database).resolve().as_uri() + "?mode=ro"
        with sqlite3.connect(uri, uri=True, timeout=2) as connection:
            row = connection.execute("SELECT torrent_preferences FROM users WHERE id=?", (user_id,)).fetchone()
        options = json.loads(row[0]) if row and row[0] else {}
        if options.get("enabled", True) and options.get("seeding", False):
            limit = options.get("seed_storage_gib", 4)
            if limit == 4:
                return retain(folder, root, candidate, sidecar)
            return retain(folder, root, candidate, sidecar, max_bytes=int(limit) * 1024**3)
    except (sqlite3.Error, ValueError, OSError):
        pass
    return False


def run(job, operation, body):
    if operation == "availability":
        if not job.api.account("verify", {})["available"]:
            return {"available": False}
        torrent_library()
        job.route().verify()
        return {"available": True}
    if operation == "account":
        result = job.api.account(body["action"], body)
        if body["action"] == "check" and result["status"] == "connected":
            try:
                verified = job.api.account("verify", {})["available"]
                result.update(session_verified=verified, transport_ready=False)
                if verified:
                    torrent_library()
                    job.route().verify()
                    result.update(available=True, transport_ready=True, message="Вход и маршрут BitTorrent проверены.")
                else:
                    result.update(available=False, message="Не удалось подтвердить сеанс. Обновите вход.")
            except TrackerLoginRequired as exc:
                result.update(status="expired", available=False, session_verified=False, message=str(exc), reason=exc.reason)
            except (ValueError, OSError, RuntimeError) as exc:
                result.update(available=False, message=str(exc) if isinstance(exc, ValueError)
                              else "Не удалось проверить подключение.",
                              reason=getattr(exc, "reason", "temporary"),
                              retry_after=getattr(exc, "retry_after", None))
        return result
    if operation == "catalog":
        return {"recordings": [{"label": row.label, "recording": asdict(row)}
                               for row in job.catalog.lookup(Query.parse(body["query"]))]}
    retain = None
    if options := body.get("_seed"):
        retain = partial(keep_seed_if_enabled, Path(options["directory"]), options["database"], options["user_id"])
    if operation == "restore_seeds":
        if retain is None:
            raise ValueError("Раздача выключена в настройках.")
        from seed_worker import restore
        results = []
        for record in body["files"]:
            try:
                restored = restore(job, record, retain)
                results.append({"title": record["recording"]["title"], "retained": restored,
                                "error": None if restored else "Нет свободного места для сохранения блоков."})
            except (ValueError, OSError, RuntimeError) as error:
                results.append({"title": record["recording"]["title"], "retained": False,
                                "error": str(error) if isinstance(error, ValueError) else "Файл недоступен."})
        return {"results": results}
    if operation == "automatic":
        return auto_download(job, body, retain)
    if operation == "preview":
        return preview(job, body)
    if operation == "release_preview":
        return release_preview(job, body)
    if operation == "release_download":
        return release_download(job, body, retain)
    pending = Recording(**body["recording"])
    if operation == "releases":
        candidates = job.find_releases(pending, status)
        auto = automatic(candidates)
        return {"candidates": [{"label": choice.label, "auto": choice is auto, **rule(choice)}
                               for choice in candidates]}
    if operation != "download":
        raise ValueError("Неизвестная операция RuTracker.")
    release = Release(**body["release"])
    info = job.release_info(release, timeout=30)
    choice = load_choice(release, info, pending, body, "flac", bind_cue_path="cue_path" in body)
    path, report = download_choice(job, choice, cue_text=body.get("cue_text"), retain=retain)
    return {"file": str(path / "track.flac"), "report": report}


if __name__ == "__main__":
    try:
        data = json.loads(sys.stdin.readline())
        output = nullcontext(sys.argv[2]) if len(sys.argv) > 2 else tempfile.TemporaryDirectory(prefix="homemusic-rutracker-")
        with output as directory:
            job = FlacSearch(output=Path(directory))
            signal.signal(signal.SIGTERM, lambda *_: job.cancel.set())
            try:
                emit(event="done", result=run(job, sys.argv[1], data))
            finally:
                job.api.logout()
    except (ValueError, OSError, RuntimeError, KeyError) as exc:
        details = getattr(exc.__cause__, "details", getattr(exc, "details", {}))
        route = details.get("route", details)
        emit(event="error", message=str(exc) if isinstance(exc, ValueError) else "RuTracker недоступен.",
             route_result=route.get("result"), unavailable=isinstance(exc, TrackerUnavailable)
             or route.get("result") in STOP_ROUTE_RESULTS - {"cancelled"} or sys.argv[1] == "availability",
             reason=getattr(exc, "reason", "temporary"), retry_after=getattr(exc, "retry_after", None))
        sys.exit(1)
