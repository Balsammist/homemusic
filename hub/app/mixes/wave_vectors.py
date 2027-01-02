"""Candidate vectors and preview jobs shared by wave and smart shuffle."""

import asyncio
import logging
import time

from app.mixes import build, embedder
from app.mixes.taste_math import V2Profile
from app.mixes.wave_pool import EMBED_NEW, Runtime
from app.mixes.wave_rank import weights

log = logging.getLogger(__name__)

VECTORS_TOP = 80  # best candidates whose vectors are asked for the session's sound centers
ASK_AGAIN_S = 60  # a vector the embedder did not have is asked again after this


async def _vectors(rt: Runtime, eligible: list[build.Cand] | None = None) -> dict[str, list[float]]:
    """Vectors of the best candidates and of the session's likes and skips (asked once, missing ones again a minute
    later)."""
    st = rt.state
    extra_keys = [*st.pos, *st.neg, *(x.key for x in st.played[-1:])]
    if st.anchor_key:
        extra_keys.append(st.anchor_key)
    if st.taste_model == "v2":
        from app.mixes.taste_select import geometry_scores
        p = rt.profile
        assert isinstance(p, V2Profile)
        candidates = eligible if eligible is not None else [*st.out.values(), *st.pool.values()]
        signature = (rt.profile_until, frozenset((c.track.ref, c.key) for c in candidates), frozenset(extra_keys))
        if rt.vector_signature != signature or time.monotonic() >= rt.vector_until:
            rt.vectors = await geometry_scores(p, candidates, extra_keys, reuse_space=True, vector_limit=VECTORS_TOP)
            rt.vector_signature = signature
            rt.vector_until = time.monotonic() + 4
            st.space = {"model": p.geometry.model, "space_id": p.geometry.space_id,
                        "dim": p.geometry.dim} if p.geometry else None
            for c in candidates:
                c.score = build.score(c, weights(), p)
        if p.geometry:
            _queue_preview_analysis(rt, candidates)
        return rt.vectors
    if not embedder.configured() or not (st.pos or st.neg or st.anchor_key):
        return rt.vectors
    best = sorted([*st.out.values(), *st.pool.values()], key=lambda c: -c.score)[:VECTORS_TOP]
    now = time.monotonic()
    keys = [k for k in dict.fromkeys([*extra_keys, *(c.key for c in best)])
            if k not in rt.vectors and rt.asked.get(k, 0) < now - ASK_AGAIN_S]
    if keys:
        try:
            async with embedder.EmbedderClient() as e:
                rt.vectors.update(await e.vectors(keys))
        except embedder.EmbedderDown as e:
            log.info("wave: no vectors: %s", e)
        for k in keys:
            rt.asked[k] = now
    return rt.vectors


def _queue_preview_analysis(rt: Runtime, candidates: list[build.Cand]) -> None:
    if rt.analysis_task and not rt.analysis_task.done():
        return
    now = time.monotonic()
    rt.asked = {key: timestamp for key, timestamp in rt.asked.items() if now - timestamp < ASK_AGAIN_S}
    todo = sorted((c for c in candidates if c.sim is None and c.track.source == "dz" and c.key not in rt.asked),
                  key=lambda c: -c.score)[:EMBED_NEW]
    if not todo:
        return
    rt.asked.update((c.key, now) for c in todo)

    async def submit():
        semaphore = asyncio.Semaphore(6)

        async def preview(candidate):
            async with semaphore:
                return await build._preview(candidate.track)

        try:
            async with asyncio.timeout(25):
                urls = await asyncio.gather(*(preview(candidate) for candidate in todo))
                items = [{"key": c.key, "url": url} for c, url in zip(todo, urls, strict=True) if url]
                if items:
                    async with embedder.EmbedderClient() as client:
                        await client.embed(items)
        except (embedder.EmbedderDown, TimeoutError):
            log.debug("wave: preview analysis unavailable")

    rt.analysis_task = asyncio.create_task(submit())
