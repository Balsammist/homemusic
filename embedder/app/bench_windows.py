"""Reproduce the local FP32 window comparison without writing vectors or reading history."""

import argparse
import asyncio
import json
import random
import resource
import sys
import time
from dataclasses import replace

import numpy as np

from .audio import AudioError, decode
from .bench import AUDIO
from .config import Settings
from .models import MuQMuLan


def windows(wav: np.ndarray, step: int, offsets: tuple[float, ...]) -> np.ndarray:
    if len(wav) <= step:
        return wav
    starts = sorted({int((len(wav) - step) * offset) for offset in offsets})
    return np.concatenate([wav[start:start + step] for start in starts])


def comparison(reference: np.ndarray, matrix: np.ndarray) -> dict:
    shared = np.isfinite(reference).all(axis=1) & np.isfinite(matrix).all(axis=1)
    left, right = reference[shared], matrix[shared]
    if len(left) < 2:
        return {"comparable": len(left)}
    same = np.clip(np.sum(left * right, axis=1), -1, 1)
    k = min(10, len(left) - 1)
    scores = [m @ m.T for m in (left, right)]
    for score in scores:
        np.fill_diagonal(score, -np.inf)
    a, b = [np.argsort(score, axis=1)[:, -k:] for score in scores]
    return {"comparable": len(left), "median_cosine": round(float(np.median(same)), 4),
            "p05_cosine": round(float(np.quantile(same, .05)), 4),
            "k": k, "neighbor_overlap": round(float(np.mean([len(set(x) & set(y)) / k for x, y in zip(a, b)])), 4)}


async def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--songs", type=int, default=100)
    parser.add_argument("--device", choices=["cpu", "cuda"], required=True)
    parser.add_argument("--precision", choices=["fp32", "fp16"], default="fp32")
    parser.add_argument("--offload-text", action="store_true", help="keep the text tower on CPU during CUDA FP32")
    args = parser.parse_args()
    if not 2 <= args.songs <= 300:
        parser.error("--songs must be between 2 and 300")
    if args.offload_text and (args.device != "cuda" or args.precision != "fp32"):
        parser.error("--offload-text needs CUDA FP32")
    settings = replace(Settings(), device=args.device, precision=args.precision, batch=1, clip_batch=1)
    candidates = sorted(p for p in settings.music_root.rglob("*")
                        if p.is_file() and p.suffix.lower() in AUDIO and not p.is_symlink())
    random.Random(4242).shuffle(candidates)
    model = MuQMuLan(replace(settings, device="cpu") if args.offload_text else settings)
    torch = model._torch
    if args.offload_text:
        tower = model.model.mulan_module
        tower.audio.to("cuda")
        tower.audio_to_latents.to("cuda")
        model.device = "cuda"
    variants = {"central_30s": None, "central_10s": (0.5,), "spread_3x10s": (0.1, 0.5, 0.9)}
    vectors = {key: [] for key in variants}
    elapsed = {key: 0.0 for key in variants}
    peak = {key: 0 for key in variants}
    decoded, decode_s = 0, 0.0
    try:
        model.embed_audio([np.zeros(model.sr * 10, dtype=np.float32)])
        print(f"warmed device={model.device} precision={args.precision} offload_text={args.offload_text}", file=sys.stderr,
              flush=True)
        for path in candidates[:args.songs]:
            start = time.perf_counter()
            try:
                # The longer fixture decode shares one read across all three inference variants.
                wav = await decode(path, sr=model.sr, clip_s=90)
            except AudioError:
                continue
            decode_s += time.perf_counter() - start
            decoded += 1
            length = min(len(wav), model.sr * 30)
            middle = (len(wav) - length) // 2
            for name, offsets in variants.items():
                audio = wav[middle:middle + length] if offsets is None else windows(wav, model.sr * 10, offsets)
                if model.device == "cuda":
                    torch.cuda.reset_peak_memory_stats()
                start = time.perf_counter()
                vectors[name].append(model.embed_audio([audio])[0])
                elapsed[name] += time.perf_counter() - start
                if model.device == "cuda":
                    peak[name] = max(peak[name], torch.cuda.max_memory_allocated())
            if decoded % 10 == 0:
                print(f"decoded={decoded}", file=sys.stderr, flush=True)
        if decoded < 2:
            raise RuntimeError("Too few decodable tracks for a comparison")
        baseline = np.array(vectors["central_30s"])
        print(json.dumps({
            "requested": args.songs, "decoded": decoded, "decode_90s_seconds": round(decode_s, 3),
            "device": model.device, "gpu": torch.cuda.get_device_name() if model.device == "cuda" else None,
            "text_tower": "cpu" if args.offload_text else model.device,
            "precision": args.precision, "clip_batch": settings.clip_batch, "cpu_threads": settings.cpu_threads,
            "peak_rss_mib": round(resource.getrusage(resource.RUSAGE_SELF).ru_maxrss / 1024, 1),
            "variants": {name: {
                "inference_seconds": round(elapsed[name], 3),
                "tracks_per_minute": round(60 * decoded / elapsed[name], 1),
                "peak_allocated_vram_mib": round(peak[name] / 2**20, 1) if peak[name] else None,
                "finite": int(np.isfinite(vectors[name]).all(axis=1).sum()),
                **comparison(baseline, np.array(vectors[name])),
            } for name in variants},
        }, indent=2))
    finally:
        model.close()


if __name__ == "__main__":
    asyncio.run(main())
