import ctypes
import errno
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import tempfile
from dataclasses import dataclass
from urllib.parse import unquote, urlsplit


@dataclass
class Track:
    source: Path
    relative: Path
    title: str
    artist: str
    album: str
    album_artist: str
    disc: int | None
    number: int | None
    hz: int
    bits: int
    channels: int
    seconds: float
    embedded_cover: bool
    signature: tuple[int, int, int, int, int]


@dataclass
class Album:
    tracks: list[Track]
    title: str
    artist: str
    source_root: Path | None
    sidecar: Path | None
    embedded: Track | None
    errors: list[str]


def command(*args):
    result = subprocess.run(args, capture_output=True, timeout=300)
    if result.returncode:
        detail = result.stderr.decode(errors="replace").strip().splitlines()
        raise ValueError(detail[-1] if detail else f"{args[0]}: код {result.returncode}")
    return result.stdout


def tag_number(value):
    first = value.split("/", 1)[0].strip()
    if first.isascii() and first.isdecimal() and len(first) <= 6:
        return int(first) or None
    return None


def natural(path):
    parts = re.split(r"([0-9]+)", path.as_posix().casefold())
    return tuple(int(p) if i % 2 else p for i, p in enumerate(parts))


def signature(path):
    state = path.stat()
    return state.st_dev, state.st_ino, state.st_size, state.st_mtime_ns, state.st_ctime_ns


def probe(path, relative, codec="flac"):
    before = signature(path)
    with path.open("rb") as handle:
        if codec == "flac" and handle.read(4) != b"fLaC":
            raise ValueError("файл не содержит заголовок FLAC")
    data = json.loads(command(
        "ffprobe", "-v", "error", "-of", "json", "-show_entries",
        "format=duration:format_tags:stream=codec_name,codec_type,sample_rate,channels,bits_per_raw_sample,duration"
        ":stream_disposition=attached_pic", "-i", path,
    ))
    streams = data.get("streams", [])
    stream = next((s for s in streams if s.get("codec_type") == "audio" and s.get("codec_name") == codec), None)
    if not stream:
        raise ValueError(f"аудиопоток {codec.upper()} не найден")
    tags = {k.casefold().replace(" ", "").replace("_", ""): str(v).strip()
            for k, v in data.get("format", {}).get("tags", {}).items()}
    embedded = any(s.get("disposition", {}).get("attached_pic") for s in streams)
    if signature(path) != before:
        raise ValueError("файл изменился во время чтения, выберите его заново")
    return Track(
        path, relative, tags.get("title") or path.stem, tags.get("artist", ""),
        tags.get("album", ""), tags.get("albumartist", ""), tag_number(tags.get("disc", tags.get("discnumber", ""))),
        tag_number(tags.get("track", tags.get("tracknumber", ""))), int(stream.get("sample_rate", 0)),
        int(stream.get("bits_per_raw_sample") or 0), int(stream.get("channels", 0)),
        float(stream.get("duration") or data.get("format", {}).get("duration") or 0), embedded, before,
    )


def scan(paths):
    paths = list(dict.fromkeys(p.resolve(strict=True) for p in paths))
    root = paths[0] if len(paths) == 1 and paths[0].is_dir() else None
    if root:
        files = sorted((p for p in root.rglob("*")
                        if p.suffix.casefold() == ".flac" and not p.is_symlink() and p.is_file()), key=natural)
    else:
        files = paths
    if not files:
        raise ValueError("В выбранной папке нет файлов FLAC.")

    tracks = []
    errors = []
    for path in files:
        try:
            if not path.is_file() or path.suffix.casefold() != ".flac":
                raise ValueError("выберите файл FLAC")
            relative = path.relative_to(root) if root else Path(path.name)
            tracks.append(probe(path, relative))
        except (ValueError, OSError, subprocess.SubprocessError) as exc:
            errors.append(f"{path.name} — {exc}")

    if not tracks:
        raise ValueError("\n".join(errors))
    tracks.sort(key=lambda t: (t.disc or 1, t.number is None, t.number or 0, natural(t.relative)))
    if len({t.relative for t in tracks}) != len(tracks):
        errors.append("Есть одинаковые имена файлов. Выберите общую папку альбома.")
    albums = {t.album.casefold(): t.album for t in tracks if t.album}
    artists = {t.album_artist.casefold(): t.album_artist for t in tracks if t.album_artist}
    if len(albums) > 1 or len(artists) > 1:
        errors.append("В файлах указаны разные релизы. Выберите треки одного альбома.")

    names = {t.artist.casefold(): t.artist for t in tracks if t.artist}
    title = next(iter(albums.values()), root.name if root else "")
    artist = next(iter(artists.values()), next(iter(names.values())) if len(names) == 1 else "")
    directories = [root] if root else list(dict.fromkeys(t.source.parent for t in tracks))
    cover_names = {f"{stem}.{ext}": i for i, stem in enumerate(("cover", "folder", "front", "album"))
                   for ext in ("jpg", "jpeg", "png", "webp")}
    cover_candidates = [
        p for directory in directories for p in directory.iterdir()
        if p.name.casefold() in cover_names and not p.is_symlink() and p.is_file()
    ]
    sidecar = min(cover_candidates, key=lambda p: (cover_names[p.name.casefold()], natural(p)), default=None)
    embedded = next((t for t in tracks if t.embedded_cover), None)
    return Album(tracks, title, artist, root, sidecar, embedded, errors)


