"""Replay two trusted Hub source trees on Linux using the same isolated wave tests."""

import argparse
import hashlib
import json
import shlex
import shutil
import subprocess
import sys
import tempfile
from itertools import zip_longest
from pathlib import Path

TESTS = Path(__file__).resolve().parents[1] / "hub/tests"
CASES = (
    "openapi.json",
    "wave-inputs.json",
    "wave-presets.json",
    "wave-vocal.json",
    "wave-offers.json",
    *(
        f"{model}-{case}.json"
        for model in ("v1", "v2")
        for case in ("normal", "discover", "favorites", "cancel", "items")
    ),
)


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def record(source, output):
    output.mkdir()
    with tempfile.TemporaryDirectory() as work:
        root = Path(work)
        for name, folder in (("app", source / "app"), ("migrations", source / "migrations"), ("tests", TESTS)):
            shutil.copytree(folder, root / name, ignore=shutil.ignore_patterns("__pycache__", "static", "*.pyc"))
        for name in ("alembic.ini", "pyproject.toml", "uv.lock"):
            shutil.copyfile(source / name, root / name)
        inputs = {str(p.relative_to(root)): digest(p) for p in sorted(root.rglob("*")) if p.is_file()}
        (output / "inputs.json").write_text(json.dumps(inputs, indent=2), encoding="utf-8")
        run = subprocess.run(
            [
                "unshare",
                "-Urn",
                "sh",
                "-ec",
                'ip link set lo up; exec "$@"',
                "replay",
                sys.executable,
                "-m",
                "pytest",
                "-q",
                "--tb=short",
                "--basetemp=results",
                "tests/test_wave_replay.py",
            ],
            cwd=root,
            env={
                "HOME": work,
                "PATH": f"{Path(sys.executable).parent}:/usr/bin",
                "TZ": "UTC",
                "LANG": "C.UTF-8",
                "PYTHONHASHSEED": "0",
            },
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            timeout=180,
            check=False,
        )
        (output / "pytest.log").write_bytes(run.stdout)
        if run.returncode:
            raise ValueError(f"pytest failed, see {output / 'pytest.log'}")
        # pytest also creates *current symlinks for the numbered test directories.
        folders = [d for d in (root / "results").iterdir() if d.is_dir() and not d.is_symlink()]
        for name in CASES:
            matches = [d / name for d in folders if (d / name).is_file()]
            if len(matches) != 1:
                raise ValueError(f"{output.name}: expected one {name}, found {len(matches)}")
            shutil.copyfile(matches[0], output / name)
    return {name: digest(output / name) for name in CASES}


def first_difference(baseline, candidate):
    for name in CASES:
        expected, actual = [(folder / name).read_bytes() for folder in (baseline, candidate)]
        if expected == actual:
            continue
        for line, (left, right) in enumerate(zip_longest(expected.splitlines(True), actual.splitlines(True)), 1):
            if left != right:
                return dict(
                    case=name,
                    line=line,
                    expected=left.decode() if left else None,
                    actual=right.decode() if right else None,
                )
    return None


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--baseline", type=Path, required=True)
    parser.add_argument("--candidate", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    out = args.output.resolve()
    if any(out.is_relative_to(folder.resolve()) for folder in (args.baseline, args.candidate, TESTS)):
        parser.error("Place output outside both Hub trees and the test suite")
    if out.exists():
        parser.error("Use a new output directory")
    out.mkdir(mode=0o700, parents=True)
    report = dict(command=shlex.join([sys.executable, *sys.argv]), python=sys.version, script=digest(Path(__file__)))
    try:
        for label in ("baseline", "candidate"):
            source = getattr(args, label).resolve()
            report[label] = dict(source=str(source), hashes=record(source, out / label))
        report["difference"] = first_difference(out / "baseline", out / "candidate")
    except (OSError, ValueError, subprocess.TimeoutExpired) as error:
        report["error"] = str(error)
    path = out / "report.json"
    path.write_text(json.dumps(report, ensure_ascii=False, indent=2), encoding="utf-8")
    print(path)
    return int("error" in report or report["difference"] is not None)


if __name__ == "__main__":
    sys.exit(main())
