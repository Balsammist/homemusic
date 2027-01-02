"""Run the GTK/GStreamer example against a temporary WAV and the same bytes over HTTP."""

import argparse
import subprocess
import tempfile
from pathlib import Path

from fixture_backend import backend


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("probe", type=Path)
    args = parser.parse_args()
    binary = args.probe.resolve(strict=True)
    with tempfile.TemporaryDirectory(prefix="HomeMusic ") as temp, backend() as (fixture, url):
        sample = Path(temp) / "Проверка звука.wav"
        sample.write_bytes(fixture.audio)
        path = "/fixture/audio.wav"
        subprocess.run([binary, sample, url + path], check=True, timeout=110)
        requests = [r for r in fixture.requests if r["method"] == "GET" and r["path"] == path]
        if not requests or any(r["status"] not in (200, 206) for r in requests):
            raise RuntimeError("Probe did not fetch the HTTP fixture")
        print("HTTP GET", [r["status"] for r in requests])


if __name__ == "__main__":
    main()
