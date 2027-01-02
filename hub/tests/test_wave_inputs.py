"""Public import paths stay stable as the HTTP and storage layers change."""

import subprocess
import sys
from pathlib import Path

from app.api import schemas
from app.mixes import contracts, vocal, vocal_models, wave_inputs


def test_legacy_imports_are_the_same_types():
    for name in (
        "WaveMood",
        "WaveNextIn",
        "WaveOptions",
        "WavePresetId",
        "WavePresetIn",
        "WavePresetOut",
        "WavePresetRevision",
        "WaveSeedIn",
        "WaveStartIn",
        "WaveTuning",
    ):
        assert getattr(schemas, name) is getattr(wave_inputs, name)
    for name in ("ORIGIN_PATTERN", "RECOMMENDATION_EVENT_KINDS", "AttributionToken", "MixMode"):
        assert getattr(schemas, name) is getattr(contracts, name)
    for name in (
        "MIN_CONFIDENCE",
        "LanguagePolicy",
        "VocalLabel",
        "VocalObservation",
        "language_code",
        "language_codes",
    ):
        assert getattr(vocal, name) is getattr(vocal_models, name)
    assert schemas.LanguagePolicy is vocal_models.LanguagePolicy
    assert schemas.VocalObservation is vocal_models.VocalObservation


def test_inputs_validate_without_loading_http_wave_or_storage():
    # pytest has already imported the whole app through its shared fixtures.
    script = """
import sys
from app.mixes.wave_inputs import WaveStartIn, WaveNextIn

request = WaveStartIn(language_policy={"mode": "strict", "languages": ["rus", "ru-RU"]})
assert request.request_snapshot()["language_policy"]["languages"] == ["ru"]
assert WaveNextIn(played=[None]).played == [None]
forbidden = {"fastapi", "sqlalchemy", "app.api", "app.db", "app.models", "app.mixes.wave", "app.mixes.vocal"}
assert not forbidden.intersection(sys.modules), forbidden.intersection(sys.modules)
"""
    subprocess.run([sys.executable, "-c", script], cwd=Path(__file__).resolve().parents[1], check=True)
