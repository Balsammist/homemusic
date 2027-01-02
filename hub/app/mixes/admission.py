"""Decide whether a mix or a wave can use a candidate, without updating the candidate."""

from __future__ import annotations

from datetime import timedelta
from typing import TYPE_CHECKING, NamedTuple

from app.matching.normalize import fingerprint, split_version, version_kind
from app.mixes.taste import artist_key
from app.mixes.taste_math import V2Profile

if TYPE_CHECKING:
    from app.catalog.models import CatalogTrack
    from app.config import MixesCfg
    from app.mixes.taste import Profile

BANNED_VERSIONS = frozenset(
    {"karaoke", "instrumental", "cover", "slowed", "sped up", "8d", "bass boosted", "remix", "live"}
)
UNFAMILIAR_MAX_LISTENS = 5
RECENT_DAYS = 3


class Decision(NamedTuple):
    reason: str | None
    familiar: bool


def decide(
    track: CatalogTrack,
    profile: Profile,
    cfg: MixesCfg,
    *,
    nd_song_id: str | None,
    familiar: bool,
    repeat_days: int | None = None,
) -> Decision:
    """Preserve the incoming familiarity on early exits. V2 determines it before checking repeats."""
    ref = track.ref if track.source == "dz" else None
    if profile.disliked(ref=ref, nd_song_id=nd_song_id, artist=track.artist, artist_ref=track.artist_ref):
        return Decision("disliked", familiar)
    if version_kind(split_version(track.title)[1]) in BANNED_VERSIONS:
        return Decision("version", familiar)
    if track.duration_s and not cfg.min_duration_s <= track.duration_s <= cfg.max_duration_s:
        return Decision("duration", familiar)

    fp = fingerprint(track.artist, track.title)
    known = profile.find(ref=ref, nd_song_id=nd_song_id, fp=fp)
    if isinstance(profile, V2Profile):
        familiar = bool(known and (known.liked or known.heard30))
        if repeat_days is None:
            if (known and known.key in profile.recent_keys) or fp in profile.recent_keys:
                return Decision("recent", familiar)
        elif (
            repeat_days and known and known.last_heard and known.last_heard >= profile.now - timedelta(days=repeat_days)
        ):
            return Decision("recent", familiar)
        return Decision(None, familiar)

    if known is None:
        return Decision(None, profile.artist_listens.get(artist_key(track.artist), 0) > UNFAMILIAR_MAX_LISTENS)
    if known.score < 0:
        return Decision("negative_score", familiar)
    days = RECENT_DAYS if repeat_days is None else repeat_days
    if days and known.last_played and known.last_played >= profile.now - timedelta(days=days):
        return Decision("recent", familiar)
    return Decision(None, True)
