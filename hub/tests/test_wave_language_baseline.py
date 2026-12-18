"""Synthetic V2 language baseline through the Hub's existing wave API.

Run with pytest -s to capture the JSON measurements. The baseline uses labels
only for analysis. The strict comparison provides the same labels to the Hub.
All catalog, radio and embedder responses are synthetic.
"""

from __future__ import annotations

import json
import math
from collections import Counter, defaultdict
from datetime import timedelta
from functools import wraps
from pathlib import Path
from statistics import median
from time import perf_counter, process_time

import httpx
from sqlalchemy import event

from app.api import wave as wave_api
from app.catalog.models import CatalogTrack
from app.config import get_settings
from app.db import engine, session_scope
from app.mixes import build, embedder, wave
from app.models import PlayEvent, VocalLanguageOverride, utcnow
from app.services import svc
from tests.test_wave import env, ev, fake_sources  # noqa: F401 - existing isolated HTTP fixture


SAMPLES = 20
POOL_SIZE = 180
VOCAL_LANGUAGES = {"en", "ru"}


def _track(n: int, artist: str) -> CatalogTrack:
    return CatalogTrack(ref=f"dz:{n}", source="dz", id=str(n), title=f"Fixture Recording {n}",
                        artist=artist, artists=[artist], duration_s=200)


def _language(index: int) -> str:
    return {5: "instrumental", 10: "mixed", 17: "unknown"}.get(index % 18, "en" if index % 2 == 0 else "ru")


def _sequence(refs: list[str], labels: dict[str, str]) -> dict:
    languages = [labels[ref] for ref in refs]
    pairs = [(left, right) for left, right in zip(languages, languages[1:])
             if left in VOCAL_LANGUAGES and right in VOCAL_LANGUAGES]
    return {"sequence": languages, "counts": dict(Counter(languages)), "directly_comparable_pairs": len(pairs),
            "language_switches": sum(left != right for left, right in pairs),
            "monolingual_vocal_coverage": round(sum(language in VOCAL_LANGUAGES for language in languages) / len(languages), 3)}


def _percentiles(samples: list[float]) -> dict:
    return {"n": len(samples), "p50": round(median(samples), 3),
            "p95": round(sorted(samples)[math.ceil(.95 * len(samples)) - 1], 3)}


def _memory_kib() -> dict[str, int]:
    rollup = Path("/proc/self/smaps_rollup")
    if not rollup.is_file():
        return {}
    return {key.rstrip(":").lower(): int(value) for key, value, _ in
            (line.split() for line in rollup.read_text().splitlines() if line.startswith(("Rss:", "Pss:")))}


