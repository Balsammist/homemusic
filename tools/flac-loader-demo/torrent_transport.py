"""One private libtorrent session per metadata lookup or selective transfer."""

from contextlib import contextmanager
from dataclasses import dataclass
import ipaddress
import json
from pathlib import Path, PurePosixPath
import re
import subprocess
import time


MAX_CUE_BYTES = 64 * 1024
MAX_AUDIO_BYTES = 2 * 1024 ** 3


class TransferStopped(ValueError):
    def __init__(self, message, details=None):
        super().__init__(message)
        self.details = details or {}


@dataclass(frozen=True)
class Member:
    index: int
    path: str
    size: int
    offset: int


def torrent_library():
    try:
        import libtorrent
    except ImportError as exc:
        raise ValueError("Для поиска файлов раздачи нужен Python-модуль libtorrent.") from exc
    return libtorrent


def members(info):
    storage = info.files()
    result = []
    seen = set()
    for i in range(storage.num_files()):
        flags = storage.file_flags(i)
        if flags & storage.flag_pad_file:
            continue
        path = storage.file_path(i)
        if (PurePosixPath(path).is_absolute() or "\\" in path
                or any(part in {"", ".", ".."} for part in path.split("/"))
                or any(ord(char) < 32 or ord(char) == 127 for char in path)
                or flags & storage.flag_symlink or path in seen):
            raise ValueError("В раздаче есть небезопасный либо повторяющийся путь.")
        seen.add(path)
        result.append(Member(i, path, storage.file_size(i), storage.file_offset(i)))
    return result


class DirectRoute:
    """Bind the engine and the country probe to the same IPv4 route."""

    target = "1.1.1.1"
    required_country = "RU"

    def __init__(self, interface):
        if not re.fullmatch(r"[a-zA-Z0-9_.-]{1,15}", interface):
            raise ValueError("Укажите допустимое имя сетевого интерфейса.")
        self.interface = interface
        self.baseline = None
        self.country = None
        self.external_address = None
        self.checked = 0

    def report(self, result):
        return {"result": result, "mode": "direct", "interface": self.interface,
                "ipv4_country": self.country, "ipv6": "disabled"}

    @staticmethod
    def ip(*args):
        return json.loads(subprocess.check_output(
            ("ip", "-j", *args), timeout=2, stderr=subprocess.DEVNULL,
        ))

    def route_state(self):
        try:
            route = self.ip("-4", "route", "get", self.target, "oif", self.interface)[0]
            address = route["prefsrc"]
            link = self.ip("link", "show", "dev", self.interface)[0]
            if (route.get("dev") != self.interface or "UP" not in link["flags"]
                    or "LOWER_UP" not in link["flags"] or not address):
                raise ValueError
            # Include policy rules and all routes for this interface, so a change
            # specific to a tracker/peer also invalidates the probe.
            routes = self.ip("-4", "route", "show", "table", "all")
            rules = self.ip("-4", "rule", "show")
            return address, link["ifindex"], route.get("gateway"), routes, rules
        except (OSError, ValueError, KeyError, IndexError, subprocess.SubprocessError) as exc:
            raise TransferStopped("Прямой маршрут недоступен.", self.report("unavailable")) from exc

    def verify(self):
        before = self.route_state()
        try:
            completed = subprocess.run(
                ("curl", "-q", "--noproxy", "*", "-4", "--interface",
                 f"ifhost!{self.interface}!{before[0]}", "--fail", "--silent",
                 "--connect-timeout", "3", "--max-time", "5",
                 f"https://{self.target}/cdn-cgi/trace"),
                check=True, capture_output=True, text=True, timeout=6,
            )
            fields = dict(line.split("=", 1) for line in completed.stdout.splitlines() if "=" in line)
            address = ipaddress.IPv4Address(fields["ip"])
            country = fields["loc"]
            self.country = country if re.fullmatch(r"[A-Z]{2}", country) and country != "XX" else None
            if not address.is_global or self.country != self.required_country:
                raise TransferStopped("Для BitTorrent нужен подтверждённый прямой выход из РФ.",
                                      self.report("wrong_or_unknown_country"))
        except (OSError, ValueError, KeyError, subprocess.SubprocessError) as exc:
            if isinstance(exc, TransferStopped):
                raise
            self.country = None
            raise TransferStopped("Страну выхода для BitTorrent подтвердить не удалось.",
                                  self.report("probe_failed")) from exc
        if (before != self.route_state()
                or self.baseline is not None and (before != self.baseline or address != self.external_address)):
            raise TransferStopped("Маршрут BitTorrent изменился. Передача остановлена.",
                                  self.report("changed"))
        self.baseline = before
        self.external_address = address
        self.checked = time.monotonic()
        return before[0]

    def monitor(self, session):
        try:
            if self.route_state() != self.baseline:
                raise TransferStopped("Маршрут BitTorrent изменился. Передача остановлена.",
                                      self.report("changed"))
            if time.monotonic() - self.checked >= 15:
                # The already-verified sockets remain bound while a fresh
                # result is pending. A failed result pauses them below.
                self.verify()
        except TransferStopped:
            session.pause()
            raise

    def configure(self, lt):
        address = self.verify()
        settings = session_settings(address, self.interface, dht=True)
        filters = lt.ip_filter()
        for block in ("::/0", "0.0.0.0/8", "10.0.0.0/8", "100.64.0.0/10", "127.0.0.0/8",
                      "169.254.0.0/16", "172.16.0.0/12", "192.168.0.0/16", "198.18.0.0/15", "224.0.0.0/3"):
            network = ipaddress.ip_network(block)
            filters.add_rule(str(network.network_address), str(network.broadcast_address), 1)
        return settings, filters


