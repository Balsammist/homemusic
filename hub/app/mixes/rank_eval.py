"""Evaluate versioned recommendation snapshots locally, without a Hub or provider connection."""

from __future__ import annotations

import argparse
import json
import math
import random
from collections import Counter, defaultdict
from datetime import UTC, datetime, timedelta
from pathlib import Path
from statistics import median
from tempfile import NamedTemporaryFile
from time import perf_counter
from typing import Annotated, Literal

from pydantic import AwareDatetime, BaseModel, ConfigDict, Field, FiniteFloat, ValidationError, model_validator

from app.mixes.evaluate import auc, parse_time

FEATURE_SCHEMA = "homemusic-offer-1"
BASELINE = "v2-score-1"
RULES = "v3-rules-1"
LOGISTIC = "v3-logistic-1"
RULE_WEIGHTS = {"facet_similarity": .70, "session_similarity": .45, "language_match": .35,
                "genre_match": .25, "artist_fatigue": -.55}
FEATURE_NAMES = ("v2_score", *(f for name in RULE_WEIGHTS for f in (name, f"{name}_missing")))
SIMILARITY = Annotated[FiniteFloat, Field(ge=-1, le=1)]
PROBABILITY = Annotated[FiniteFloat, Field(ge=0, le=1)]
POSITIVE = {"finish", "like", "save", "replay"}
MIN_TRAIN = 160
MIN_CLASS = 30
MIN_SESSIONS = 5


class Record(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)


class Candidate(Record):
    item_id: str
    recording_id: str
    artist: str = ""
    features_at: AwareDatetime
    eligible: bool
    v2_score: FiniteFloat
    facet_similarity: SIMILARITY | None = None
    session_similarity: SIMILARITY | None = None
    language_match: PROBABILITY | None = None
    genre_match: PROBABILITY | None = None
    artist_fatigue: PROBABILITY | None = None


class Offer(Record):
    request_id: str
    session_id: str
    offered_at: AwareDatetime
    candidates: tuple[Candidate, ...]
    policy_version: str = BASELINE
    strict_filter: bool = False

    @model_validator(mode="after")
    def check_pool(self):
        for field in ("item_id", "recording_id"):
            if len({getattr(c, field) for c in self.candidates}) != len(self.candidates):
                raise ValueError(f"duplicate {field} in the frozen pool")
        if any(c.features_at > self.offered_at for c in self.candidates):
            raise ValueError("features must exist at offer time")
        return self


class Outcome(Record):
    event_id: str
    request_id: str
    item_id: str
    recording_id: str
    occurred_at: AwareDatetime
    received_at: AwareDatetime
    kind: Literal["exposure", "handed", "start", "progress", "finish", "skip", "like", "save", "replay",
                  "error", "exit", "select"]
    position_s: Annotated[FiniteFloat, Field(ge=0)] | None = None

    @model_validator(mode="after")
    def check_times(self):
        if self.received_at < self.occurred_at:
            raise ValueError("outcome received before it occurred")
        return self


class Dataset(Record):
    feature_schema: Literal[FEATURE_SCHEMA]
    kind: Literal["synthetic", "recorded"]
    offers: tuple[Offer, ...]
    events: tuple[Outcome, ...]

    @model_validator(mode="after")
    def check_keys(self):
        if len({o.request_id for o in self.offers}) != len(self.offers):
            raise ValueError("duplicate request in the frozen dataset")
        seen = {}
        for event in self.events:
            if seen.setdefault(event.event_id, event) != event:
                raise ValueError("conflicting copies of an event")
        return self


def features(candidate: Candidate) -> tuple[float, ...]:
    values = (getattr(candidate, name) for name in RULE_WEIGHTS)
    return (candidate.v2_score, *(v for value in values for v in (value or 0, float(value is None))))


def rule_score(candidate: Candidate) -> float:
    return candidate.v2_score + sum(weight * getattr(candidate, name) for name, weight in RULE_WEIGHTS.items()
                                    if getattr(candidate, name) is not None)


def sigmoid(value: float) -> float:
    if value >= 0:
        return 1 / (1 + math.exp(-value))
    exp = math.exp(value)
    return exp / (1 + exp)


