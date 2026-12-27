"""RuTracker discovery, recording identity and publication for the FLAC demo."""

from dataclasses import asdict, dataclass
from email.utils import parsedate_to_datetime
from http.client import HTTPException
import json
import math
import os
from pathlib import Path, PurePosixPath
import re
import shlex
import shutil
import stat
import subprocess
import tempfile
import threading
import time
import unicodedata
from urllib.error import HTTPError
from urllib.parse import parse_qs, urlencode, urlsplit
from urllib.request import HTTPRedirectHandler, ProxyHandler, Request, build_opener

from cue_image import cue_tracks, cut_track, embedded_cue
from intake import command, digest, probe, publish, track_info
from torrent_transport import (MAX_CUE_BYTES, DirectRoute, Member, TransferStopped,
                               cue_sidecar, fetch, members, metadata)


PROJECT = Path(__file__).resolve().parents[2]
RESULTS = PROJECT / "tmp" / "rutracker-flac"
AUTH = Path(os.environ.get("MARAUDER_AUTH_FILE", PROJECT.parent / "marauder" / ".local" / "auth.env"))
API = os.environ.get("MARAUDER_URL", "http://127.0.0.1:34081").rstrip("/") + "/api/v1/"
PROXY = os.environ.get("HOMEMUSIC_CATALOG_PROXY", "http://127.0.0.1:2080")
USER_AGENT = "HomeMusicFLAC/0.1 (https://github.com; local FLAC prototype)"
MAX_HTTP = 8 * 1024 * 1024
VERSIONS = {
    "live": r"(?<!\w)(?:live|concert|концерт\w*|жив(?:ая|ой|ое))(?!\w)",
    "studio": r"(?<!\w)(?:studio|студийн\w*)(?!\w)",
    "demo": r"(?<!\w)(?:demo|демо)(?!\w)",
    "remix": r"(?<!\w)(?:remix|ремикс\w*|mix)(?!\w)",
    "acoustic": r"(?<!\w)(?:acoustic|акустич\w*)(?!\w)",
    "instrumental": r"(?<!\w)(?:instrumental|инструменталь\w*)(?!\w)",
    "edit": r"(?<!\w)(?:radio edit|single edit|album version|extended|ремастер\w*|remaster\w*)(?!\w)",
}
VERSION_SUFFIX = re.compile(r"\s*(?:\(([^()]*)\)|\[([^\[\]]*)\]|\s[-–—]\s(.+))\s*$")


def norm(value):
    text = unicodedata.normalize("NFKC", value).casefold().replace("ё", "е")
    return " ".join(str(int(word)) if word.isascii() and 0 < len(word) <= 8 and word.isdecimal() else word
                    for word in re.findall(r"[^\W_]+", text))


def variants(value):
    return {key for key, pattern in VERSIONS.items() if re.search(pattern, value, re.I)}


def title_parts(value):
    match = VERSION_SUFFIX.search(value)
    if match:
        suffix = next(group for group in match.groups() if group is not None)
        if variants(suffix):
            return value[:match.start()].strip(), variants(suffix)
    return value.strip(), set()


def version_detail(value):
    match = VERSION_SUFFIX.search(value)
    if not match:
        return ""
    suffix = next(group for group in match.groups() if group is not None)
    if not variants(suffix):
        return ""
    for pattern in VERSIONS.values():
        suffix = re.sub(pattern, " ", suffix, flags=re.I)
    return norm(re.sub(r"\b(?:at|in|version|версия|в|на)\b", " ", suffix, flags=re.I))


def album_title(value):
    return re.sub(r"\s+[—–-]\s+(?:Single|EP)$", "", value.strip(), flags=re.I)


def contains(text, phrase):
    phrase = norm(phrase)
    return bool(phrase and f" {phrase} " in f" {norm(text)} ")


class NoRedirect(HTTPRedirectHandler):
    def redirect_request(self, *args, **kwargs):
        return None


def request(opener, url, *, data=None, token=None, timeout=15):
    headers = {"User-Agent": USER_AGENT}
    if token:
        headers["Authorization"] = "Bearer " + token
    if data is not None:
        headers["Content-Type"] = "application/json"
        data = json.dumps(data).encode()
    with opener.open(Request(url, data=data, headers=headers), timeout=timeout) as response:
        payload = response.read(MAX_HTTP + 1)
        if len(payload) > MAX_HTTP:
            raise ValueError("Ответ сервиса превышает 8 МиБ.")
        return payload, response.headers.get_content_type()


def catalog_bytes(url):
    return subprocess.check_output(
        ("curl", "-q", "--proxy", PROXY, "--noproxy", "", "--proto", "=https",
         "--connect-timeout", "4", "--max-time", "8", "--max-filesize", str(MAX_HTTP),
         "--silent", "--fail", "--user-agent", USER_AGENT, url),
        timeout=9, stderr=subprocess.DEVNULL,
    )


def load_login(path):
    try:
        if path.stat().st_mode & (stat.S_IRWXG | stat.S_IRWXO):
            raise ValueError("Файл входа Marauder должен быть доступен только владельцу.")
        settings = {}
        for line in path.read_text().splitlines():
            name, sep, value = line.partition("=")
            if sep and name in {"MARAUDER_ADMIN_INITIAL_USERNAME", "MARAUDER_ADMIN_INITIAL_PASSWORD"}:
                words = shlex.split(value, comments=True)
                if len(words) == 1:
                    settings[name.removeprefix("MARAUDER_ADMIN_INITIAL_").lower()] = words[0]
    except (OSError, UnicodeError) as exc:
        raise ValueError("Задайте MARAUDER_SESSION_TOKEN или настройте локальный вход Marauder.") from exc
    if set(settings) != {"username", "password"}:
        raise ValueError("В локальном файле входа Marauder нет имени или пароля.")
    return settings


class TrackerUnavailable(ValueError):
    """A site-wide failure cannot be fixed by changing the search query."""

    def __init__(self, message, *, reason="temporary", retry_after=None):
        super().__init__(message)
        self.reason = reason
        self.retry_after = retry_after


class TrackerLoginRequired(TrackerUnavailable):
    """A different release or query cannot restore the account session."""


def tracker_error(code, fallback, retry_after=None):
    """Translate only known public Marauder codes, never relay raw upstream details."""
    login_messages = {
        "no_credentials": "Войдите в RuTracker в настройках загрузок HomeMusic.",
        "session_expired": "Обновите вход в RuTracker. Сеанс истёк.",
        "login_failed": "Обновите сеанс RuTracker в настройках загрузок HomeMusic.",
        "captcha_required": "RuTracker запросил код с картинки. Нажмите «Обновить вход».",
    }
    if isinstance(code, str) and code in login_messages:
        return TrackerLoginRequired(login_messages[code], reason="connect" if code == "no_credentials" else "reauth")
    if code == "rate_limited":
        return TrackerUnavailable("RuTracker ограничил частоту запросов (HTTP 429). Повторите позже.",
                                  retry_after=retry_after)
    if code in ("cloudflare", "challenge", "solver", "solver_missing"):
        return TrackerUnavailable("RuTracker запросил проверку Cloudflare. Проверьте доступ в настройках.",
                                  reason="challenge")
    if code == "timeout":
        return TrackerUnavailable("RuTracker не ответил вовремя. Повторите позже.")
    return TrackerUnavailable(fallback)


