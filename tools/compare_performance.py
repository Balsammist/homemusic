"""Alternate two GTK builds on one isolated Linux navigation workload."""

import argparse
import hashlib
import json
import math
import shlex
import statistics
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
TIMED = ("cold_ms", "warm_ms", "seek_ms")
METRICS = (*TIMED, "switch_ms", "Rss_KiB", "Pss_KiB")
MAX_RSS_BYTES = 200_000_000


def block(binary, count):
    output = subprocess.check_output(
        [ROOT / "tools/owned_gtk.sh", binary, "python", "native/bench_navigation.py", str(count)],
        timeout=180,
    )
    return json.loads(output)


def summary(blocks):
    data = [sample for run in blocks for sample in run["samples"]]
    if len(data) < 30:
        raise ValueError("Need 30 or more samples per series")
    result = {}
    for metric in METRICS:
        values = sorted(row[metric] for row in data)
        result[metric] = {
            "p50": statistics.median(values),
            "p95": values[math.ceil(len(values) * 0.95) - 1],
        }
    return result


def compare(noise, runs):
    base, new = [summary(runs[name]) for name in ("baseline", "candidate")]
    a, b = [summary([series]) for series in noise]
    checks = []
    failures = []
    for metric in METRICS:
        for percentile in ("p50", "p95"):
            before = base[metric][percentile]
            after = new[metric][percentile]
            spread = abs(a[metric][percentile] - b[metric][percentile])
            limit = before * 1.05 + spread if metric in TIMED else None
            if limit is not None and after > limit:
                failures.append(f"{metric}.{percentile}")
            checks.append(
                dict(metric=metric, percentile=percentile, baseline=before, candidate=after, noise=spread, limit=limit)
            )
    peak = max(
        row["Rss_KiB"]
        for series in runs["candidate"]
        for row in [series["idle"], *series["samples"], series["stopped"]]
    )
    if 1024 * peak > MAX_RSS_BYTES:
        failures.append("RSS")
    return dict(checks=checks, candidate_peak_KiB=peak, budget_bytes=MAX_RSS_BYTES, investigate=failures)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("baseline", "candidate", "output"):
        parser.add_argument("--" + name, type=Path, required=True)
    parser.add_argument("--device", required=True)
    parser.add_argument("--profile", choices=["navigation"], required=True)
    parser.add_argument("--noise", type=Path, nargs=2, help="Two earlier 30-sample blocks from this baseline and host")
    args = parser.parse_args()
    if args.output.exists():
        parser.error("Use a new output file")
    binaries = {name: getattr(args, name).resolve(strict=True) for name in ("baseline", "candidate")}
    hashes = {name: hashlib.sha256(path.read_bytes()).hexdigest() for name, path in binaries.items()}
    noise = (
        [json.loads(path.read_text()) for path in args.noise]
        if args.noise
        else [block(binaries["baseline"], 30) for _ in range(2)]
    )
    runs = {name: [] for name in binaries}
    for _ in range(3):
        for name, binary in binaries.items():
            runs[name].append(block(binary, 10))
    result = compare(noise, runs)
    report = dict(
        device=args.device,
        profile=args.profile,
        sha256=hashes,
        replay=shlex.join([sys.executable, *sys.argv]),
        noise=noise,
        runs=runs,
        **result,
    )
    args.output.parent.mkdir(parents=True, exist_ok=True)
    with args.output.open("x") as output:
        json.dump(report, output, indent=2)
    print(args.output, result["investigate"] or "within budgets")
    return int(bool(result["investigate"]))


if __name__ == "__main__":
    sys.exit(main())