def track_info(track):
    return {
        "file": track.relative.as_posix(), "title": track.title, "artist": track.artist,
        "disc": track.disc, "track": track.number, "sample_rate_hz": track.hz,
        "bits": track.bits, "channels": track.channels, "duration_s": track.seconds,
        "embedded_cover": track.embedded_cover,
    }


def receipt(album, title, artist):
    return {"title": title, "album_artist": artist, "tracks": [track_info(t) for t in album.tracks]}


def digest(path):
    with path.open("rb") as handle:
        return hashlib.file_digest(handle, "sha256").hexdigest()


def copy_verified(source, destination):
    destination.parent.mkdir(parents=True, exist_ok=True)
    with source.open("rb") as origin, destination.open("xb") as output:
        shutil.copyfileobj(origin, output, length=1024 * 1024)
    sha = digest(destination)
    if sha != digest(source):
        raise ValueError(f"Не совпала SHA-256 для {source.name}.")
    return sha


def publish(source, destination):
    # The demo runs on Linux. RENAME_NOREPLACE atomically claims the destination
    # without overwriting an existing album, including an empty directory.
    rename = ctypes.CDLL(None, use_errno=True).renameat2
    rename.argtypes = [ctypes.c_int, ctypes.c_char_p, ctypes.c_int, ctypes.c_char_p, ctypes.c_uint]
    rename.restype = ctypes.c_int
    if rename(-100, os.fsencode(source), -100, os.fsencode(destination), 1):
        error = ctypes.get_errno()
        if error == errno.EEXIST:
            raise ValueError(f"Папка «{destination.name}» уже существует. Выберите другое место.")
        raise OSError(error, os.strerror(error), destination)


def export(album, title, artist, parent):
    if album.errors:
        raise ValueError("\n".join(album.errors))
    title, artist = title.strip(), artist.strip()
    if not title or not artist:
        raise ValueError("Укажите название релиза и исполнителя альбома.")
    parent = parent.resolve()
    if not parent.is_dir() or album.source_root and parent.is_relative_to(album.source_root):
        raise ValueError("Выберите существующую папку вне исходного альбома.")
    name = re.sub(r"[/\\\x00-\x1f]", " ", f"{artist} — {title}").strip(" .")
    while len(name.encode()) > 220:
        name = name[:-1]
    destination = parent / name
    if destination.exists() or destination.is_symlink():
        raise ValueError(f"Папка «{destination.name}» уже существует. Выберите другое место.")
    data = receipt(album, title, artist)
    with tempfile.TemporaryDirectory(prefix=".flac-import-", dir=parent) as temporary:
        stage = Path(temporary) / "album"
        stage.mkdir()
        for track, entry in zip(album.tracks, data["tracks"], strict=True):
            copy = stage / track.relative
            if signature(track.source) != track.signature:
                raise ValueError(f"Файл {track.source.name} изменился. Выберите альбом заново.")
            entry["sha256"] = copy_verified(track.source, copy)
            if signature(track.source) != track.signature:
                raise ValueError(f"Файл {track.source.name} изменился во время копирования.")
            command("flac", "--test", "--silent", "--", copy)
        if album.sidecar:
            data["cover"] = {
                "file": album.sidecar.name,
                "sha256": copy_verified(album.sidecar, stage / album.sidecar.name),
            }
        elif album.embedded:
            data["cover"] = {"embedded_in": album.embedded.relative.as_posix()}
        with (stage / "import.json").open("x", encoding="utf-8") as handle:
            json.dump(data, handle, ensure_ascii=False, indent=2)
            handle.write("\n")
        publish(stage, destination)
    return destination


def download(url, parent):
    address = urlsplit(url)
    loopback = address.scheme == "http" and address.hostname in {"127.0.0.1", "::1"}
    if (address.username is not None or address.password is not None or not address.hostname
            or any(ord(char) <= 32 or ord(char) == 127 for char in url)):
        raise ValueError("Укажите прямой HTTPS-адрес FLAC без логина и пароля.")
    if address.scheme != "https" and not loopback:
        raise ValueError("Для загрузки FLAC требуется HTTPS.")
    name = Path(unquote(address.path)).name
    if (not name.casefold().endswith(".flac") or len(os.fsencode(name)) > 220
            or any(ord(char) < 32 or char == "\\" for char in name)):
        raise ValueError("Укажите прямой адрес файла с расширением .flac.")

    parent.mkdir(parents=True, exist_ok=True)
    target = parent / name
    if target.exists() or target.is_symlink():
        raise ValueError(f"Файл «{name}» уже загружен. Выберите его в окне.")

    with tempfile.TemporaryDirectory(prefix=".flac-download-", dir=parent) as temporary:
        pending = Path(temporary) / name
        route = ["--noproxy", "*", "--proto", "=http"] if loopback else [
            "--proxy", "http://127.0.0.1:2080", "--noproxy", "",
            "--proto", "=https", "--proto-redir", "=https", "--location", "--max-redirs", "5",
        ]
        command("curl", "-q", "--globoff", "--silent", "--show-error", "--fail", "--connect-timeout", "10",
                "--max-time", "240", "--max-filesize", str(2 * 1024**3), *route, "--output", pending,
                "--url", url)
        probe(pending, Path(name))
        command("flac", "--test", "--silent", "--", pending)
        publish(pending, target)
    return target
