"""Frozen candidates and observed outcomes stay on their respective sides of the cutoff."""

import json
from datetime import UTC, datetime, timedelta

import pytest
from pydantic import ValidationError

from app.mixes import build, rank_eval, shadow
from app.mixes.rank_eval import BASELINE, FEATURE_SCHEMA, LOGISTIC, RULES, Candidate, Dataset, Offer, Outcome
from app.mixes.taste_math import V2Profile
from tests.test_mix_build import cand

NOW = datetime(2026, 1, 21, tzinfo=UTC)
HORIZON = timedelta(days=2)


def item(key, at=NOW, **fields):
    return Candidate(item_id=key, recording_id=f"fake:{key}", features_at=at, **{
        "eligible": True, "v2_score": 0, **fields,
    })


def offer(key, at=NOW, *, session=None, items=None):
    return Offer(request_id=key, session_id=session or key, offered_at=at,
                 candidates=items or (item("a", at), item("b", at)))


def event(key, rec, c, kind, seconds=30, **fields):
    at = rec.offered_at + timedelta(seconds=seconds)
    return Outcome(event_id=key, request_id=rec.request_id, item_id=c.item_id, kind=kind,
                   occurred_at=at, **{"recording_id": c.recording_id, "received_at": at, **fields})


def dataset(offers, events):
    return Dataset(feature_schema=FEATURE_SCHEMA, kind="synthetic", offers=offers, events=events)


def test_frozen_feature_validation_rejects_future_values_and_recording_duplicates():
    with pytest.raises(ValidationError, match="exist at offer time"):
        offer("future", items=(item("x", NOW + timedelta(seconds=1)),))
    a = item("a")
    with pytest.raises(ValidationError, match="duplicate recording_id"):
        offer("duplicate", items=(a, a.model_copy(update={"item_id": "other"})))
    with pytest.raises(ValidationError):
        item("bad", facet_similarity=float("nan"))


def test_only_exposed_attributed_mature_events_judge_and_later_positive_wins():
    rec = offer("one", items=tuple(item(key) for key in "abcdefg"))
    a, b, c, d, e, f, g = rec.candidates
    events = [event("a-hand", rec, a, "handed"), event("a-finish", rec, a, "finish", 60),
              event("b-exp", rec, b, "exposure"), event("b-sk", rec, b, "skip", 60, position_s=4),
              event("c-exp", rec, c, "exposure"), event("c-errors", rec, c, "error", 60),
              event("d-exp", rec, d, "exposure"), event("d-late", rec, d, "finish", 60,
                                                     received_at=NOW + timedelta(days=3)),
              event("e-exp", rec, e, "exposure"), event("e-mismatch", rec, e, "finish", 60,
                                                     recording_id="fake:other"),
              event("f-exp", rec, f, "exposure"), event("f-before", rec, f, "skip", 10, position_s=5),
              event("g-exp", rec, g, "exposure"), event("g-sk", rec, g, "skip", 60, position_s=5),
              event("g-save", rec, g, "save", 160)]
    data = dataset((rec,), [*events, events[1]])
    actual, counts = rank_eval.judge(rec, rank_eval.event_index(data), observation_end=NOW + HORIZON)
    assert actual == {"b": 0, "g": 1}
    assert counts == {"candidates": 7, "handed_without_exposure": 1, "unexposed": 1, "exposed": 6,
                      "exposed_without_judgment": 4, "early_skip": 1, "positive": 1}
    with pytest.raises(ValidationError, match="conflicting copies"):
        dataset((rec,), [*events, events[1].model_copy(update={"kind": "exposure"})])


def test_holdout_purges_straddling_sessions_and_waits_for_maturity():
    split = NOW
    offers = (offer("early", NOW - timedelta(days=4)), offer("same-train", NOW - timedelta(days=4), session="shared"),
              offer("embargo", NOW - timedelta(days=1)), offer("holdout", NOW), offer("same-holdout", NOW, session="shared"),
              offer("incomplete", NOW + timedelta(days=3)))
    events = [entry for rec in offers for i, c in enumerate(rec.candidates)
              for entry in (event(f"{rec.request_id}-{i}-first", rec, c, "exposure"),
                            event(f"{rec.request_id}-{i}-last", rec, c, "finish" if i else "skip", 60, position_s=5))]
    report, artifact = rank_eval.evaluate_rankers(dataset(offers, events), split=split, as_of=NOW + HORIZON, horizon=HORIZON)
    assert report["training"]["judged"] == 2 and report["holdout"]["judged"] == 4
    assert report["omitted"] == {"unmatured_or_embargoed_offers": 2, "training_offers_in_holdout_sessions": 1}
    assert report["scores"][BASELINE]["auc_offers"] == 2
    assert artifact is None and report["logistic"] == "insufficient_training_samples"


