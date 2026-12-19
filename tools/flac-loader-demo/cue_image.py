import os
import re
import subprocess
import tempfile
from dataclasses import dataclass
from pathlib import Path


_CUE_FPS = 75
_TIMEOUT = 300
_RAW = ("--force-raw-format", "--endian=little", "--sign=signed")


@dataclass(frozen=True)
class CueTrack:
    number: int
    title: str
    artist: str
    file_name: str
    start_frame: int
    end_frame: int | None
    album: str
    album_artist: str


@dataclass(frozen=True)
class CueCut:
    track: CueTrack
    start_sample: int
    end_sample: int
    sample_rate: int
    channels: int
    bits_per_sample: int
    pcm_sha256: str


def _cue_value(value: str) -> str:
    if '"' not in value:
        return value
    if len(value) >= 2 and value[0] == value[-1] == '"' and '"' not in value[1:-1]:
        return value[1:-1]
    raise ValueError("Неверные кавычки в CUE.")


def _cue_frame(value: str) -> int:
    match = re.fullmatch(r"([0-9]{2,6}):([0-5][0-9]):([0-7][0-9])", value)
    if not match or int(match[3]) >= _CUE_FPS:
        raise ValueError("Неверное время индекса CUE.")
    minutes, seconds, frames = map(int, match.groups())
    return (minutes * 60 + seconds) * _CUE_FPS + frames


def cue_tracks(text: str) -> list[CueTrack]:
    """Parse a single-image audio CUE. Track ranges meet at INDEX 01."""
    if "\0" in text:
        raise ValueError("CUE содержит нулевой байт.")
    file_name = None
    album: dict[str, str] = {}
    entries: list[tuple[int, dict[str, str], dict[int, int]]] = []
    last_frame = -1
    for line in text.removeprefix("\ufeff").splitlines():
        parts = line.split(maxsplit=1)
        if not parts:
            continue
        command = parts[0].upper()
        value = parts[1].strip() if len(parts) == 2 else ""
        if command in {"REM", "CATALOG", "CDTEXTFILE", "FLAGS", "ISRC", "SONGWRITER"}:
            continue
        if command == "FILE":
            match = re.fullmatch(r'("[^"]+"|[^"\s]+)\s+(WAVE|FLAC)', value, re.IGNORECASE)
            if file_name is not None or not match:
                raise ValueError("Поддерживается CUE с одним аудиообразом WAVE или FLAC.")
            file_name = _cue_value(match[1])
            if file_name in {".", ".."} or any(char in file_name for char in "/\\:"):
                raise ValueError("В FILE требуется имя образа без пути.")
        elif command == "TRACK":
            match = re.fullmatch(r"([0-9]{2})\s+AUDIO", value, re.IGNORECASE)
            previous = entries[-1][0] if entries else 0
            if not file_name or not match or int(match[1]) <= previous:
                raise ValueError("CUE должен содержать упорядоченные записи TRACK AUDIO после FILE.")
            entries.append((int(match[1]), {}, {}))
        elif command in {"TITLE", "PERFORMER"}:
            tags = entries[-1][1] if entries else album
            if command in tags:
                raise ValueError(f"В CUE повторяется {command}.")
            tags[command] = _cue_value(value)
        elif command == "INDEX":
            match = re.fullmatch(r"([0-9]{2})\s+(\S+)", value)
            if not match or not entries:
                raise ValueError("В CUE требуется индекс внутри TRACK AUDIO.")
            index = int(match[1])
            frame = _cue_frame(match[2])
            indexes = entries[-1][2]
            if (index <= max(indexes, default=-1) or frame < last_frame
                    or (frame == last_frame and index != 1)):
                raise ValueError("Индексы CUE должны идти по порядку.")
            indexes[index] = frame
            last_frame = frame
        else:
            raise ValueError(f"Неподдерживаемая директива CUE: {command}.")

    if not file_name or not entries or any(1 not in indexes for _, _, indexes in entries):
        raise ValueError("CUE должен содержать FILE и INDEX 01 для каждого трека.")
    starts = [indexes[1] for _, _, indexes in entries]
    if any(start >= end for start, end in zip(starts, starts[1:])):
        raise ValueError("Начала треков CUE должны строго возрастать.")
    return [
        CueTrack(number, tags.get("TITLE", ""), tags.get("PERFORMER", album.get("PERFORMER", "")),
                 file_name, starts[position], starts[position + 1] if position + 1 < len(starts) else None,
                 album.get("TITLE", ""), album.get("PERFORMER", ""))
        for position, (number, tags, _) in enumerate(entries)
    ]


def _checked(result: subprocess.CompletedProcess) -> bytes:
    if result.returncode:
        lines = result.stderr.decode(errors="replace").strip().splitlines()
        raise ValueError(lines[-1] if lines else f"{result.args[0]}: код {result.returncode}")
    return result.stdout


def _run(*command: str | Path, cwd: Path | None = None) -> bytes:
    return _checked(subprocess.run(command, cwd=cwd, capture_output=True, timeout=_TIMEOUT, check=False))