class LogisticArtifact(Record):
    feature_schema: Literal[FEATURE_SCHEMA]
    model: Literal[LOGISTIC]
    data_kind: Literal["synthetic", "recorded"]
    trained_before: AwareDatetime
    feature_names: tuple[str, ...]
    means: tuple[FiniteFloat, ...]
    scales: tuple[Annotated[FiniteFloat, Field(gt=0)], ...]
    weights: tuple[FiniteFloat, ...]
    intercept: FiniteFloat
    training: dict[str, int]
    holdout: dict[str, FiniteFloat | int | None]

    @model_validator(mode="after")
    def check_shape(self):
        if self.feature_names != FEATURE_NAMES or any(
            len(v) != len(FEATURE_NAMES) for v in (self.means, self.scales, self.weights)
        ):
            raise ValueError("incompatible feature order or coefficient count")
        return self

    def score(self, candidate: Candidate) -> float:
        return sigmoid(self.intercept + sum(
            w * (x - mean) / scale
            for w, x, mean, scale in zip(self.weights, features(candidate), self.means, self.scales, strict=True)
        ))


def load_artifact(path: Path, *, allow_synthetic=False) -> LogisticArtifact | None:
    """The caller can keep rules active when an artifact is missing or incompatible."""
    try:
        artifact = LogisticArtifact.model_validate_json(path.read_bytes())
    except (OSError, ValidationError):
        return None
    return artifact if artifact.data_kind == "recorded" or allow_synthetic else None


def ranking(candidates, *, policy: str, k: int, artifact: LogisticArtifact | None = None) -> list[Candidate]:
    """Gate both policies on the same captured eligibility, then limit repeated artists in V3."""
    if policy == BASELINE:
        return sorted((c for c in candidates if c.eligible), key=lambda c: (-c.v2_score, c.item_id))[:k]
    if policy not in (RULES, LOGISTIC):
        raise ValueError("unknown ranking policy")
    score = artifact.score if policy == LOGISTIC and artifact is not None else rule_score
    pool = [(c, score(c)) for c in candidates if c.eligible]
    selected, artist_counts = [], Counter()
    artist_penalty = .04 if policy == LOGISTIC and artifact is not None else .22
    for _ in range(min(k, len(pool))):
        index = min(range(len(pool)), key=lambda i: (
            -pool[i][1] + artist_penalty * artist_counts[pool[i][0].artist], pool[i][0].item_id,
        ))
        candidate, _ = pool.pop(index)
        selected.append(candidate)
        if candidate.artist:
            artist_counts[candidate.artist] += 1
    return selected


def event_index(dataset: Dataset):
    indexed = defaultdict(list)
    unique = {e.event_id: e for e in dataset.events}
    for e in unique.values():
        indexed[e.request_id, e.item_id, e.recording_id].append(e)
    return indexed


def judge(offer: Offer, indexed, *, observation_end: datetime) -> tuple[dict[str, int], Counter]:
    labels, counts = {}, Counter()
    for c in offer.candidates:
        counts["candidates"] += 1
        if not c.eligible:
            counts["excluded_by_gate"] += 1
            continue
        events = [e for e in indexed.get((offer.request_id, c.item_id, c.recording_id), ())
                  if offer.offered_at <= e.occurred_at <= observation_end and e.received_at <= observation_end]
        exposure = min((e.occurred_at for e in events if e.kind == "exposure"), default=None)
        if exposure is None:
            counts["unexposed"] += 1
            if any(e.kind == "handed" for e in events):
                counts["handed_without_exposure"] += 1
            continue
        counts["exposed"] += 1
        observed = [e for e in events if e.occurred_at >= exposure]
        if any(e.kind in POSITIVE for e in observed):
            labels[c.item_id] = 1
            counts["positive"] += 1
        elif any(e.kind == "skip" and e.position_s is not None and e.position_s < 30 for e in observed):
            labels[c.item_id] = 0
            counts["early_skip"] += 1
        else:
            counts["exposed_without_judgment"] += 1
    return labels, counts