def session_settings(address, interface, *, dht):
    return {"listen_interfaces": f"{address}:0", "outgoing_interfaces": interface,
            "enable_dht": dht, "enable_lsd": False, "enable_upnp": False, "enable_natpmp": False,
            "proxy_type": 0, "proxy_hostname": "", "apply_ip_filter_to_trackers": True,
            "stop_tracker_timeout": 0, "max_retry_port_bind": 0, "listen_system_port_fallback": False,
            "announce_to_all_trackers": True, "connections_limit": 60}


@contextmanager
def torrent_session(route):
    lt = torrent_library()
    settings, filters = route.configure(lt)
    categories = lt.alert.category_t
    settings["alert_mask"] = categories.error_notification | categories.storage_notification | categories.tracker_notification
    # The filter is installed before DHT or a torrent can open a connection.
    params = lt.session_params()
    params.settings = settings
    params.ip_filter = filters
    session = lt.session(params)
    try:
        deadline = time.monotonic() + 2
        while not session.is_listening() and time.monotonic() < deadline:
            time.sleep(0.05)
        if not session.is_listening():
            raise TransferStopped("BitTorrent не смог открыть сокет на выбранном интерфейсе.",
                                  route.report("socket_unavailable"))
        yield lt, session
    finally:
        session.pause()


def add(lt, session, params, root):
    params.save_path = str(root)
    params.flags &= ~lt.torrent_flags.auto_managed
    params.flags |= (lt.torrent_flags.paused | lt.torrent_flags.default_dont_download
                     | lt.torrent_flags.apply_ip_filter | lt.torrent_flags.override_web_seeds)
    params.url_seeds = []
    params.http_seeds = []
    params.max_connections = 60
    params.max_uploads = 0
    return session.add_torrent(params)