async def test_v2_similar_sound_does_not_keep_vocal_language_between_batches(env, monkeypatch):
    client, user = env["client"], env["admin"]
    settings = get_settings()
    monkeypatch.setattr(settings.cfg.mixes, "taste_model", "v2")
    monkeypatch.setattr(settings, "embedder_url", "http://embedder.test")

    history = [_track(6000 + i, "Fixture Art Rock Band") for i in range(3)]
    now = utcnow()
    async with session_scope() as db:
        db.add_all([PlayEvent(user_id=user, event_id=f"synthetic-{day}-{play}", ts=now - timedelta(days=7 - day,
                            minutes=play), received_at=now - timedelta(days=7 - day), kind="finish",
                            ref=history[play].ref, client="pwa", context="album:synthetic", duration_s=200,
                            position_s=200) for day in range(7) for play in range(3)])

    candidates = [_track(6100 + i, f"Fixture Art Rock Band {i}") for i in range(POOL_SIZE)]
    russian_seed = _track(6300, "Fixture Russian Seed")
    labels = {**{track.ref: "en" for track in history}, russian_seed.ref: "ru",
              **{track.ref: _language(i) for i, track in enumerate(candidates)}}
    catalog = {track.id: track for track in [*history, *candidates, russian_seed]}

    async def get_track(track_id):
        return catalog[str(track_id)]

    monkeypatch.setattr(svc.deezer, "get_track", get_track)
    fake_sources(monkeypatch, candidates)

    timings: dict[str, list[float]] = defaultdict(list)
    counts: Counter[str] = Counter()

    def observe(module, name, stage, *, asynchronous):
        original = getattr(module, name)

        if asynchronous:
            @wraps(original)
            async def wrapped(*args, **kwargs):
                started = perf_counter()
                try:
                    return await original(*args, **kwargs)
                finally:
                    timings[stage].append((perf_counter() - started) * 1_000)
        else:
            @wraps(original)
            def wrapped(*args, **kwargs):
                started = perf_counter()
                try:
                    return original(*args, **kwargs)
                finally:
                    timings[stage].append((perf_counter() - started) * 1_000)

        monkeypatch.setattr(module, name, wrapped)

    observe(build, "run_generators", "retrieval", asynchronous=True)
    observe(wave, "absorb", "candidate_enrichment_including_library_lookup", asynchronous=True)
    observe(wave, "_vectors", "geometry_and_scoring", asynchronous=True)
    observe(wave, "pick", "selection", asynchronous=False)
    observe(wave_api, "track_outs", "availability_annotation", asynchronous=True)
    client_class = embedder.EmbedderClient
    observe(client_class, "_geometry", "embedder_rpc_fixture", asynchronous=True)

    def embedder_response(request):
        body = json.loads(request.content)
        path = request.url.path
        counts[path] += 1
        response = {"model": "synthetic-art-rock", "space_id": "same-geometry", "dim": 2, "missing": [],
                    "diagnostics": {"available": len(catalog), "zero_residual": [], "invalid": []}}
        if path == "/v2/profile":
            members = [row["key"] for row in body["positives"]]
            response.update(facets=[{"id": "art-rock", "center": [1.0, 0.0], "weight": 1.0, "members": members}],
                            negatives=body["negatives"])
        elif path == "/v2/similarity":
            response["results"] = [{"key": key, "pos": 1.0, "neg": 0.0, "score": 1.0} for key in body["candidates"]]
        elif path == "/v2/vectors":
            response["vectors"] = {key: [1.0, 0.0] for key in body["keys"]}
        else:
            raise AssertionError(f"Unexpected synthetic embedder request: {path}")
        return httpx.Response(200, json=response)

    def sql_start(_conn, _cursor, _statement, _parameters, context, _executemany):
        context.wave_baseline_started = perf_counter()

    def sql_end(_conn, _cursor, _statement, _parameters, context, _executemany):
        timings["sql_cursor"].append((perf_counter() - context.wave_baseline_started) * 1_000)

    async def post(path, body):
        started, cpu_started = perf_counter(), process_time()
        sql_offset = len(timings["sql_cursor"])
        response = await client.post(f"/api/wave/{path}", json=body)
        timings["http"].append((perf_counter() - started) * 1_000)
        timings["http_process_cpu"].append((process_time() - cpu_started) * 1_000)
        timings["sql_cursor_total_per_request"].append(sum(timings["sql_cursor"][sql_offset:]))
        assert response.status_code == 200, response.text
        result = response.json()
        assert len(result["tracks"]) == wave.BATCH
        assert all(track["sim"] == 1 for track in result["tracks"] if track["generator"] != "seed")
        return result

    def report_timing():
        result = {"milliseconds": {stage: _percentiles(samples) for stage, samples in sorted(timings.items())},
                  "rpc_calls": dict(counts)}
        timings.clear()
        counts.clear()
        return result

    sql_engine = engine().sync_engine
    async with httpx.AsyncClient(transport=httpx.MockTransport(embedder_response)) as fake_embedder:
        monkeypatch.setattr(embedder, "EmbedderClient", lambda: client_class(fake_embedder))
        event.listen(sql_engine, "before_cursor_execute", sql_start)
        event.listen(sql_engine, "after_cursor_execute", sql_end)
        try:
            before = _memory_kib()
            for _ in range(SAMPLES):
                initial = await post("start", {})
                # The API process and connections remain up; only the wave runtime is cold.
                await wave.reset()
            cold = report_timing()
            after_cold = _memory_kib()

            initial = await post("start", {})
            sid = initial["session_id"]
            refs = [track["ref"] for track in initial["tracks"]]
            next_path = f"{sid}/next"
            report_timing()
            for _ in range(SAMPLES):
                warm_result = await post(next_path, {"queued": refs})
                assert [track["ref"] for track in warm_result["tracks"]] == refs
            warm = report_timing()
            after_warm = _memory_kib()

            wave._rt[sid].download_finished = False
            append = await post(next_path, {"append": True, "queued": refs,
                                "played": [ev("finish", refs[0], 200)]})
            assert append["recorded"]["accepted"] == 1
            refs.extend(track["ref"] for track in append["tracks"])
            await wave.reset()
            restored = await post(next_path, {"append": True, "queued": refs[-2:]})
            refs.extend(track["ref"] for track in restored["tracks"])
            assert len(refs) == len(set(refs)) == 15
            sequence = _sequence(refs, labels)
            assert sequence["language_switches"] > 0

            switched = await post("start", {"seed": {"ref": russian_seed.ref}})
            switched_refs = [track["ref"] for track in switched["tracks"]]
            assert switched_refs[0] == russian_seed.ref
            switched_sequence = _sequence(switched_refs, labels)
            assert switched_sequence["counts"]["en"] > 0

            async with session_scope() as db:
                db.add_all(
                    VocalLanguageOverride(
                        user_id=user, ref=ref, status=kind if kind in {"instrumental", "unknown"} else "vocal",
                        languages=[kind] if kind in VOCAL_LANGUAGES else ["ru", "en"] if kind == "mixed" else [],
                    )
                    for ref, kind in labels.items()
                )
            strict_input = {"language_policy": {"mode": "strict", "languages": ["ru"]}}
            report_timing()
            for _ in range(SAMPLES):
                initial = await post("start", strict_input)
                assert all(labels[track["ref"]] == "ru" for track in initial["tracks"])
                await wave.reset()
            strict_cold = report_timing()
            initial = await post("start", strict_input)
            sid = initial["session_id"]
            strict_refs = [track["ref"] for track in initial["tracks"]]
            report_timing()
            for _ in range(SAMPLES):
                warm_result = await post(f"{sid}/next", {"queued": strict_refs})
                assert [track["ref"] for track in warm_result["tracks"]] == strict_refs
            strict_warm = report_timing()
            append = await post(f"{sid}/next", {"append": True, "queued": strict_refs})
            strict_refs.extend(track["ref"] for track in append["tracks"])
            await wave.reset()
            restored = await post(f"{sid}/next", {"append": True, "queued": strict_refs[-2:]})
            strict_refs.extend(track["ref"] for track in restored["tracks"])
            strict_sequence = _sequence(strict_refs, labels)
            assert len(strict_refs) == len(set(strict_refs)) == 15
            assert strict_sequence["counts"] == {"ru": 15} and strict_sequence["language_switches"] == 0
        finally:
            event.remove(sql_engine, "before_cursor_execute", sql_start)
            event.remove(sql_engine, "after_cursor_execute", sql_end)

    assert cold["rpc_calls"]["/v2/vectors"] == SAMPLES
    assert warm["rpc_calls"].get("/v2/vectors", 0) <= SAMPLES
    assert "retrieval" not in warm["milliseconds"]
    print(json.dumps({"taste_model": "v2", "synthetic_history": {"days": 7, "finishes": 21, "vocal_language": "en",
                     "art_rock_artists": 1}, "candidate_count": POOL_SIZE,
                     "candidate_labels": dict(Counter(labels[track.ref] for track in candidates)),
                     "start_append_restored_buffer": sequence, "explicit_ru_seed": switched_sequence,
                     "cold_session_start": cold, "warm_buffer_replacement": warm,
                     "strict_ru": {"start_append_restored_buffer": strict_sequence,
                                   "cold_session_start": strict_cold, "warm_buffer_replacement": strict_warm},
                     "pytest_and_hub_process_memory_kib": {"before": before, "after_cold": after_cold,
                                                            "after_warm": after_warm},
                     "notes": ["One pytest process with in-process authenticated ASGI, temporary SQLite, synthetic RPC.",
                               "Cold is a new wave session, with the Hub process and DB still up.",
                               "Warm keeps its session and candidate buffer; matching geometry may be reused.",
                               "Stage samples are per operation, can overlap, and must not be added together.",
                               "Language transitions count only adjacent en/ru tracks."]}, indent=2, sort_keys=True))
