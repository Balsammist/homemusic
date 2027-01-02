"""Use synthetic traces only. Never invoke a real release or touch an installed binary."""

import sys
from pathlib import Path

import pytest

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "tools"))
import compare_behavior as parity
import compare_performance as bench
import release_check as release


def trace(binary):
    return dict(sha256=binary, events=[{"step": step} for step in parity.STEPS], exit=0, path=binary, error=[])


def test_reject_wrong_baseline_or_missing_event_even_when_both_runs_omit_it():
    report = dict(
        case="navigation",
        inputs=parity.input_hashes(),
        baseline=trace("reference"),
        candidate=trace("new"),
        difference=None,
    )
    assert release.same_navigation(report, "reference", "new")
    assert not release.same_navigation(report, "old", "new")
    for name in ("baseline", "candidate"):
        report[name]["events"].pop(2)
    assert not release.same_navigation(report, "reference", "new")


def test_first_mismatch_precedes_exit_error():
    original, changed = trace("reference"), trace("new")
    changed["exit"] = 1
    assert parity.compare(original, changed)["step"] == "completion"
    changed["events"][2]["title"] = "late"
    assert parity.compare(original, changed)["step"] == parity.STEPS[2]


def block(count):
    return dict(idle={"Rss_KiB": 1}, stopped={"Rss_KiB": 1}, samples=[dict.fromkeys(bench.METRICS, 10)] * count)


def test_recalculate_budgets_including_peak_after_stop():
    runs = dict(baseline=[block(30)], candidate=[block(30)])
    noise = [block(30), block(30)]
    report = dict(
        profile="navigation",
        sha256=dict(baseline="old", candidate="new"),
        runs=runs,
        noise=noise,
        **bench.compare(noise, runs),
    )
    assert release.within_budgets(report, "old", "new")
    runs["candidate"][0]["stopped"]["Rss_KiB"] = 220_000
    assert not release.within_budgets(report, "old", "new")
    with pytest.raises(ValueError):
        bench.summary([block(29)])