def retry_after_seconds(header):
    value = (header or "").strip()
    if value.isascii() and value.isdecimal():
        return min(int(value), 2**31 - 1) if len(value) <= 10 else 2**31 - 1
    try:
        return max(0, math.ceil(parsedate_to_datetime(value).timestamp() - time.time()))
    except (TypeError, ValueError, OverflowError, OSError):
        return None


def retry_delay(header):
    """Only retry a GET once, within the existing five-second budget."""
    delay = retry_after_seconds(header) if header else 2.2
    return max(2.2, delay) if delay is not None and delay <= 5 else None


def login_page_status() -> tuple[str, str]:
    """Anonymous diagnostic only. A Hub-side GET must never gate Marauder's own sign-in."""
    try:
        raw = subprocess.check_output(
            ("curl", "-q", "--proxy", PROXY, "--noproxy", "", "--proto", "=https",
             "--connect-timeout", "4", "--max-time", "8", "--max-filesize", str(MAX_HTTP),
             "--silent", "--user-agent", USER_AGENT, "--write-out", "\n%{http_code} %header{cf-mitigated}",
             "https://rutracker.org/forum/login.php"), timeout=9, stderr=subprocess.DEVNULL,
        )
        page, _, status = raw.rpartition(b"\n")
        code, _, mitigated = status.partition(b" ")
        if mitigated.strip().lower() == b"challenge" and len(code) == 3 and code.isdigit():
            return ("challenge", f"Cloudflare запросил проверку на серверном маршруте (HTTP {code.decode()}). "
                    "Проверка остановилась до формы входа.")
        if code != b"200" and len(code) == 3 and code.isdigit():
            return "temporary", f"Страница входа через прокси Hub вернула HTTP {code.decode()}. Повторите проверку позже."
    except (OSError, subprocess.SubprocessError):
        return "temporary", "Проверить страницу входа через прокси Hub не удалось."
    if b"login_username" in page and b"login_password" in page:
        return "connect", "Страница входа доступна через прокси Hub."
    return "temporary", "Вместо формы входа RuTracker вернул другую страницу. Проверьте доступ к сайту."