def _pipe(source: tuple[str | Path, ...], target: tuple[str | Path, ...]) -> bytes:
    with subprocess.Popen(source, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL) as reader:
        try:
            assert reader.stdout is not None
            with reader.stdout:
                result = subprocess.run(
                    target, stdin=reader.stdout, capture_output=True, timeout=_TIMEOUT, check=False,
                )
            output = _checked(result)
            if reader.wait(timeout=_TIMEOUT):
                raise ValueError("Декодирование исходного PCM завершилось ошибкой.")
            return output
        finally:
            if reader.poll() is None:
                reader.kill()


def embedded_cue(image: Path) -> str | None:
    """Read a Vorbis CUESHEET tag or export the native FLAC CUESHEET block."""
    image = image.absolute()
    tag = _run("metaflac", "--no-utf8-convert", "--show-tag=CUESHEET", image)
    if tag:
        return tag.decode("utf-8").split("=", 1)[1]
    if not _run("metaflac", "--list", "--block-type=CUESHEET", image):
        return None
    exported = _run("metaflac", "--export-cuesheet-to=-", "--", image.name, cwd=image.parent).decode("utf-8")
    rate = int(_run("metaflac", "--show-sample-rate", image))

    def as_cue_time(match: re.Match[str]) -> str:
        # metaflac exports non-CD native CUE indexes as absolute FLAC sample counts.
        frame, remainder = divmod(int(match[2]) * _CUE_FPS, rate)
        if remainder:
            raise ValueError("Встроенный индекс FLAC не соответствует целому кадру CUE.")
        seconds, frames = divmod(frame, _CUE_FPS)
        minutes, seconds = divmod(seconds, 60)
        return f"{match[1]}{minutes:02d}:{seconds:02d}:{frames:02d}"

    return re.sub(r"^(\s*INDEX[ \t]+[0-9]{2}[ \t]+)([0-9]{1,20})[ \t]*$",
                  as_cue_time, exported, flags=re.MULTILINE)


def _stream_info(path: Path) -> tuple[int, int, int, int]:
    sample_rate, channels, bits, samples = map(int, _run(
        "metaflac", "--show-sample-rate", "--show-channels", "--show-bps", "--show-total-samples", path,
    ).splitlines())
    return sample_rate, channels, bits, samples


def _raw_command(path: Path, *limits: str) -> tuple[str | Path, ...]:
    return ("flac", "--silent", "--decode", "--stdout", *_RAW, *limits, path)


def _pcm_digest(source: tuple[str | Path, ...]) -> str:
    return _pipe(source, ("sha256sum",)).decode("ascii").split()[0]


def _signature(path: Path) -> tuple[int, int, int, int, int]:
    state = path.stat()
    return state.st_dev, state.st_ino, state.st_size, state.st_mtime_ns, state.st_ctime_ns


def cut_track(image: Path, cue_text: str, selected_index: int, output: Path) -> CueCut:
    """Publish a verified FLAC cut at a new path and return its exclusive sample bounds."""
    tracks = cue_tracks(cue_text)
    if not 0 <= selected_index < len(tracks):
        raise ValueError("Выбранного трека нет в CUE.")
    track = tracks[selected_index]
    image, output = image.absolute(), output.absolute()
    before = _signature(image)
    sample_rate, channels, bits, image_samples = _stream_info(image)
    if bits not in {8, 16, 24, 32} or sample_rate <= 0 or image_samples <= 0:
        raise ValueError("FLAC должен содержать известное число отсчётов PCM глубиной 8, 16, 24 или 32 бита.")
    starts = []
    for entry in tracks:
        sample, remainder = divmod(entry.start_frame * sample_rate, _CUE_FPS)
        if remainder or sample >= image_samples:
            raise ValueError("Граница CUE должна точно совпадать с отсчётом внутри FLAC.")
        starts.append(sample)
    start_sample = starts[selected_index]
    end_sample = starts[selected_index + 1] if selected_index + 1 < len(starts) else image_samples
    sample_count = end_sample - start_sample

    _run("flac", "--silent", "--test", image)
    source = _raw_command(image, f"--skip={start_sample}", f"--until={end_sample}")
    tags = {"TRACKNUMBER": str(track.number), "TITLE": track.title, "ARTIST": track.artist,
            "ALBUM": track.album, "ALBUMARTIST": track.album_artist}
    with tempfile.TemporaryDirectory(prefix=".cue-cut-", dir=output.parent) as stage:
        staged = Path(stage) / "track.flac"
        _pipe(source, (
            "flac", "--silent", "--verify", "--no-utf8-convert", *_RAW,
            f"--channels={channels}", f"--bps={bits}", f"--sample-rate={sample_rate}",
            f"--input-size={sample_count * channels * (bits // 8)}",
            *(f"--tag={name}={value}" for name, value in tags.items() if value),
            "--output-name", staged, "-",
        ))
        if _stream_info(staged) != (sample_rate, channels, bits, sample_count):
            raise ValueError("Формат или число отсчётов вырезанного FLAC не соответствует исходному диапазону.")
        pcm_sha256 = _pcm_digest(_raw_command(staged))
        if pcm_sha256 != _pcm_digest(source):
            raise ValueError("Декодированный PCM вырезанного FLAC отличается от исходного диапазона.")
        if _signature(image) != before:
            raise ValueError("Образ FLAC изменился во время обработки.")
        os.link(staged, output)
    return CueCut(track, start_sample, end_sample, sample_rate, channels, bits, pcm_sha256)
