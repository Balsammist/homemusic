"""Optional CPU inference from owned audio. Only the explicit install command uses the network.

Unmodified models from MTG, Universitat Pompeu Fabra (CC BY-NC-SA 4.0).
https://essentia.upf.edu/models.html — MSD MusiCNN, DEAM and emoMusic.
"""
from __future__ import annotations

import argparse
import hashlib
from pathlib import Path

from app.config import get_settings

VERSION = "musicnn-deam-emo-1"
BASE = "https://essentia.upf.edu/models/"
WEIGHTS = (
    ("feature-extractors/musicnn/msd-musicnn-1.onnx",
     "49668ffec47e52e94b96f45930bb46a28a1368d4bdfb5c05378fa834aca616e1"),
    ("classification-heads/deam/deam-msd-musicnn-2.onnx",
     "2cb8f33f188d73fcb651f7c065b049959166c7852f454a59c13e66fe2c092bde"),
    ("classification-heads/emomusic/emomusic-msd-musicnn-2.onnx",
     "f9e6ac891f07c30d8b8d53b93a760f9bd0c7c45686241b5a4386ce34cda66407"),
)


def verified(data: bytes, expected: str) -> bytes:
    if hashlib.sha256(data).hexdigest() != expected:
        raise ValueError("Unexpected mood model checksum")
    return data


def install(directory: Path) -> None:
    """Explicit provisioning only. Verify each download before replacing any existing file."""
    import httpx

    directory.mkdir(parents=True, exist_ok=True)
    with httpx.Client(timeout=60) as client:
        for url, digest in WEIGHTS:
            path = directory / Path(url).name
            if path.is_file() and hashlib.sha256(path.read_bytes()).hexdigest() == digest:
                continue
            data = verified(client.get(BASE + url).raise_for_status().content, digest)
            tmp = path.with_suffix(".part")
            tmp.write_bytes(data)
            tmp.replace(path)


def _filters(np):
    # 96 triangular, unit-area Slaney mel bands from 0 to 8 kHz, linear below 1 kHz.
    step = np.log(6.4) / 27
    mel = np.linspace(0, 15 + np.log(8) / step, 98)
    hz = np.where(mel < 15, mel * 1000 / 15, 1000 * np.exp((mel - 15) * step))
    slopes = (np.linspace(0, 8000, 257)[:, None] - hz[:-1]) / np.diff(hz)
    triangles = np.maximum(0, np.minimum(slopes[:, :-1], 1 - slopes[:, 1:]))
    return (triangles * (2 / (hz[2:] - hz[:-2]))).astype(np.float32)


class Model:
    """Two independent regressors on the same six MusiCNN embeddings."""

    def __init__(self, directory: Path):
        import numpy as np
        import onnxruntime as ort

        self.np = np
        self.filters = _filters(np)
        self.hann = np.hanning(512).astype(np.float32)
        options = ort.SessionOptions()
        options.intra_op_num_threads = options.inter_op_num_threads = 1
        # This occasional background job shares a long-lived process with the API.
        # Release the convolution buffers between recordings.
        options.enable_cpu_mem_arena = False
        self.encoder, *self.heads = [
            ort.InferenceSession(verified((directory / Path(url).name).read_bytes(), digest),
                                 options, providers=["CPUExecutionProvider"])
            for url, digest in WEIGHTS
        ]

    def spectrogram(self, frames):
        np = self.np
        power = np.abs(np.fft.rfft(frames * self.hann)) ** 2
        # Avoid a threaded BLAS pool in the Hub.
        return np.log10(1 + 10000 * np.einsum("...i,ij->...j", power, self.filters))

    def predict(self, chunks: list[bytes]) -> dict:
        np = self.np
        frames = []
        for chunk in chunks:
            pcm = np.frombuffer(chunk, dtype="<i2").astype(np.float32) / 32768
            if pcm.size < 96000 or (pcm ** 2).mean() < 1e-6:
                return {}
            block = np.lib.stride_tricks.sliding_window_view(pcm, 512)[::256][:374].reshape(2, 187, 512)
            frames.append(block)
        if len(frames) != 3:
            return {}
        mel = self.spectrogram(np.concatenate(frames))
        # Encode independent patches serially to bound peak convolution memory.
        # Both regression heads still receive all six embeddings in time order.
        embeddings = np.concatenate([
            self.encoder.run(["embeddings"], {"melspectrogram": patch[None]})[0]
            for patch in mel
        ])
        predictions = [head.run(None, {head.get_inputs()[0].name: embeddings})[0] for head in self.heads]
        return summarize(np.stack(predictions))


def main():
    parser = argparse.ArgumentParser(description="Local MTG models (CC BY-NC-SA 4.0), https://essentia.upf.edu/models.html")
    parser.add_argument("action", choices=["install", "verify"])
    parser.add_argument("--directory", type=Path, default=get_settings().data_dir / "mood-models")
    args = parser.parse_args()
    if args.action == "install":
        install(args.directory)
    Model(args.directory)
    print(f"{VERSION} verified in {args.directory}")


def summarize(predictions) -> dict:
    """Two heads × three time windows × two patches × (valence, arousal), range 1..9."""
    import numpy as np

    if predictions.shape != (2, 6, 2) or not np.isfinite(predictions).all():
        return {}
    if predictions.min() < 1 or predictions.max() > 9:
        return {}
    windows = predictions.reshape(2, 3, 2, 2).mean(axis=2)
    means = windows.mean(axis=1)

    def axis(index, low, high):
        # Both models must clear the neutral band. Require two supporting
        # windows across models and veto a strong reversal anywhere.
        values = windows[:, :, index] - 5
        for sign, label in ((-1, low), (1, high)):
            margins = values * sign
            if (margins.mean(axis=1).min() >= .5 and np.median(margins.mean(axis=0)) >= .5
                    and margins.min() > -.5):
                return label
        return None

    return {
        "model": VERSION,
        "energy": axis(1, "calm", "energetic"),
        "tone": axis(0, "sad", "happy"),
        "means": means.astype(float).round(4).tolist(),
        "windows": windows.astype(float).round(4).tolist(),
    }


if __name__ == "__main__":
    main()