def fit_logistic(rows: list[tuple[Candidate, int]], *, sessions: int, kind: str,
                 trained_before: datetime) -> LogisticArtifact | None:
    labels = [label for _, label in rows]
    positive = sum(labels)
    if len(rows) < MIN_TRAIN or min(positive, len(rows) - positive) < MIN_CLASS or sessions < MIN_SESSIONS:
        return None
    matrix = [features(c) for c, _ in rows]
    means = tuple(sum(col) / len(col) for col in zip(*matrix, strict=True))
    scales = tuple(max(1e-8, math.sqrt(sum((x - m) ** 2 for x in col) / len(col)))
                   for m, col in zip(means, zip(*matrix, strict=True), strict=True))
    normalized = [tuple((x - mean) / scale for x, mean, scale in zip(row, means, scales, strict=True))
                  for row in matrix]
    weights, intercept = [0.] * len(means), math.log(positive / (len(rows) - positive))
    for _ in range(160):
        gradient, bias_gradient = [0.] * len(means), 0.
        for row, label in zip(normalized, labels, strict=True):
            error = sigmoid(intercept + sum(w * x for w, x in zip(weights, row, strict=True))) - label
            bias_gradient += error
            for i, x in enumerate(row):
                gradient[i] += error * x
        intercept -= .2 * bias_gradient / len(rows)
        weights = [w - .2 * (g / len(rows) + .05 * w) for w, g in zip(weights, gradient, strict=True)]
    return LogisticArtifact(feature_schema=FEATURE_SCHEMA, model=LOGISTIC, data_kind=kind,
                            trained_before=trained_before, feature_names=FEATURE_NAMES, means=means, scales=scales,
                            weights=tuple(weights), intercept=intercept,
                            training={"samples": len(rows), "positive": positive, "early_skip": len(rows) - positive,
                                      "sessions": sessions}, holdout={})


def _ndcg(ranked: list[Candidate], labels: dict[str, int], k: int) -> float:
    gain = sum(labels[c.item_id] / math.log2(rank + 2) for rank, c in enumerate(ranked))
    ideal = sum(1 / math.log2(rank + 2) for rank in range(min(k, sum(labels.values()))))
    return gain / ideal


def _mean(values):
    return sum(values) / len(values) if values else None


def _latency(values):
    if not values:
        return None
    return {"p50_ms": median(values), "p95_ms": sorted(values)[math.ceil(len(values) * .95) - 1], "n": len(values)}