class Marauder:
    def __init__(self, *, login_file=AUTH):
        self.http = build_opener(ProxyHandler({}), NoRedirect())
        self.login_file = login_file
        self.external_token = os.environ.get("MARAUDER_SESSION_TOKEN")
        self.token = self.external_token
        self.refresh = None

    def authenticate(self):
        path = "auth/refresh" if self.refresh else "auth/login"
        data = {"refresh_token": self.refresh} if self.refresh else load_login(self.login_file)
        result = json.loads(request(self.http, API + path, data=data)[0])
        self.token = result["access_token"]
        self.refresh = result["refresh_token"]

    def get(self, endpoint, **params):
        try:
            if not self.token:
                self.authenticate()
            url = API + endpoint
            if params:
                url += "?" + urlencode(params)
            refreshed = waited = False
            while True:
                try:
                    return request(self.http, url, token=self.token, timeout=32)
                except HTTPError as exc:
                    if exc.code == 401 and not (self.external_token or refreshed):
                        self.authenticate()
                        refreshed = True
                    elif exc.code == 429 and not waited:
                        delay = retry_delay(exc.headers.get("Retry-After", "") if exc.headers else "")
                        if delay is None:
                            raise
                        time.sleep(delay)
                        waited = True
                    else:
                        raise
        except HTTPError as exc:
            retry_after = retry_after_seconds(exc.headers.get("Retry-After") if exc.headers else None)
            if endpoint.startswith("trackers/rutracker/session") and exc.code == 404:
                raise TrackerUnavailable("Обновите Marauder для проверки сохранённого сеанса.",
                                         reason="upgrade") from exc
            if endpoint.startswith("trackers/rutracker/session") and not endpoint.endswith("/search"):
                if exc.code == 503:
                    try:
                        code = json.loads(exc.read(4096)).get("detail")
                    except (ValueError, AttributeError, OSError, HTTPException):
                        code = None
                    raise tracker_error(code, "Сервис RuTracker временно недоступен.", retry_after) from exc
                if exc.code == 422:
                    raise tracker_error("session_expired", "") from exc
                if exc.code == 404:
                    raise TrackerUnavailable("Маршрут метаданных Marauder недоступен.") from exc
                if exc.code == 502:
                    # A single topic can be unavailable while others still work.
                    raise ValueError("RuTracker не вернул метаданные раздачи.") from exc
            detail = {401: "Нужна действующая сессия Marauder.",
                      429: "Marauder ограничил частоту запросов (HTTP 429). Повторите позже."}
            raise TrackerUnavailable(detail.get(exc.code, f"Marauder ответил HTTP {exc.code}."),
                                     retry_after=retry_after) from exc
        except (OSError, HTTPException) as exc:
            raise TrackerUnavailable("Локальный Marauder недоступен или не ответил вовремя.") from exc

    def logout(self):
        if self.refresh:
            try:
                request(self.http, API + "auth/logout", data={"refresh_token": self.refresh}, timeout=3)
            except (OSError, HTTPException, ValueError):
                pass
            finally:
                self.token = self.refresh = None

    def account(self, action, body):
        def mutate(endpoint, data=None, method="POST", timeout=80):
            if not self.token:
                self.authenticate()
            headers = {"Authorization": "Bearer " + self.token}
            if data is not None:
                headers["Content-Type"] = "application/json"
                data = json.dumps(data).encode()
            with self.http.open(Request(API + endpoint, data=data, headers=headers,
                                        method=method), timeout=timeout) as response:
                if method != "DELETE":
                    raw = response.read(MAX_HTTP + 1)
                    if len(raw) > MAX_HTTP:
                        raise ValueError("Слишком большой ответ Marauder.")
                    return json.loads(raw)

        def credential():
            return next((row for row in json.loads(self.get("credentials")[0])["credentials"]
                         if row["tracker_name"] == "rutracker"), None)

        def view(row):
            return {"status": ("expired" if row["session_expired"] else "connected") if row else "disconnected",
                    "username": row["username"] if row else None,
                    "credential_id": row["id"] if row else None}

        try:
            credential_id = body.get("credential_id")
            if action in {"status", "check"}:
                state = view(credential())
                if action == "check" and state["status"] == "expired":
                    state.update(available=False, message="Сеанс RuTracker истёк. Обновите вход.")
                elif action == "check" and state["status"] == "disconnected":
                    reason, message = login_page_status()
                    state.update(available=False, reason=reason, message=message)
                return state
            if action == "verify":
                row = credential()
                if not row or row["session_expired"]:
                    raise tracker_error("session_expired" if row else "no_credentials", "")
                result = json.loads(self.get("trackers/rutracker/session")[0])
                return {"available": result.get("verified") is True}
            if action == "disconnect":
                row = credential()
                if row:
                    if row["id"] != credential_id:
                        raise ValueError("Аккаунт изменился. Обновите статус и подтвердите отключение заново.")
                    mutate("credentials/" + row["id"], method="DELETE")
                return view(None)
            if action == "login":
                if credential():
                    raise ValueError("Сначала отключите прежнюю учётную запись RuTracker.")
                result = mutate("credentials/interactive/begin", {
                    "tracker_name": "rutracker", "username": body["username"], "password": body["password"],
                })
            elif action == "reauth":
                row = credential()
                if not row:
                    return view(None)
                credential_id = row["id"]
                result = mutate(f"credentials/{credential_id}/reauth/begin", {})
                if result.get("status") == "logged_in":
                    return view(credential())
            else:
                payload = {"challenge_id": body["challenge_id"]}
                if action == "answer":
                    payload["answer"] = body["answer"]
                endpoint = "credentials/interactive/refresh"
                if action == "answer":
                    endpoint = (f"credentials/{credential_id}/reauth/complete" if credential_id
                                else "credentials/interactive/complete")
                result = mutate(endpoint, payload)
            if "credential" in result:
                return view(result["credential"])
            return {"status": "captcha", "challenge_id": result["challenge_id"], "credential_id": credential_id,
                    "captcha_image": result["captcha_image"]}
        except HTTPError as exc:
            if exc.code == 401:
                raise ValueError("Нужна действующая сессия Marauder.") from exc
            if exc.code == 429:
                raise ValueError("Marauder занят. Повторите запрос позже.") from exc
            if exc.code == 404:
                raise ValueError("Проверка RuTracker истекла. Начните вход заново.") from exc
            if exc.code == 422:
                try:
                    detail = json.loads(exc.read(4096)).get("detail")
                except (ValueError, AttributeError):
                    detail = None
                if detail == "captcha_incorrect":
                    raise ValueError("Код не подошёл. Обновите картинку и попробуйте снова.") from exc
                if isinstance(detail, str):
                    if detail.startswith("the stored session has expired"):
                        raise TrackerLoginRequired("Сеанс RuTracker истёк. Обновите вход.") from exc
                    if detail.startswith("the tracker is asking for a captcha"):
                        raise ValueError("RuTracker запросил код с картинки. Нажмите «Обновить вход».") from exc
                    if detail == "unknown or expired challenge":
                        raise ValueError("Проверка RuTracker истекла. Начните вход заново.") from exc
                    if detail in {"interactive begin: login rejected", "interactive complete: login rejected"} or (
                            "no logged-in marker" in detail):
                        # Marauder also returns this for an unrecognised HTML page.
                        raise ValueError("Marauder не подтвердил вход. Причина отказа неизвестна.") from exc
                    if detail == "rutracker login failed: invalid credentials":
                        raise ValueError("RuTracker не принял логин и пароль.") from exc
                    if detail.startswith("blocked by Cloudflare"):
                        raise TrackerUnavailable("Cloudflare заблокировал запрос Marauder. Вход не проверен.",
                                                 reason="challenge") from exc
                    if "tracker returned HTTP 403" in detail:
                        raise ValueError(
                            "RuTracker отклонил запрос сервера на этапе проверки сайта (HTTP 403). "
                            "Вход в браузере действует отдельно. Повторный ввод пароля не поможет."
                        ) from exc
                    if "tracker returned HTTP 429" in detail:
                        raise tracker_error("rate_limited", "", retry_after_seconds(
                            exc.headers.get("Retry-After") if exc.headers else None)) from exc
                    if re.search(r"tracker returned HTTP 5\d\d", detail):
                        raise ValueError("RuTracker вернул ошибку сайта до проверки входа. Повторите позже.") from exc
                    if re.match(r"interactive (begin|complete|refresh): (parse challenge|fetch captcha):", detail):
                        raise ValueError("Marauder не смог обработать капчу RuTracker. Пароль не подтверждён и не отклонён.") from exc
                    if detail.startswith("this account has no stored password"):
                        raise ValueError("В Marauder нет сохранённого пароля. Отключите аккаунт и войдите снова.") from exc
                    if detail.startswith("the tracker did not respond in time"):
                        raise ValueError("RuTracker не ответил вовремя. Повторите вход позже.") from exc
                    if detail.startswith(("the Cloudflare solver did not answer", "no Cloudflare solver is configured")):
                        raise ValueError("Marauder не смог пройти проверку Cloudflare. Проверьте службу доступа к сайту.") from exc
                    if detail.startswith("the tracker could not be reached"):
                        raise ValueError("Marauder не смог открыть RuTracker. Проверьте подключение на сервере.") from exc
                raise ValueError("Marauder не смог подтвердить вход в RuTracker. Причина отказа не определена.") from exc
            raise ValueError("Marauder не смог обновить подключение RuTracker.") from exc
        except (OSError, HTTPException) as exc:
            raise ValueError("Marauder недоступен или не ответил вовремя.") from exc

    def search(self, query):
        raw = self.get("trackers/rutracker/session/search", q=query)[0]
        try:
            body = json.loads(raw)
            errors = body.get("errors", [])
            code = errors[0]["code"] if errors else None
            if not isinstance(errors, list) or (errors and not isinstance(code, str)):
                raise ValueError
            if not errors and not isinstance(body.get("results"), list):
                raise ValueError
        except (ValueError, KeyError, TypeError, AttributeError) as exc:
            raise TrackerUnavailable("Marauder вернул некорректный ответ поиска RuTracker.") from exc
        if errors:
            raise tracker_error(code, "Поиск RuTracker через Marauder недоступен. Повторите позже.",
                                retry_after_seconds(errors[0].get("retry_after") if isinstance(errors[0].get("retry_after"), str) else None))
        releases = []
        for hit in body["results"]:
            if not isinstance(hit, dict) or not all(isinstance(hit.get(k), str) for k in ("url", "title")):
                raise TrackerUnavailable("Marauder вернул некорректный результат поиска RuTracker.")
            try:
                url = urlsplit(hit["url"])
            except ValueError as exc:
                raise TrackerUnavailable("Marauder вернул некорректную ссылку RuTracker.") from exc
            topic = parse_qs(url.query).get("t", [""])[0]
            seeders = hit.get("seeders", -1)
            if url.scheme != "https" or not topic.isascii() or not topic.isdecimal() or not isinstance(seeders, int):
                raise TrackerUnavailable("Marauder вернул некорректный результат поиска RuTracker.")
            releases.append(Release(topic, hit["title"], f"https://rutracker.org/forum/viewtopic.php?t={topic}", seeders))
        return releases

    def metainfo(self, release):
        blob, mime = self.get("trackers/rutracker/session/metainfo/" + release.topic)
        if mime == "application/x-bittorrent":
            return blob
        try:
            magnet = json.loads(blob)["magnet"]
            if not isinstance(magnet, str):
                raise ValueError
            return magnet
        except (ValueError, KeyError, TypeError) as exc:
            raise ValueError("Marauder вернул некорректные метаданные раздачи.") from exc