def metadata(blob, root, route, cancel, timeout=65, connect=None):
    if isinstance(blob, bytes):
        return torrent_library().torrent_info(blob)
    if not blob.startswith("magnet:?xt=urn:btih:") and not blob.startswith("magnet:?xt=urn:btmh:"):
        raise ValueError("Marauder вернул неподдерживаемые метаданные.")
    with torrent_session(route) as (lt, session):
        params = lt.parse_magnet_uri(blob)
        # Discard magnet-supplied direct peer addresses and web seeds. Tracker
        # and DHT peers go through the bound session and its IP filter.
        params.peers = []
        handle = add(lt, session, params, root)
        handle.resume()
        if connect:
            connect(handle)
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            if cancel.is_set():
                raise TransferStopped("Получение метаданных отменено.", route.report("cancelled"))
            route.monitor(session)
            info = handle.torrent_file()
            if info:
                handle.pause()
                for tracker in handle.trackers():
                    info.add_tracker(tracker["url"], tracker["tier"])
                return info
            time.sleep(0.35)
        raise TransferStopped("Метаданные magnet не получены. Проверьте доступность пиров.",
                              route.report("verified"))


def cue_sidecar(files, image):
    path = PurePosixPath(image.path)
    siblings = [(PurePosixPath(file.path), file) for file in files
                if PurePosixPath(file.path).parent == path.parent]
    cues = [file for name, file in siblings if name.suffix.casefold() == ".cue"]
    matches = [file for file in cues if PurePosixPath(file.path).stem.casefold() == path.stem.casefold()]
    if not matches and sum(name.suffix.casefold() == ".flac" for name, _ in siblings) == 1:
        # A sole sheet beside a sole image can have a different name. Its
        # internal FILE line is verified against the image before slicing.
        matches = cues
    if len(matches) == 1 and 0 < matches[0].size <= MAX_CUE_BYTES:
        return matches[0]
    return None