def test_missing_feature_is_distinct_and_all_policies_apply_same_gate():
    unknown, zero = item("unknown"), item("zero", facet_similarity=0)
    assert rank_eval.rule_score(unknown) == rank_eval.rule_score(zero)
    assert rank_eval.features(unknown) != rank_eval.features(zero)
    items = (item("unsupported", eligible=False, v2_score=1e3), item("one", v2_score=.6, artist="A"),
             item("two", v2_score=.57, artist="A"), item("three", v2_score=.52, artist="B"))
    assert [c.item_id for c in rank_eval.ranking(items, policy=BASELINE, k=3)] == ["one", "two", "three"]
    expected = ["one", "three", "two"]
    assert [c.item_id for c in rank_eval.ranking(items, policy=RULES, k=3)] == expected
    assert [c.item_id for c in rank_eval.ranking(items, policy=LOGISTIC, k=3)] == expected


def test_artifact_training_does_not_change_with_future_labels_and_unsupported_artifact_falls_back(tmp_path):
    data = rank_eval.synthetic_fixture(13, 48)
    options = {"split": NOW, "as_of": datetime(2026, 2, 4, tzinfo=UTC), "horizon": HORIZON}
    report, model = rank_eval.evaluate_rankers(data, **options)
    changed = data.model_copy(update={"events": tuple(e for e in data.events if e.occurred_at < NOW)})
    changed_report, changed_model = rank_eval.evaluate_rankers(changed, **options)
    assert model.training == changed_model.training and model.weights == changed_model.weights
    assert model.means == changed_model.means and model.scales == changed_model.scales
    assert report["holdout"]["judged"] > 0 and changed_report["holdout"]["judged"] == 0
    path = tmp_path / "model.json"
    assert rank_eval.load_artifact(path) is None
    path.write_text(model.model_dump_json())
    assert rank_eval.load_artifact(path, allow_synthetic=True) == model
    assert rank_eval.load_artifact(path) is None
    path.write_text(model.model_copy(update={"feature_names": ("changed",)}).model_dump_json())
    assert rank_eval.load_artifact(path, allow_synthetic=True) is None


def test_capture_adapter_reuses_v2_score_without_mutating_candidate():
    from app.config import MixesCfg

    profile = V2Profile(user_id=1, now=NOW.replace(tzinfo=None), maturity=.55)
    c = cand(1)
    c.sim = .4
    cfg = MixesCfg()
    snapshot = shadow.freeze_rank_candidate(c, profile, cfg, item_id="a", recording_id="fake:a",
                                           captured_at=profile.now, available=True, allowed=True)
    assert snapshot.eligible and snapshot.features_at == NOW
    assert snapshot.v2_score == build.score(c, cfg.weights, profile)
    assert c.sim == .4 and snapshot.facet_similarity is None


def test_cli_is_deterministic_without_timing_and_preserves_input(tmp_path):
    fixture = tmp_path / "fixture.json"
    report = tmp_path / "report.json"
    data = rank_eval.synthetic_fixture(15, 20)
    fixture.write_text(data.model_dump_json())
    args = ["--fixture", str(fixture), "--split", NOW.isoformat(), "--as-of", "2026-02-04T00:00:00Z",
            "--output", str(report)]
    original = fixture.read_bytes()
    assert rank_eval.main(args) == 0
    first = report.read_bytes()
    assert json.loads(first)["feature_schema"] == FEATURE_SCHEMA
    assert rank_eval.main(args) == 0 and report.read_bytes() == first
    assert fixture.read_bytes() == original
    with pytest.raises(SystemExit):
        rank_eval.main([*args[:-1], str(fixture)])
