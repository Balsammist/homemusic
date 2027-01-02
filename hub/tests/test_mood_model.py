"""Synthetic regression checks. No library, weights, or downloads needed."""
import hashlib
from types import SimpleNamespace

import pytest

from app.db import session_scope
from app.mixes import mood_audio, mood_model, moods
from app.models import Track
from tests.test_wave import cand, env  # noqa: F401


def test_unavailable_or_unverified_weights_stay_on_basic_analysis(tmp_path):
    assert mood_audio.load_model(tmp_path / "missing") is None
    assert mood_audio.load_model(tmp_path) is None
    digest = hashlib.sha256(b"fixture").hexdigest()
    assert mood_model.verified(b"fixture", digest) == b"fixture"
    with pytest.raises(ValueError, match="checksum"):
        mood_model.verified(b"modified", digest)


def test_consensus_keeps_axes_independent_and_vetoes_contradictions():
    np = pytest.importorskip("numpy")
    rows = np.tile([4., 4.], (2, 6, 1))
    result = mood_model.summarize(rows)
    assert (result["energy"], result["tone"]) == ("calm", "sad")
    assert result["model"] == mood_model.VERSION
    rows[1, :, 0] = 6.
    assert mood_model.summarize(rows)["tone"] is None
    assert mood_model.summarize(rows)["energy"] == "calm"
    rows[:, :, 0] = 6.
    rows[:, 4:, 1] = 6.  # A louder ending vetoes the two quiet excerpts.
    result = mood_model.summarize(rows)
    assert result["tone"] == "happy" and result["energy"] is None
    rows[:, :, 1] = 6.
    assert mood_model.summarize(rows)["energy"] == "energetic"
    rows[:] = 5.1
    result = mood_model.summarize(rows)
    assert result["tone"] is result["energy"] is None
    rows[0, 0, 0] = np.nan
    assert mood_model.summarize(rows) == {}
    assert mood_model.summarize(rows[:1]) == {}


def test_six_patches_and_reference_mel_frontend():
    np = pytest.importorskip("numpy")
    model = mood_model.Model.__new__(mood_model.Model)
    model.np = np
    model.hann = np.hanning(512).astype(np.float32)
    model.filters = mood_model._filters(np)
    # Reference output from TensorflowInputMusiCNN for a synthetic noise frame.
    frame = np.random.default_rng(0).normal(0, .12, 512).astype(np.float32)
    result = model.spectrogram(frame)
    assert result.shape == (96,)
    np.testing.assert_allclose(result[:5], [3.1835167, 2.635674, 2.3619766, 2.5563326, 2.7267025], atol=1e-4)
    assert model.predict([bytes(192000)] * 3) == {}
    assert model.predict([bytes(64000)] * 3) == {}

    patches = []

    def encode(outputs, inputs):
        assert outputs == ["embeddings"]
        assert inputs["melspectrogram"].shape == (1, 187, 96)
        patches.append(inputs["melspectrogram"])
        return [np.full((1, 200), len(patches))]

    def regress(_, inputs):
        assert inputs["embedding"].shape == (6, 200)
        np.testing.assert_array_equal(inputs["embedding"][:, 0], np.arange(1, 7))
        return [np.tile([4., 6.], (6, 1))]

    model.encoder = SimpleNamespace(run=encode)
    model.heads = [SimpleNamespace(get_inputs=lambda: [SimpleNamespace(name="embedding")], run=regress)] * 2
    noise = np.random.default_rng(2).integers(-8000, 8000, 96000, dtype="<i2").tobytes()
    result = model.predict([noise] * 3)
    assert (result["tone"], result["energy"]) == ("sad", "energetic")


@pytest.mark.usefixtures("env")
async def test_enrichment_separates_model_cache_and_reuses_the_playable_file(monkeypatch):
    async with session_scope() as s:
        s.add(Track(uid="cached", nd_song_id="42", title="Fixture", artist="Synthetic", path="42.wav",
                    duration_s=180, fingerprint="cached", genre="Rock"))
    monkeypatch.setattr(mood_audio, "measure", lambda *_: {"energy": "energetic"})
    assert await mood_audio.enrich() == 1
    assert len(await moods.library_candidates("energetic")) == 1
    monkeypatch.setattr(mood_audio, "_model", object())
    assert not await moods.library_candidates("energetic")
    monkeypatch.setattr(mood_audio, "measure", lambda *_: {"energy": "calm", "tone": "sad"})
    assert await mood_audio.enrich() == 1
    assert await mood_audio.enrich() == 0
    assert len(await moods.library_candidates("calm_sad")) == 1
    c = cand(501)
    c.nd_song_id = "42"
    result = (await moods.resolve([c], {}, {}))[c.track.ref]
    assert result.accepts("calm_sad") and not result.accepts("happy")
    assert all(source.startswith(mood_model.VERSION + ":") for source in result.sources)
    conflict = (await moods.resolve([c], {"nd:42": {"happy", "hard rock"}}, {}))[c.track.ref]
    assert conflict.energy is conflict.tone is None
    monkeypatch.setattr(mood_audio, "_model", None)
    assert not await moods.library_candidates("sad")
    assert len(await moods.library_candidates("energetic")) == 1