@dataclass(frozen=True)
class Recording:
    title: str
    artist: str
    album: str
    version: tuple
    seconds: float
    source: str
    catalog_id: str
    release_id: str = ""
    isrc: tuple = ()
    disc: int | None = None
    track: int | None = None
    note: str = ""
    preview_id: str = ""

    @property
    def label(self):
        version = " · " + ", ".join(VERSION_LABELS[v] for v in self.version) if self.version else ""
        minutes, seconds = divmod(round(self.seconds), 60)
        return f"{self.artist} — {self.title} · {self.album}{version} · {minutes}:{seconds:02}"


VERSION_LABELS = {"live": "концерт", "studio": "студия", "demo": "демо", "remix": "ремикс",
                  "acoustic": "акустика", "instrumental": "инструментал", "edit": "особое издание"}


@dataclass(frozen=True)
class Release:
    topic: str
    title: str
    url: str
    seeders: int


@dataclass(frozen=True)
class Candidate:
    release: Release
    recording: Recording
    member: Member
    info: object
    basis: str
    cue: bool = False
    cue_path: str | None = None

    @property
    def label(self):
        image = f"\nОбраз с CUE · загрузка целиком {self.member.size / 2**20:.1f} МиБ" if self.cue else ""
        return f"{self.release.title}\n{self.member.path}{image}"


@dataclass(frozen=True)
class Query:
    title: str
    artist: str
    version: tuple
    detail: str = ""

    @classmethod
    def parse(cls, raw):
        raw = raw.strip()
        if not 1 <= len(raw) <= 200:
            raise ValueError("Введите от 1 до 200 символов.")
        pair = re.split(r"\s+[—–-]\s+", raw, maxsplit=1)
        suffix_only = len(pair) == 2 and variants(pair[1]) and (
            re.match(r"^(?:live|studio|demo|acoustic|instrumental|концерт\w*|студийн\w*)\b", pair[1], re.I)
            or norm(pair[1]) in {"remix", "mix", "ремикс", "radio edit"})
        if len(pair) == 2 and not suffix_only:
            artist, name = pair
        else:
            artist, name = "", raw
        title, version = title_parts(name)
        return cls(title, artist, tuple(sorted(version)), version_detail(name))


def tracks_match(query, recording):
    title, version = title_parts(recording.title)
    if norm(query.title) != norm(title) or query.artist and norm(query.artist) != norm(recording.artist):
        return False
    if not query.version:
        return True
    known = set(recording.version) | version
    # Studio status needs affirmative evidence. An absent marker is ambiguous.
    return set(query.version).issubset(known) and (
        not query.detail or contains(f"{recording.title} {recording.album} {recording.note}", query.detail)
    )


def apple_rows(body):
    for value in body.get("results", []):
        if value.get("kind") == "song" and value.get("trackTimeMillis") and value.get("collectionName"):
            title = value["trackName"]
            album = value["collectionName"]
            version = title_parts(title)[1] | variants(album)
            yield Recording(title, value["artistName"], album, tuple(sorted(version)),
                            value["trackTimeMillis"] / 1000, "iTunes", str(value["trackId"]),
                            str(value.get("collectionId", "")), disc=value.get("discNumber"),
                            track=value.get("trackNumber"), preview_id=str(value["trackId"]))


def mb_rows(body):
    for value in body.get("recordings", []):
        if not value.get("length") or not value.get("artist-credit"):
            continue
        artist = "".join(entry["name"] + entry.get("joinphrase", "") for entry in value["artist-credit"])
        title = value["title"]
        note = value.get("disambiguation", "")
        for album in value.get("releases", []):
            if album.get("status", "Official") != "Official":
                continue
            version = title_parts(title)[1] | variants(note) | variants(album["title"])
            media = album.get("media") or [{}]
            for medium in media:
                for track in medium.get("tracks") or [{}]:
                    position = track.get("number")
                    yield Recording(title, artist, album["title"], tuple(sorted(version)), value["length"] / 1000,
                                    "MusicBrainz", value["id"], album["id"], tuple(value.get("isrcs", [])),
                                    medium.get("position"), int(position) if str(position).isdigit() else None, note)


class Catalog:
    def lookup(self, query):
        headers = query.artist + " " + query.title
        title = re.sub(r'[\\"]', " ", query.title)
        artist = ' AND artist:"' + re.sub(r'[\\"]', " ", query.artist) + '"' if query.artist else ""
        mb_patterns = [f'recording:"{title}"{artist}', f'recording:"{title}"']
        if query.version == ("live",):
            mb_patterns.insert(0, f'recording:"{title} (Live)"{artist}')
        params = {"term": headers, "entity": "song", "limit": 50}
        # The default storefront can return «Kino» for «Кино». Ask for local
        # credits first, without making different artist names equivalent.
        storefronts = [{}]
        if re.search(r"[А-Яа-яЁё]", query.artist or query.title):
            storefronts.insert(0, {"country": "RU", "lang": "ru_ru"})
        rows = []
        successes = 0
        for storefront in storefronts:
            apple_url = "https://itunes.apple.com/search?" + urlencode({**params, **storefront})
            try:
                body = json.loads(catalog_bytes(apple_url))
                found = [row for row in apple_rows(body) if tracks_match(query, row)]
                rows.extend(found)
                successes += 1
                if found:
                    break
            except (OSError, ValueError, KeyError, TypeError, subprocess.SubprocessError):
                continue
        for pattern in dict.fromkeys(mb_patterns):
            url = "https://musicbrainz.org/ws/2/recording/?" + urlencode(
                {"query": pattern, "fmt": "json", "limit": 18})
            try:
                body = json.loads(catalog_bytes(url))
                found = [row for row in mb_rows(body) if tracks_match(query, row)]
                rows.extend(found)
                successes += 1
                if found:
                    break
            except (OSError, ValueError, KeyError, TypeError, subprocess.SubprocessError):
                continue
        if not successes:
            raise ValueError("Каталоги записей недоступны через прокси. Повторите поиск позже.")
        unique = []
        for row in rows:
            same_edition = lambda item: (norm(row.artist), norm(row.title), norm(album_title(row.album)), row.version) == (
                norm(item.artist), norm(item.title), norm(album_title(item.album)), item.version)
            peers = [item for item in unique if same_edition(item)]
            duplicate = next((item for item in peers if abs(item.seconds - row.seconds) <= 2), None)
            if duplicate is None:
                unique.append(row)
            elif row.isrc or duplicate.source != "MusicBrainz" and row.source == "MusicBrainz":
                unique[unique.index(duplicate)] = Recording(
                    row.title, row.artist, row.album, row.version, row.seconds, row.source, row.catalog_id,
                    row.release_id, row.isrc, row.disc or duplicate.disc, row.track or duplicate.track,
                    row.note, row.preview_id or duplicate.preview_id)
        return sorted(unique, key=lambda row: (norm(row.artist), row.version, norm(row.album), row.seconds))