def evaluate_rankers(dataset: Dataset, *, split: datetime, as_of: datetime, horizon: timedelta,
                     k: int = 10, timings=False) -> tuple[dict, LogisticArtifact | None]:
    if split.tzinfo is None or as_of.tzinfo is None or as_of <= split or horizon.total_seconds() <= 0 or k <= 0:
        raise ValueError("need zoned chronological cutoffs, a positive observation horizon and k")
    indexed = event_index(dataset)
    before, after = [], []
    omitted = Counter()
    for offer in sorted(dataset.offers, key=lambda o: (o.offered_at, o.request_id)):
        end = offer.offered_at + horizon
        if offer.offered_at < split and end <= split:
            before.append((offer, end))
        elif offer.offered_at >= split and end <= as_of:
            after.append((offer, end))
        else:
            omitted["unmatured_or_embargoed_offers"] += 1
    validation_sessions = {o.session_id for o, _ in after}
    train, train_counts, train_sessions = [], Counter(), set()
    for offer, end in before:
        if offer.session_id in validation_sessions:
            omitted["training_offers_in_holdout_sessions"] += 1
            continue
        labels, counts = judge(offer, indexed, observation_end=end)
        train_counts.update(counts)
        train_counts["offers"] += 1
        train.extend((c, labels[c.item_id]) for c in offer.candidates if c.item_id in labels)
        if labels:
            train_sessions.add(offer.session_id)
    artifact = fit_logistic(train, sessions=len(train_sessions), kind=dataset.kind, trained_before=split)
    policies = [BASELINE, RULES, *([LOGISTIC] if artifact else [])]
    metrics, sampled, latencies = defaultdict(lambda: defaultdict(list)), Counter(), defaultdict(list)
    holdout = Counter()
    for offer, end in after:
        labels, counts = judge(offer, indexed, observation_end=end)
        holdout.update(counts)
        segment = "strict" if offer.strict_filter else "other"
        sampled[segment] += 1
        sets = {}
        compared = [c for c in offer.candidates if c.item_id in labels]
        for policy in policies:
            started = perf_counter() if timings else 0
            ranked = ranking(offer.candidates, policy=policy, k=k, artifact=artifact)
            if timings:
                latencies[policy].append((perf_counter() - started) * 1000)
            sets[policy] = {c.recording_id for c in ranked}
            if not labels or not any(labels.values()):
                continue
            judged = ranking(compared, policy=policy, k=len(compared), artifact=artifact)
            value = _ndcg(judged[:k], labels, k)
            by_policy = metrics[policy]
            by_policy["ndcg"].append(value)
            by_policy[f"ndcg_{segment}"].append(value)
            if not all(labels.values()):
                by_policy["auc"].append(auc([labels[c.item_id] for c in judged], list(reversed(range(len(judged))))))
        for policy in policies[1:]:
            union = sets[BASELINE] | sets[policy]
            if union:
                metrics[policy]["v2_top_k_jaccard"].append(len(sets[BASELINE] & sets[policy]) / len(union))
    scores = {}
    for policy in policies:
        by_policy = metrics[policy]
        scores[policy] = {"judged_ndcg_at_k": _mean(by_policy["ndcg"]), "ndcg_offers": len(by_policy["ndcg"]),
                          "judged_mean_offer_auc": _mean(by_policy["auc"]), "auc_offers": len(by_policy["auc"]),
                          "by_filter": {segment: {"offers": sampled[segment],
                                                  "judged_offers": len(by_policy[f"ndcg_{segment}"]),
                                                  "judged_ndcg_at_k": _mean(by_policy[f"ndcg_{segment}"])}
                                        for segment in ("strict", "other")}}
        if policy != BASELINE:
            scores[policy]["top_k_jaccard_vs_v2"] = _mean(by_policy["v2_top_k_jaccard"])
        if timings:
            scores[policy]["ranking_time"] = _latency(latencies[policy])
    if artifact:
        artifact = artifact.model_copy(update={"holdout": {
            "judged_ndcg_at_k": scores[LOGISTIC]["judged_ndcg_at_k"], "candidates": holdout["candidates"],
            "judged": holdout["positive"] + holdout["early_skip"], "offers": len(after),
        }})
    report = {"schema": 1, "feature_schema": FEATURE_SCHEMA, "data_kind": dataset.kind,
              "policy_versions_in_input": dict(Counter(o.policy_version for o in dataset.offers)),
              "split": split.isoformat(), "as_of": as_of.isoformat(), "horizon_seconds": horizon.total_seconds(),
              "k": k, "offers": len(dataset.offers), "unique_events": len({e.event_id for e in dataset.events}),
              "training": {**train_counts, "judged_sessions": len(train_sessions), "judged": len(train)},
              "holdout": {**holdout, "offers": len(after), "sessions": len(validation_sessions),
                          "judged": holdout["positive"] + holdout["early_skip"]},
              "omitted": dict(omitted), "scores": scores, "rule_weights": RULE_WEIGHTS,
              "logistic": "offline_candidate" if artifact else "insufficient_training_samples",
              "retrieval_comparison": "unavailable: the policies share an immutable candidate pool",
              "limitations": ["Observed judgments are conditioned on exposure, without known propensities.",
                              "Scores on judged candidates do not estimate user reactions to counterfactual offers.",
                              "Rank timings exclude retrieval, metadata enrichment, audio and network operations."]}
    return report, artifact