def boundary_bytes(info, selected, total):
    piece = info.piece_length()
    end = covered = 0
    for file in sorted(selected, key=lambda file: file.offset):
        first = file.offset // piece * piece
        last = min(info.total_size(), (file.offset + file.size + piece - 1) // piece * piece)
        covered += last - max(end, first)
        end = last
    return covered - total


def fetch(info, member, root, route, cancel, progress=lambda _done, _total: None,
          timeout=210, idle_timeout=40, connect=None, *, sidecar=None, telemetry=None):
    companions = {member: sidecar} if sidecar is not None else {member: None}
    stats = fetch_files(info, companions, root, route, cancel, progress, timeout, idle_timeout, connect,
                        telemetry=telemetry)
    return root / member.path, stats


def selected_files(info, companions):
    files = members(info)
    if not companions or any(member not in files or not 0 < member.size <= MAX_AUDIO_BYTES
                             for member in companions):
        raise ValueError("Выбранный файл отсутствует или превышает 2 ГиБ.")
    selected = dict.fromkeys(companions)
    for member, sidecar in companions.items():
        if sidecar is not None:
            if (PurePosixPath(member.path).suffix.casefold() != ".flac"
                    or sidecar != cue_sidecar(files, member)):
                raise ValueError("У FLAC-образа должен быть однозначный небольшой CUE в той же папке.")
            selected[sidecar] = None
    return tuple(selected)


def fetch_files(info, companions, root, route, cancel, progress=lambda _done, _total: None,
                timeout=210, idle_timeout=40, connect=None, *, telemetry=None):
    selected = selected_files(info, companions)
    audio_bytes = sum(member.size for member in companions)
    total = sum(file.size for file in selected)
    selected_priorities = {str(file.index): 4 for file in selected}
    with torrent_session(route) as (lt, session):
        params = lt.add_torrent_params()
        params.ti = info
        priorities = [0] * info.num_files()
        for file in selected:
            priorities[file.index] = 4
        params.file_priorities = priorities
        handle = add(lt, session, params, root)
        if handle.get_file_priorities() != priorities:
            raise ValueError("Не удалось подтвердить приоритеты файлов до запуска.")
        route.monitor(session)
        if cancel.is_set():
            raise TransferStopped("Загрузка отменена.", route.report("cancelled"))
        handle.resume()
        if connect:
            connect(handle)
        start = last_data = time.monotonic()
        first_byte_ms = None
        previous = -1
        last_report = 0
        tracker_errors = {}
        tracker_replies = set()
        retried_announce = False
        while True:
            if cancel.is_set():
                raise TransferStopped("Загрузка отменена.", route.report("cancelled"))
            route.monitor(session)
            status = handle.status(lt.torrent_handle.query_accurate_download_counters)
            for alert in session.pop_alerts():
                if isinstance(alert, lt.tracker_error_alert):
                    code = alert.error
                    tracker_errors[alert.tracker_url()] = {
                        "category": code.category().name(), "code": code.value(),
                    }
                elif isinstance(alert, lt.tracker_reply_alert):
                    tracker_replies.add(alert.num_peers)
            if status.errc.value():
                raise TransferStopped("Ошибка BitTorrent при чтении или записи файла.", route.report("verified"))
            # total_wanted_done counts whole pieces, including bytes in
            # neighboring skipped members. Count only bytes of selected files.
            file_progress = handle.file_progress(lt.torrent_handle.piece_granularity)
            received = {str(file.index): file_progress[file.index] for file in selected}
            count = sum(received.values())
            now = time.monotonic()
            if count and first_byte_ms is None:
                first_byte_ms = round((now - start) * 1000)
            if count > previous:
                last_data = now
                previous = count
                progress(count, total)
            if telemetry and (now - last_report >= 1 or count == total):
                telemetry(received_bytes=count, total_bytes=total, peers=status.num_peers,
                          seeds=status.num_seeds, announced_peers=max(tracker_replies, default=None),
                          download_rate=status.download_payload_rate, upload_rate=status.upload_payload_rate,
                          first_byte_ms=first_byte_ms)
                last_report = now
            if status.is_finished and all(received[str(file.index)] == file.size for file in selected):
                handle.pause()
                handle.flush_cache()
                deadline = time.monotonic() + 10
                while time.monotonic() < deadline:
                    if any(isinstance(alert, lt.cache_flushed_alert) for alert in session.pop_alerts()):
                        break
                    session.wait_for_alert(200)
                else:
                    raise TransferStopped("Клиент не подтвердил запись файла на диск.", route.report("verified"))
                route.monitor(session)
                return {
                    "route": route.report("verified"), "payload_bytes": status.total_payload_download,
                    "downloaded_bytes": status.total_download, "uploaded_payload_bytes": status.total_payload_upload,
                    "first_byte_ms": first_byte_ms,
                    "file_bytes": audio_bytes, "selected_bytes": total, "file_progress_bytes": received,
                    "boundary_bytes_max": boundary_bytes(info, selected, total),
                    "redundant_bytes": status.total_redundant_bytes, "failed_piece_bytes": status.total_failed_bytes,
                    "tracker_peer_counts": sorted(tracker_replies),
                    "priorities": selected_priorities, "skipped_files": priorities.count(0),
                }
            if not retried_announce and now - start >= 10 and not tracker_replies and not count and tracker_errors:
                # libtorrent's announce_skipped means it rejected the
                # endpoint locally. Give the same bound socket one retry.
                if all(error == {"category": "libtorrent", "code": 180} for error in tracker_errors.values()):
                    handle.force_reannounce(0, -1, lt.torrent_handle.ignore_min_interval)
                    retried_announce = True
            if now - start >= timeout or now - last_data >= idle_timeout:
                if count:
                    reason = "Передача остановилась: пиры перестали отдавать данные."
                elif tracker_errors and not tracker_replies:
                    reason = "Трекер не ответил на запрос пиров."
                elif status.num_peers:
                    reason = "Подключённые пиры не отдают выбранный файл."
                else:
                    reason = "Нет подключения к пирам раздачи."
                raise TransferStopped(reason, {"route": route.report("verified"), "file_bytes": audio_bytes,
                                               "payload_bytes": status.total_payload_download,
                                               "first_byte_ms": first_byte_ms,
                                               "selected_bytes": total, "file_progress_bytes": received,
                                               "priorities": selected_priorities, "skipped_files": priorities.count(0),
                                               "tracker_errors": len(tracker_errors),
                                               "tracker_peer_counts": sorted(tracker_replies),
                                               "tracker_error_codes": list(tracker_errors.values())})
            time.sleep(0.35)