def path_title(path, recording):
    stem = PurePosixPath(path).stem
    format_suffix = re.search(r"\s*\[([^\[\]]+)\]\s*$", stem)
    if format_suffix and re.fullmatch(
            r"(?:blu[- ]?ray|flac|lossless|web|cd|\d+\s*(?:bit|khz)|[ /])+",
            format_suffix[1], re.I):
        stem = stem[:format_suffix.start()]
    parts = re.split(r"\s+[—–-]\s+", stem, maxsplit=2)
    if (len(parts) == 3 and norm(parts[0]) == norm(recording.artist)
            and norm(album_title(parts[1])) == norm(album_title(recording.album))):
        stem = parts[2]
    stems = [stem]
    match = re.match(r"^(?:[A-H]\d{1,2}|\d{1,3}(?:[-.]\d{1,3})?)[\s.、_-]+(.+)$", stem, re.I)
    if match:
        stems.append(match[1])
    for name in stems:
        if contains(name, recording.artist):
            pair = re.split(r"\s[—–-]\s", name, maxsplit=1)
            if len(pair) == 2 and norm(pair[0]) == norm(recording.artist):
                name = pair[1]
        title, version = title_parts(name)
        if norm(title) == norm(title_parts(recording.title)[0]):
            return version, version_detail(name)
    return None


def edition_covers_detail(recording, detail):
    # A named live album can identify the performance even when an extra
    # concert date appears only in the catalog recording title.
    if "live" not in recording.version:
        return False
    venue = re.sub(VERSIONS["live"], " ", album_title(recording.album), flags=re.I)
    venue = norm(re.sub(r"\b(?:at|in|в|на)\b", " ", venue, flags=re.I))
    return bool(venue and re.sub(r"(?:\s+\d+)+$", "", detail) == venue)


def release_candidates(info, release, recording, codec="flac"):
    files = members(info)
    directories = {}
    audio_dirs = {}
    for file in files:
        path = PurePosixPath(file.path)
        if path.suffix.casefold() in {".cue", ".flac"}:
            directories.setdefault(path.parent, []).append(file)
        if path.suffix.casefold() == ".flac":
            audio_dirs[path.parent] = audio_dirs.get(path.parent, 0) + 1
    collection = bool(re.search(r"discography|дискограф|collection|коллекц", release.title, re.I))
    candidates = []
    for member in files:
        path = PurePosixPath(member.path)
        if path.suffix.casefold() != f".{codec}":
            continue
        context = f"{release.title} {' '.join(path.parts[:-1])}"
        if not contains(context + " " + path.stem, recording.artist):
            continue
        edition = contains(context, album_title(recording.album))
        match = path_title(path, recording)
        if match is not None:
            version, detail = match
            signs = version | variants(" ".join(path.parts[1:-1]))
            if not collection:
                signs |= variants(release.title)
            expected = set(recording.version)
            # Topic folders may identify a particular edition. Extra version
            # markers are treated as conflicts unless confirmed by track tags.
            if signs - expected - {"studio"} or "studio" in signs and expected & {"live", "demo", "remix"}:
                continue
            if expected - signs:
                continue
            expected_detail = version_detail(recording.title)
            if expected_detail:
                if detail and not contains(detail, expected_detail):
                    continue
                if not contains(f"{context} {path.stem}", expected_detail) and not (
                        edition and edition_covers_detail(recording, expected_detail)):
                    continue
            if detail and not expected_detail and not contains(recording.album + " " + recording.note, detail):
                continue
            basis = "release_tracklist" if edition else "file_title_and_artist"
            candidates.append(Candidate(release, recording, member, info, basis))
            continue
        if codec != "flac":
            continue
        disc = image_disc(path)
        if disc and recording.disc and disc != recording.disc:
            continue
        cue = cue_sidecar(directories[path.parent], member)
        image_edition = audio_dirs[path.parent] == 1 and re.search(
            r"\bimage\b|\bобраз\w*\b|\bsingle\s+flac\b", release.title, re.I)
        if edition and (cue or image_edition):
            candidates.append(Candidate(release, recording, member, info, "cue_image", True,
                                        cue.path if cue else None))
    return candidates


def automatic(candidates):
    if len(candidates) == 1 and candidates[0].basis == "release_tracklist":
        return candidates[0]
    return None


def get_tags(path):
    tags = {}
    raw = command("metaflac", "--no-utf8-convert", "--export-tags-to=-", path).decode("utf-8", errors="replace")
    for line in raw.splitlines():
        key, sep, value = line.partition("=")
        if sep:
            tags.setdefault(re.sub(r"[ _-]", "", key.casefold()), []).append(value.strip())
    return tags


def fingerprint(path, length=120):
    result = subprocess.run(("fpcalc", "-length", str(length), "-raw", "-json", path),
                            capture_output=True, timeout=30)
    return json.loads(result.stdout)["fingerprint"]


def fingerprint_matches(path, reference):
    one, two = fingerprint(path), fingerprint(reference)
    for shift in range(-12, 13):
        first, second = max(shift, 0), max(-shift, 0)
        pairs = list(zip(one[first:], two[second:]))
        if len(pairs) >= 80 and len(pairs) / max(len(one), len(two)) >= 0.9:
            if sum(((a ^ b) & 0xFFFFFFFF).bit_count() for a, b in pairs) / (32 * len(pairs)) <= 0.06:
                return True
    return False


def preview_alignment(full, preview):
    length = len(preview)
    if length < 150 or len(set(preview)) < 15 or len(full) < length:
        return None
    score, offset = min(
        (sum(((one ^ two) & 0xFFFFFFFF).bit_count()
             for one, two in zip(preview, full[offset:offset + length])) / (32 * length), offset)
        for offset in range(len(full) - length + 1)
    )
    return score, offset


