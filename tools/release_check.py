"""Read-only preflight for a trusted local HomeMusic binary, never a publication."""

import argparse
import json
import os
import platform
import shlex
import subprocess
import sys
from pathlib import Path

from compare_behavior import compare as compare_traces
from compare_behavior import digest, input_hashes
from compare_performance import compare as compare_timings

ROOT = Path(__file__).resolve().parents[1]
INSTALLED = Path("native/target/release/homemusic-native")


def same_navigation(report, reference, current):
    return (
        report["case"] == "navigation"
        and report["inputs"] == input_hashes()
        and report["baseline"]["sha256"] == reference
        and report["candidate"]["sha256"] == current
        and reference != current
        and report["difference"] is None
        and compare_traces(report["baseline"], report["candidate"]) is None
    )


def within_budgets(report, old, current):
    if report["profile"] != "navigation" or report["sha256"] != {"candidate": current, "baseline": old}:
        return False
    calculated = compare_timings(report["noise"], report["runs"])
    return not calculated["investigate"] and all(report[key] == value for key, value in calculated.items())


def rollback(path, checksum, current):
    return [
        "set -eu",
        f"cd {shlex.quote(str(ROOT))}",
        f"bin={INSTALLED}",
        f"old={shlex.quote(str(path))}",
        f'test "$(sha256sum < "$old" | cut -d" " -f1)" = {checksum}',
        f'test "$(sha256sum < "$bin" | cut -d" " -f1)" = {current}',
        'tmp=$(mktemp "$bin.XXXXXXXX")',
        """trap 'rm -f -- "$tmp"' EXIT""",
        'install -m755 -- "$old" "$tmp"',
        'mv -T -- "$tmp" "$bin"',
        'cmp -- "$bin" "$old"',
    ]


def inspect(binary):
    # ldd is appropriate only for our own locally built binaries.
    header = binary.read_bytes()[:20]
    if not (header.startswith(b"\x7fELF\x02\x01") and header[18:20] == b"\x3e\x00" and os.access(binary, os.X_OK)):
        return False, []
    result = subprocess.run(["ldd", binary], env={"PATH": "/usr/bin", "LC_ALL": "C"}, text=True, capture_output=True)
    return result.returncode == 0 and "not found" not in result.stdout, [
        line.strip().split(" (0x")[0] for line in result.stdout.splitlines()
    ]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("package", "previous", "parity", "bench", "output"):
        parser.add_argument("--" + name, type=Path, required=True)
    parser.add_argument("--reference", type=Path, help="Previous version with test-only IPC if needed")
    parser.add_argument("--os", choices=["linux-x64", "windows-x64"], required=True)
    args = parser.parse_args()
    package = args.package.resolve(strict=True)
    previous = args.previous.resolve(strict=True)
    reference = (args.reference or previous).resolve(strict=True)
    inputs = [package, previous, reference, args.parity, args.bench, ROOT / "native/Cargo.lock"]
    hashes = {str(path): digest(path) for path in inputs}
    parity = json.loads(args.parity.read_text())
    bench = json.loads(args.bench.read_text())
    current, old = hashes[str(package)], hashes[str(previous)]
    supported = args.os == "linux-x64" and platform.system() == "Linux" and platform.machine() == "x86_64"
    checks = {"target": supported}
    dependencies = {}
    if supported:
        for name, binary in (("package", package), ("previous", previous)):
            checks[name], dependencies[name] = inspect(binary)
    checks["separate_backup"] = not previous.samefile(package) and not previous.samefile(ROOT / INSTALLED)
    checks["installed_known"] = digest(ROOT / INSTALLED) in {current, old}
    checks["navigation"] = same_navigation(parity, hashes[str(reference)], current)
    checks["budgets"] = within_budgets(bench, old, current)
    skipped = [
        "Manual gates: full suites, GTK, real playback, health, sign-in, rollback and restart",
        "Public release: clean OS, installer lifecycle, signatures, licenses, vulnerability and content review",
    ]
    if not supported:
        skipped.append("No local installer or matching OS. Run the package on the target host.")
    report = dict(
        scope="local GTK preflight",
        target=args.os,
        matrix=checks,
        dependencies=dependencies,
        sha256=hashes,
        skipped=skipped,
        rollback=rollback(previous, old, current) if supported and all(checks.values()) else [],
    )
    args.output.parent.mkdir(parents=True, exist_ok=True)
    with args.output.open("x") as output:
        json.dump(report, output, indent=2)
    print(args.output, checks)
    return int(not all(checks.values()))


if __name__ == "__main__":
    sys.exit(main())
