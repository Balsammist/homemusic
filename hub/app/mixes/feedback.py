"""Continuous playback evidence. Explicit decisions are handled by the favorite ledger."""
from __future__ import annotations

from dataclasses import replace

from app.mixes.taste_snapshot import TasteEvent


def playback_events(events):
    """Use a terminal report once, even when a client retries with a new event id."""
    ended = set()
    for event in events:
        if event.kind in ("skip", "finish", "error", "interrupted"):
            key = event.client, event.device_id, event.playback_id
            if event.playback_id and key in ended:
                continue
            ended.add(key)
            if event.listened_ms is not None:
                event = replace(event, position_s=max(0, event.listened_ms) / 1000)
        yield event


def signal(event: TasteEvent, duration: float | None, *, manual: bool, automatic: bool) -> float:
    if event.kind not in ("skip", "finish"):
        return 0.
    # A natural end reached by seeking is weak evidence. Very short complete songs
    # still earn full credit. Historical clients may only report an end marker.
    seconds = max(0., event.position_s or 0.)
    fraction = min(1., seconds / duration) if duration and duration > 0 else None
    if event.kind == "finish":
        completed = 1. if event.listened_ms is None or fraction is None else fraction
        return (1.5 if automatic else 2.) * completed
    if event.position_s is None:
        return 0.
    # A skip fades to neutral at 30 seconds or halfway through a short track.
    # Scanning a manually chosen album is much weaker evidence of rejection.
    early = max(0., 1 - seconds / 30) * max(0., 1 - 2 * (fraction or 0.))
    penalty = .25 if event.end_reason == "selected_other" else .5 if manual else 1.
    if not fraction:
        return -early * penalty
    pivot = min(.5, 30 / duration)
    late = max(0., (fraction - pivot) / (1 - pivot))
    return (1.5 if automatic else 2.) * late ** 2 - early * penalty