def verify_catalog_preview(path, recording, directory):
    preview_id = recording.preview_id or (recording.catalog_id if recording.source == "iTunes" else "")
    if not preview_id.isascii() or not preview_id.isdecimal():
        return None
    try:
        source = "https://itunes.apple.com/lookup?" + urlencode({"id": preview_id, "entity": "song"})
        for value in json.loads(catalog_bytes(source)).get("results", []):
            candidate = next(apple_rows({"results": [value]}), None)
            if candidate and candidate.catalog_id == preview_id and (
                    norm(candidate.artist), norm(candidate.title), norm(album_title(candidate.album))) == (
                    norm(recording.artist), norm(recording.title), norm(album_title(recording.album))
            ) and abs(candidate.seconds - recording.seconds) <= 2.5:
                url = urlsplit(value["previewUrl"])
                if (url.scheme != "https" or url.netloc != "audio-ssl.itunes.apple.com"
                        or not url.path.startswith("/itunes-assets/")):
                    return None
                audio = directory / "catalog-preview.m4a"
                audio.write_bytes(catalog_bytes(url.geturl()))
                sample = fingerprint(audio, 35)
                alignment = preview_alignment(fingerprint(path, 1800), sample)
                if alignment and alignment[0] <= 0.13:
                    return {"source": "iTunes", "track_id": preview_id, "algorithm": "Chromaprint 2",
                            "compared_frames": len(sample), "offset_frames": alignment[1],
                            "bit_error_fraction": round(alignment[0], 5), "threshold": 0.13}
                return None
    except (OSError, ValueError, KeyError, TypeError, subprocess.SubprocessError):
        return None
    return None


def disc_rip_position(path):
    member = PurePosixPath(path)
    disc = re.fullmatch(r"(?:disc|disk|cd|диск)[ ._-]*(\d{1,2})", member.parent.name, re.I)
    track = re.match(r"^(\d{1,3})[\s.、_-]+", member.stem)
    return (int(disc[1]), int(track[1])) if disc and track else (None, None)


def image_disc(path):
    directory = PurePosixPath(path).parent.name
    match = re.match(r"^(?:disc|disk|cd|диск)[ ._-]*(\d{1,2})(?=$|\s|[\[(])", directory, re.I)
    return int(match[1]) if match else None


class InvalidFlac(ValueError):
    pass


def verify_identity(path, candidate, reference=None):
    codec = PurePosixPath(candidate.member.path).suffix.casefold().lstrip(".")
    try:
        if codec == "flac":
            command("flac", "--silent", "--test", path)
            tags = get_tags(path)
        else:
            command("ffmpeg", "-v", "error", "-xerror", "-i", path, "-map", "0:a:0", "-f", "null", "-")
            data = json.loads(command("ffprobe", "-v", "error", "-show_entries", "format_tags", "-of", "json", path))
            tags = {re.sub(r"[ _-]", "", key.casefold()): [value]
                    for key, value in data.get("format", {}).get("tags", {}).items()}
        audio = probe(path, Path(candidate.member.path), codec)
    except (OSError, ValueError, subprocess.SubprocessError) as exc:
        raise InvalidFlac(f"{codec.upper()} не прошёл проверку декодирования.") from exc
    expected = candidate.recording
    album = tags.get("album", [""])[0]
    artist = tags.get("artist", [""])[0]
    title = tags.get("title", [""])[0]
    actual_base, actual_ver = title_parts(title)
    known_versions = actual_ver | variants(album) | variants(" ".join(tags.get("version", [])))
    expected_versions = set(expected.version)
    expected_detail = version_detail(expected.title)
    actual_detail = version_detail(title)
    isrc = {re.sub(r"[^A-Z0-9]", "", value.upper()) for value in tags.get("isrc", [])}
    expected_isrc = {re.sub(r"[^A-Z0-9]", "", value.upper()) for value in expected.isrc}
    mbid = {value.casefold() for key in ("musicbrainztrackid", "musicbrainzrecordingid") for value in tags.get(key, [])}
    recording_id = expected.catalog_id.casefold() if expected.source == "MusicBrainz" else None
    id_match = bool(isrc & expected_isrc or recording_id in mbid)
    marks = []
    if title and norm(actual_base) != norm(title_parts(expected.title)[0]):
        marks.append("название")
    if artist and norm(artist) != norm(expected.artist):
        marks.append("исполнитель")
    if abs(audio.seconds - expected.seconds) > 2.5:
        marks.append("длительность")
    if known_versions - expected_versions - {"studio"} or "studio" in known_versions and (
            expected_versions & {"live", "demo", "remix"}):
        marks.append("версия")
    if expected_isrc and isrc and not isrc & expected_isrc:
        marks.append("ISRC")
    if recording_id and mbid and recording_id not in mbid:
        marks.append("MusicBrainz Recording ID")
    if actual_detail and not contains(f"{expected.title} {expected.album} {expected.note}", actual_detail):
        marks.append("издание версии")
    same_album = norm(album_title(album)) == norm(album_title(expected.album))
    positional_note = []
    if same_album:
        if expected.disc and audio.disc and expected.disc != audio.disc:
            position = (expected.disc, expected.track)
            if (not candidate.cue and candidate.basis == "release_tracklist"
                    and audio.disc == 1 and audio.number == expected.track
                    and disc_rip_position(candidate.member.path) == position):
                positional_note.append(f"путь и каталог указывают диск {expected.disc}, "
                                       f"диск {audio.disc} в теге относится к отдельному рипу")
            else:
                marks.append("номер диска")
        if expected.track and audio.number and expected.track != audio.number:
            marks.append("номер трека")
    if marks:
        return "rejected", marks, audio
    if reference:
        try:
            if fingerprint_matches(path, reference):
                return "confirmed", ["длительность и акустический отпечаток доверенного эталона", *positional_note], audio
        except (OSError, ValueError, KeyError, subprocess.SubprocessError):
            return "needs_review", ["не удалось вычислить акустический отпечаток"], audio
        return "needs_review", ["отпечаток не совпал с доверенным эталоном"], audio
    if not title or not artist:
        return "needs_review", ["в файле отсутствует тег названия или исполнителя"], audio
    if expected_versions - known_versions and not id_match:
        return "needs_review", ["версия не подтверждена тегами или идентификатором"], audio
    if expected_detail and not id_match:
        has_detail = contains(f"{title} {album} {' '.join(tags.get('version', []))}", expected_detail)
        if not has_detail and not (same_album and edition_covers_detail(expected, expected_detail)):
            return "needs_review", ["вариант версии не подтверждён тегами или идентификатором"], audio
    if id_match and same_album:
        return "confirmed", ["совпали ISRC или MBID, исполнитель, название, издание и длительность",
                             *positional_note], audio
    if same_album and candidate.basis in {"release_tracklist", "cue_image"}:
        return "confirmed", ["каталог, трек-лист, теги и длительность", *positional_note], audio
    return "needs_review", ["издание или трек-лист не подтверждены"], audio


