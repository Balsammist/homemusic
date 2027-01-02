"""Compare two private, deterministic HomeMusic GTK navigation traces."""

import argparse
import hashlib
import json
import shlex
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "native"))
from navigation_case import STEPS  # noqa: E402


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def input_hashes():
    return {
        name: digest(ROOT / name)
        for name in (
            "native/navigation_case.py",
            "native/fixture_backend.py",
            "native/verify_desktop.py",
            "tools/owned_gtk.sh",
        )
    }


def record(binary, case):
    result = subprocess.run(
        [
            ROOT / "tools/owned_gtk.sh",
            binary,
            "sh",
            "-ec",
            'exec python native/verify_desktop.py --focus "$1" --output-dir "$HOMEMUSIC_ROOT/test"',
            "sh",
            case,
        ],
        capture_output=True,
        text=True,
        timeout=120,
        check=False,
    )
    try:
        events = json.loads(result.stdout)
    except json.JSONDecodeError:
        events = []
    return dict(
        path=str(binary),
        sha256=digest(binary),
        events=events,
        exit=result.returncode,
        error=result.stderr.splitlines()[-8:] if result.returncode else [],
    )


def compare(reference, candidate):
    for index, step in enumerate(STEPS):
        pair = [run["events"][index] if index < len(run["events"]) else None for run in (reference, candidate)]
        if any(not isinstance(event, dict) or event.get("step") != step for event in pair) or pair[0] != pair[1]:
            return dict(step=step, expected=pair[0], actual=pair[1])
    for run in (reference, candidate):
        if run["exit"] or len(run["events"]) != len(STEPS):
            return dict(
                step="completion",
                expected=dict(exit=0, steps=len(STEPS)),
                actual=dict(binary=run["path"], exit=run["exit"], steps=len(run["events"]), error=run["error"]),
            )
    return None


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("baseline", "candidate", "output"):
        parser.add_argument("--" + name, required=True, type=Path)
    parser.add_argument("--case", choices=["navigation"], required=True)
    args = parser.parse_args()
    report = dict(
        case=args.case,
        replay=shlex.join([sys.executable, *sys.argv]),
        inputs=input_hashes(),
    )
    for key in ("baseline", "candidate"):
        report[key] = record(getattr(args, key).resolve(strict=True), args.case)
    diff = compare(report["baseline"], report["candidate"])
    report["difference"] = diff
    args.output.parent.mkdir(parents=True, exist_ok=True)
    with args.output.open("x") as output:
        json.dump(report, output, ensure_ascii=False, indent=2)
    print(f"{args.output}: " + (f"failed at {diff['step']}" if diff else f"{len(STEPS)} steps OK"))
    return int(bool(diff))


if __name__ == "__main__":
    sys.exit(main())