def synthetic_fixture(seed: int, pool_size: int) -> Dataset:
    """Stable fake sessions. Outcomes are independently sampled from synthetic preferences."""
    rng = random.Random(seed)
    start = datetime(2026, 1, 1, tzinfo=UTC)
    offers, events = [], []
    for day in range(32):
        at = start + timedelta(days=day)
        request = f"offer-{day}"
        candidates = tuple(Candidate(
            item_id=f"item-{i:04}", recording_id=f"fake:{i}", artist=f"Artist {i % 40}", features_at=at,
            eligible=i % 13 != 0, v2_score=rng.uniform(-.6, .6),
            facet_similarity=None if i % 8 == 0 else rng.uniform(-1, 1), session_similarity=rng.uniform(-1, 1),
            language_match=None if i % 5 == 0 else float(i % 3 != 0), genre_match=rng.random(),
            artist_fatigue=rng.random(),
        ) for i in range(pool_size))
        offer = Offer(request_id=request, session_id=f"session-{day}", offered_at=at, candidates=candidates,
                      strict_filter=day % 3 == 0)
        offers.append(offer)
        for i, c in enumerate(rng.sample([c for c in candidates if c.eligible], k=min(
                32, sum(c.eligible for c in candidates)))):
            seen = at + timedelta(seconds=i + 1)
            common = {"request_id": request, "item_id": c.item_id, "recording_id": c.recording_id}
            exposed = i % 13 != 0
            events.append(Outcome(event_id=f"{request}-{i}-first", **common, occurred_at=seen, received_at=seen,
                                  kind="exposure" if exposed else "handed"))
            if not exposed or i % 19 == 0:
                continue
            preference = (.5 * c.v2_score + 1.8 * (c.facet_similarity or 0) + 1.3 * c.session_similarity
                          + .8 * (c.language_match or 0) + .6 * c.genre_match - 1.7 * c.artist_fatigue)
            outcome = seen + timedelta(minutes=3)
            good = rng.random() < sigmoid(preference)
            events.append(Outcome(event_id=f"{request}-{i}-outcome", **common, occurred_at=outcome,
                                  received_at=outcome + timedelta(days=3 if i % 17 == 0 else 0),
                                  kind="finish" if good else "skip", position_s=None if good else 6))
    return Dataset(feature_schema=FEATURE_SCHEMA, kind="synthetic", offers=tuple(offers), events=tuple(events))


def atomic_json(path: Path, value) -> None:
    handle = NamedTemporaryFile(mode="w", encoding="utf-8", dir=path.parent, prefix=f".{path.name}.", delete=False)
    tmp = Path(handle.name)
    try:
        with handle:
            handle.write(json.dumps(value, ensure_ascii=False, indent=2, sort_keys=True, allow_nan=False) + "\n")
        tmp.replace(path)
    finally:
        tmp.unlink(missing_ok=True)


def main(argv=None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    source = parser.add_mutually_exclusive_group(required=True)
    source.add_argument("--fixture", type=Path, help="versioned local JSON offers and events")
    source.add_argument("--synthetic", action="store_true", help="built-in synthetic sessions")
    parser.add_argument("--seed", type=int, default=13)
    parser.add_argument("--pool-size", type=int, default=64)
    parser.add_argument("--split", type=parse_time, required=True)
    parser.add_argument("--as-of", type=parse_time, required=True)
    parser.add_argument("--horizon-hours", type=int, default=48)
    parser.add_argument("--k", type=int, default=10)
    parser.add_argument("--timings", action="store_true")
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--artifact", type=Path)
    args = parser.parse_args(argv)
    paths = [path for path in (args.fixture, args.output, args.artifact) if path is not None]
    if any(left.resolve() == right.resolve() or (left.exists() and right.exists() and left.samefile(right))
           for i, left in enumerate(paths) for right in paths[i + 1:]):
        parser.error("input, report and artifact must use different files")
    if args.pool_size < 2 or args.k <= 0 or args.horizon_hours <= 0 or args.split >= args.as_of:
        parser.error("need a nonempty pool, positive k and horizon, and split before as-of")
    data = synthetic_fixture(args.seed, args.pool_size) if args.synthetic else Dataset.model_validate_json(
        args.fixture.read_bytes())
    report, artifact = evaluate_rankers(data, split=args.split.replace(tzinfo=UTC),
                                       as_of=args.as_of.replace(tzinfo=UTC), horizon=timedelta(hours=args.horizon_hours),
                                       k=args.k, timings=args.timings)
    if args.synthetic:
        report["fixture"] = {"seed": args.seed, "pool_size": args.pool_size}
    atomic_json(args.output, report)
    if args.artifact and artifact:
        atomic_json(args.artifact, artifact.model_dump(mode="json"))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