def audit(operation, path, reason):
    log = Path(os.environ.get("HOMEMUSIC_WORKER_AUDIT", PROJECT.parent / "CHANGELOG.md"))
    with log.open("a") as out:
        from datetime import datetime
        safe_path = str(path).replace("\n", "\\n").replace("\r", "\\r")
        out.write(f"{datetime.now().astimezone().isoformat(timespec='seconds')} | {operation} | {safe_path} | {reason}\n")


def save_report(directory, report):
    (directory / "match.json").write_text(json.dumps(report, ensure_ascii=False, indent=2) + "\n")


def identity_receipt(candidate):
    return {"recording": asdict(candidate.recording), "release": asdict(candidate.release),
            "torrent_path": candidate.member.path, "selection_basis": candidate.basis, "cue_image": candidate.cue,
            "infohash": str(candidate.info.info_hashes().get_best()),
            **({"cue_path": candidate.cue_path} if candidate.cue_path else {})}


def candidate_sidecar(candidate):
    if candidate.cue and candidate.cue_path:
        sidecar = cue_sidecar(members(candidate.info), candidate.member)
        if sidecar and sidecar.path == candidate.cue_path:
            return sidecar
    return None


class FlacSearch:
    def __init__(self, *, api=None, catalog=None, output=RESULTS, route=None, references=None):
        self.api = api or Marauder()
        self.catalog = catalog or Catalog()
        self.output = output
        self.route = route or (lambda: DirectRoute(os.environ.get("HOMEMUSIC_TORRENT_INTERFACE", "wlan0")))
        self.references = references or {}
        self.cancel = threading.Event()

    def release_info(self, release, timeout=22):
        if self.cancel.is_set():
            raise ValueError("Поиск отменён.")
        self.ensure_output()
        blob = self.api.metainfo(release)
        with tempfile.TemporaryDirectory(prefix=".index-", dir=self.output) as directory:
            root = Path(directory)
            audit("CREATE", root, "Временная папка для metainfo")
            try:
                return metadata(blob, root, self.route(), self.cancel, timeout=timeout)
            finally:
                cleanup_log(root)

    def find_releases(self, recording, status=lambda _message: None, *, exhaustive=False, remembered=(),
                      search=True, codec="flac", inspect_recordings=()):
        base, _ = title_parts(recording.title)
        variant = " live" if "live" in recording.version else ""
        track_query = f"{recording.artist} {base}{variant} {codec.upper()}"
        album_query = f"{recording.artist} {album_title(recording.album)} {codec.upper()}"
        artist_query = f"{recording.artist} {codec.upper()}"
        queries = (album_query, artist_query, track_query) if inspect_recordings else (track_query, album_query, artist_query)
        targets = inspect_recordings or (recording,)
        releases = set()
        candidates = []
        failures = []

        def inspect(release):
            if self.cancel.is_set():
                raise ValueError("Поиск отменён.")
            if release.topic in releases:
                return
            releases.add(release.topic)
            status(f"Проверяем список файлов ({len(releases)})…")
            try:
                info = self.release_info(release)
                for target in targets:
                    candidates.extend(release_candidates(info, release, target, codec))
            except TrackerUnavailable:
                raise
            except TransferStopped as exc:
                if exc.details.get("result") != "verified":
                    raise TrackerUnavailable(str(exc)) from exc
                failures.append(str(exc))
            except (ValueError, RuntimeError, OSError) as exc:
                failures.append(str(exc) if isinstance(exc, ValueError) else "Список файлов недоступен.")

        for release in remembered:
            inspect(release)
        last = 0
        for query in dict.fromkeys(queries) if search else ():
            status("Ищем раздачи RuTracker…")
            delay = 2.15 - (time.monotonic() - last)
            if self.cancel.wait(max(0, delay)):
                raise ValueError("Поиск отменён.")
            try:
                hits = self.api.search(query)
            except TrackerUnavailable:
                if candidates:
                    break
                raise
            except ValueError as exc:
                raise TrackerUnavailable("Не удалось выполнить поиск RuTracker.") from exc
            finally:
                last = time.monotonic()
            matching = [hit for hit in hits if contains(hit.title, recording.artist)]
            matching.sort(key=lambda hit: (
                not contains(hit.title, album_title(recording.album)), not contains(hit.title, base),
                not bool(re.search(r"discography|дискограф", hit.title, re.I)), -hit.seeders))
            filtered = [release for release in matching if release.topic not in releases]
            for release in filtered[:3]:
                inspect(release)
            if not exhaustive and any(candidate.basis == "release_tracklist" for candidate in candidates):
                break
        if not candidates:
            if failures:
                # A stale remembered topic should still allow a fresh search.
                error = TrackerUnavailable if search else ValueError
                raise error(f"Не удалось получить список файлов RuTracker. {failures[0]}")
            raise ValueError(f"Подходящий {codec.upper()} в просмотренных раздачах не найден.")
        return candidates

    def ensure_output(self):
        if not self.output.exists():
            try:
                self.output.mkdir(parents=True)
            except FileExistsError:
                return
            audit("CREATE", self.output, "Результаты изолированного прототипа RuTracker")

    def preview_recording(self, recording):
        if recording.preview_id or recording.source == "iTunes":
            return recording
        title, _ = title_parts(recording.title)
        try:
            rows = self.catalog.lookup(Query(title, recording.artist, recording.version))
        except ValueError:
            return recording
        expected = set(recording.version) - {"studio"}
        for row in rows:
            if ((row.preview_id or row.source == "iTunes")
                    and norm(album_title(row.album)) == norm(album_title(recording.album))
                    and set(row.version) - {"studio"} == expected
                    and abs(row.seconds - recording.seconds) <= 2.5):
                return row
        return recording

    def get(self, candidate, status=lambda _message: None, cue_text=None, transfer=fetch, telemetry=None, retain=None):
        self.ensure_output()
        report = identity_receipt(candidate)
        codec = PurePosixPath(candidate.member.path).suffix.casefold().lstrip(".")
        report["codec"] = codec
        route = self.route()
        with tempfile.TemporaryDirectory(prefix=".transfer-", dir=self.output) as scratch:
            root = Path(scratch)
            audit("CREATE", root, "Временная папка выборочной передачи")
            try:
                sidecar = candidate_sidecar(candidate) if not cue_text else None
                status("Проверяем прямой маршрут BitTorrent…")
                files_label = "FLAC и CUE" if sidecar else codec.upper()
                source, stats = transfer(candidate.info, candidate.member, root, route, self.cancel,
                                         lambda done, total: status(f"Загрузка {files_label} · {done * 100 // total}%"),
                                         **({"sidecar": sidecar} if sidecar else {}),
                                         **({"telemetry": telemetry} if telemetry else {}))
                report.update(stats)
                return self.verify_download(source, root, candidate, report, sidecar, status, cue_text,
                                            retain)
            except (ValueError, OSError, RuntimeError) as exc:
                self.failed_download(report, route, exc)
            finally:
                cleanup_log(root)

    def verify_download(self, source, root, candidate, report, sidecar, status, cue_text=None,
                        retain=None, *, slice_dir=None):
        codec = report["codec"]
        status(f"Проверяем {codec.upper()} и совпадение записи…")
        if candidate.cue:
            sliced = (slice_dir or root) / "cue-track.flac"
            external = root / sidecar.path if sidecar else None
            cue_source, bounds = cut_candidate(source, sliced, candidate, cue_text, external)
            report["cue"] = {k: v for k, v in asdict(bounds).items() if k != "track"}
            report["cue"]["source"] = cue_source
            source = sliced
        key = candidate.recording.catalog_id
        reference = self.references.get(key)
        outcome, checks, audio = verify_identity(source, candidate, reference)
        duration_delta = audio.seconds - candidate.recording.seconds
        offset_only = outcome == "rejected" and checks == ["длительность"] and abs(duration_delta) <= 3.0
        if (outcome == "needs_review" or offset_only) and not reference:
            status("Сверяем акустический отпечаток с превью каталога…")
            comparison = verify_catalog_preview(source, self.preview_recording(candidate.recording), slice_dir or root)
            if comparison and (not offset_only or comparison["bit_error_fraction"] <= 0.10):
                outcome = "confirmed"
                if offset_only:
                    checks = [f"отпечаток официального превью iTunes, разница длительности {duration_delta:+.2f} с"]
                else:
                    checks.append("длительность и акустический отпечаток официального превью iTunes")
                report["fingerprint"] = comparison
        report.update(status=outcome, checks=checks, decode="passed", audio=track_info(audio))
        if codec == "flac":
            report["flac_decode"] = "passed"
        if outcome == "rejected":
            if "длительность" in checks:
                checks = [f"длительность {audio.seconds:.1f} с, ожидалось {candidate.recording.seconds:.1f} с"
                          if check == "длительность" else check for check in checks]
            raise ValueError("Расхождение: " + ", ".join(checks) + ".")
        report.update(sha256=digest(source))
        if retain and outcome == "confirmed":
            try:
                report["retained_for_seeding"] = retain(root, candidate, sidecar)
            except (ValueError, OSError, RuntimeError):
                report["retained_for_seeding"] = False
        return self.finish(report, source)

    def failed_download(self, report, route, exc):
        codec = report["codec"]
        if isinstance(exc, TransferStopped):
            details = exc.details
            report.update(details if "route" in details else {"route": details})
        if isinstance(exc, InvalidFlac):
            report["decode"] = "failed"
            if codec == "flac":
                report["flac_decode"] = "failed"
        report.setdefault("status", "stopped")
        report.setdefault("route", route.report("not_started"))
        report["problem"] = str(exc) if isinstance(exc, ValueError) else "Не удалось получить или проверить FLAC."
        self.finish(report)
        raise ValueError(report["problem"]) from exc

    def finish(self, report, source=None):
        with tempfile.TemporaryDirectory(prefix=".receipt-", dir=self.output) as scratch:
            root = Path(scratch)
            audit("CREATE", root, "Подготовка атомарной публикации результата")
            try:
                if source:
                    output = root / f"track.{report.get('codec', 'flac')}"
                    shutil.copyfile(source, output)
                    if digest(output) != report["sha256"]:
                        raise ValueError("Контрольная сумма меняется при публикации FLAC.")
                save_report(root, report)
                dest = self.output / f"{report['release']['topic']}-{root.name.removeprefix('.receipt-')}"
                for path in root.iterdir():
                    audit("CREATE", path, "Подготовлен файл результата")
                publish(root, dest)
                for path in dest.iterdir():
                    audit("MOVE", path, f"Опубликовано из {root / path.name}")
                audit("MOVE", dest, f"Опубликовано из {root}")
                return dest, report
            finally:
                if root.exists():
                    cleanup_log(root)


def cue_image_tracks(text, image_path):
    tracks = cue_tracks(text)
    file_name = PurePosixPath(tracks[0].file_name)
    image = PurePosixPath(image_path)
    if (file_name.suffix.casefold() not in {".flac", ".wav"}
            or unicodedata.normalize("NFC", file_name.stem).casefold()
            != unicodedata.normalize("NFC", image.stem).casefold()):
        raise ValueError("CUE относится к другому FLAC-образу.")
    return tracks


def matching_cue(text, candidate):
    expected = candidate.recording
    disc = image_disc(candidate.member.path)
    if disc and expected.disc and disc != expected.disc:
        raise ValueError("Диск FLAC-образа не соответствует выбранной записи.")
    tracks = cue_image_tracks(text, candidate.member.path)
    matching = [i for i, track in enumerate(tracks)
                if norm(title_parts(track.title)[0]) == norm(title_parts(expected.title)[0])
                and (not track.artist or norm(track.artist) == norm(expected.artist))
                and (not expected.track or expected.track == track.number)]
    if len(matching) != 1:
        raise ValueError("В CUE нет однозначной границы для выбранного трека.")
    return matching[0]


def read_cue(path):
    with path.open("rb") as file:
        raw = file.read(MAX_CUE_BYTES + 1)
    if len(raw) > MAX_CUE_BYTES:
        raise ValueError("Файл CUE превышает 64 КиБ.")
    if raw.startswith((b"\xff\xfe", b"\xfe\xff")):
        return raw.decode("utf-16")
    try:
        return raw.decode("utf-8-sig")
    except UnicodeDecodeError:
        return raw.decode("cp1251")


def cut_candidate(source, sliced, candidate, cue_text, external):
    choices = []
    if cue_text:
        choices.append(("provided", lambda: cue_text))
    if external is not None:
        choices.append(("torrent_sidecar", lambda: read_cue(external)))
    choices.append(("embedded", lambda: embedded_cue(source)))
    failure = None
    for kind, read in choices:
        try:
            text = read()
            if text:
                return kind, cut_track(source, text, matching_cue(text, candidate), sliced)
        except (ValueError, OSError, subprocess.SubprocessError) as exc:
            if failure is None:
                failure = exc
    if failure:
        raise failure
    raise ValueError("Для этого образа не найдена разметка CUE.")


def cleanup_log(root):
    for path in sorted(root.rglob("*"), reverse=True):
        if path.is_file() or path.is_dir():
            audit("CREATE", path, "Временные данные торрент-клиента или проверки")
            audit("DELETE", path, "Очистка временных данных прототипа")
    audit("DELETE", root, "Очистка временной папки прототипа")
