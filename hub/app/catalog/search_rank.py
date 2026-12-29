"""Search intent and tie breaking. No artist dictionary or external listening profile."""
from __future__ import annotations

import asyncio
import re
import time
import unicodedata
from collections import OrderedDict
from dataclasses import dataclass, field
from functools import lru_cache
from typing import NamedTuple
from weakref import WeakKeyDictionary

from rapidfuzz.distance import DamerauLevenshtein
from sqlalchemy import func, select
from sqlalchemy.ext.asyncio import AsyncSession
from unidecode import unidecode

from app.config import get_settings
from app.mixes.taste import artist_key
from app.mixes.taste_math import V2Profile, calculate_profile, visible_events
from app.mixes.taste_snapshot import TasteEvent, TasteSnapshot, TrackMetadata
from app.models import PlayEvent, Track, utcnow

# Keyed by database and account. Progress heartbeats do not invalidate a profile.
_profiles = OrderedDict()
_SIGNALS = ("like", "unlike", "dislike", "undislike", "finish", "skip")


async def profile(s: AsyncSession, user_id: int, *, quick: bool = False) -> V2Profile:
    key = (s.get_bind(), user_id)
    criteria = (PlayEvent.user_id == user_id, PlayEvent.kind.in_(_SIGNALS),
                PlayEvent.superseded_scrobble.is_(False))
    revision = await s.scalar(select(func.max(PlayEvent.id)).where(*criteria))
    cached = _profiles.get(key)
    if cached and cached[0] == revision and time.monotonic() - cached[1] < 45:
        return cached[2]
    now = utcnow()
    if quick:
        # A first keystroke must not wait for a cold journal replay.
        return V2Profile(user_id, now)
    fields = TasteEvent.__dataclass_fields__
    metadata = {}
    rows = await s.scalars(select(PlayEvent).where(*criteria).order_by(PlayEvent.id.desc()).limit(5000))
    rows = list(rows)
    events = tuple(TasteEvent(**{k: getattr(row, k) for k in fields}) for row in rows)
    events = visible_events(TasteSnapshot(user_id, events), now, "available-at")
    details = {row.id: row.track_metadata for row in rows if isinstance(row.track_metadata, dict)}
    for row in reversed(events):
        if row.target_type != "track" or row.id not in details:
            continue
        info = details[row.id]
        credits = info.get("artists") or []
        artist = (credits[0].get("name") if isinstance(credits, list) and credits and isinstance(credits[0], dict)
                  else None)
        artist = artist or info.get("artist_credit")
        if isinstance(artist, str) and artist:
            metadata.setdefault((row.ref, row.nd_song_id), TrackMetadata(
                row.ref, row.nd_song_id, artist, info.get("title") or ""))
    # Older players sometimes only supply a local song ID.
    missing = {e.nd_song_id for e in events if e.nd_song_id and (e.ref, e.nd_song_id) not in metadata}
    if missing:
        for song, artist, title in await s.execute(select(Track.nd_song_id, Track.artist, Track.title)
                                                  .where(Track.nd_song_id.in_(missing))):
            metadata[None, song] = TrackMetadata(None, song, artist, title)
    result = calculate_profile(TasteSnapshot(user_id, events, metadata=tuple(metadata.values())),
                               now=now, timezone=get_settings().timezone)
    _profiles[key] = revision, time.monotonic(), result
    _profiles.move_to_end(key)
    if len(_profiles) > 32:
        _profiles.popitem(last=False)
    return result


@lru_cache(maxsize=32768)
def words(text: str) -> str:
    text = unicodedata.normalize("NFKC", text.replace("№", " ")).casefold().replace("ё", "е")
    text = re.sub(r"(?<=\b\w)\.(?=\w\b)", "", text)
    return " ".join(re.findall(r"[^\W_]+", text))


def dots(text: str) -> str:
    """Unify typographic variants of dot/dash names without dropping their separators."""
    text = unicodedata.normalize("NFKC", text).translate(str.maketrans("・•·⋅—–−", "....---"))
    return " ".join(text.split()) if re.fullmatch(r"[.\s-]+", text) and "." in text and "-" in text else ""


@lru_cache(maxsize=4096)
def initials(name: str) -> str:
    tokens = words(name).split()
    return "".join(w[0] for w in tokens) if len(tokens) >= 3 else ""


def match(q: str, value: str) -> int:
    if not q or not value:
        return 0
    if q == value:
        return 100
    if value.startswith(q):
        return 80
    if q in value:
        return 68
    if " " in q and q.partition(" ")[0] in value and q.rpartition(" ")[2] in value:
        parts = value.split()
        if all(any(part.startswith(token) for part in parts) for token in q.split()):
            return 60
    if len(q) >= 5 and DamerauLevenshtein.distance(q, value, score_cutoff=1) <= 1:
        return 52
    return 0


@dataclass
class Intent:
    raw: str
    taste: V2Profile
    artist: str = ""
    title: str = ""
    completions: list[str] = field(default_factory=list, init=False)
    artist_keys: dict[str, str] = field(default_factory=dict, init=False)

    def __post_init__(self):
        self.query = words(self.raw)
        self.latin = unidecode(self.query).lower()
        self.symbols = dots(self.raw)
        self.morse = self.query in {"morse code", "morse", "морзе", "азбука морзе", "код морзе"}

    def resolve(self, names):
        """Prefer a literal name over its initials. Never rewrite a provider's original query."""
        q = self.query
        matches = []
        for name in names:
            full = words(name)
            if not full:
                continue
            for alias in (full, initials(name)):
                if not alias:
                    continue
                if q == alias or q.startswith(alias + " ") or q.endswith(" " + alias):
                    rest = q[len(alias):] if q.startswith(alias) else q[:-len(alias)]
                    matches.append((len(alias), alias == full, self.affinity(name), name, rest.strip()))
        if matches:
            *_, self.artist, self.title = max(matches)

    def affinity(self, artist: str, ref=None, nd=None) -> float:
        if not (self.taste.artists or self.taste.disliked_artists or self.taste.tracks):
            return 0.
        if artist not in self.artist_keys:
            self.artist_keys[artist] = artist_key(artist)
        key = self.artist_keys[artist]
        track = self.taste.find(ref=ref, nd_song_id=nd)
        if key in self.taste.disliked_artists or (track and track.key in self.taste.explicit_negative_keys):
            return -12.
        return max(-10., min(10., self.taste.artists.get(key, 0.) * 2)) + (
            max(-6., min(6., track.score * 2)) if track else 0.)

    def artist_match(self, name: str) -> int:
        if self.morse and dots(name):
            return 105
        if self.symbols:
            return match(self.symbols, dots(name))
        if not self.query:
            return 100 if self.raw.casefold() == name.casefold() else 0
        if self.query == initials(name):
            return 100
        return match(self.query, words(name))

    def relevance(self, artist: str, title: str, album: str | None = None) -> float:
        if self.symbols or (self.morse and dots(artist)):
            return max(self.artist_match(artist), match(self.symbols, dots(title)))
        if not self.query:
            return max(self.artist_match(artist), 100 if title.casefold() == self.raw.casefold() else 0)
        name, song = words(artist), words(title)
        if self.artist and self.title and name == words(self.artist):
            if score := match(self.title, song):
                return score + 25
        q = self.query
        if song == q:
            return 100
        score = max(match(q, song), min(85, self.artist_match(artist)), match(q, words(album or "")) * .7)
        if " " in q:
            score = max(score, match(q, f"{name} {song}"), match(q, f"{song} {name}"))
        if not score and not (artist.isascii() and title.isascii() and q.isascii()):
            score = match(self.latin, unidecode(f"{name} {song}").lower()) * .8
        return score

    def score(self, track) -> tuple:
        artist = track.artist
        relevance = self.relevance(artist, track.title, getattr(track, "album_title", None) or getattr(track, "album", ""))
        if not relevance:
            return 0, 0
        rank = min(1., max(0., (getattr(track, "rank", None) or 0) / 1_000_000))
        affinity = self.affinity(artist, getattr(track, "ref", None), getattr(track, "nd_song_id", None))
        return relevance, affinity + 8 * rank

    def artist_score(self, artist) -> tuple:
        return self.artist_match(artist.name), self.affinity(artist.name) + min(6, (artist.nb_fans or 0) ** .25 / 8)


class _Entry(NamedTuple):
    id: int
    artist: str
    title: str
    album: str | None
    nd_song_id: str | None


# Reuse the small projection across keystrokes only. A submitted search always reads current tags.
_libraries = WeakKeyDictionary()


def _top(intent: Intent, rows: list[_Entry], names: set[str], limit: int) -> list[int]:
    names = names.union(intent.taste.artist_names.values())
    intent.resolve(names)
    intent.completions = sorted((name for name in names if intent.artist_match(name) >= 68),
                                key=lambda name: (-intent.artist_match(name), -intent.affinity(name), name))[:3]
    if intent.artist and intent.title:
        intent.completions.insert(0, f"{intent.artist} {intent.title}")
    hits = []
    for row in rows:
        if score := intent.relevance(row.artist, row.title, row.album):
            hits.append((score, intent.affinity(row.artist, nd=row.nd_song_id), row.id))
    return [i for _, _, i in sorted(hits, reverse=True)[:limit]]


async def library(s: AsyncSession, intent: Intent, limit: int = 20, *, quick: bool = False) -> list[Track]:
    db = s.get_bind()
    cached = _libraries.get(db)
    if quick and cached and time.monotonic() - cached[0] < 5:
        _, rows, names = cached
    else:
        result = await s.execute(select(Track.id, Track.artist, Track.title, Track.album, Track.nd_song_id))
        rows = [_Entry(*r) for r in result]
        names = {row.artist for row in rows}
        _libraries[db] = time.monotonic(), rows, names
    if len(rows) > 1000:
        ids = await asyncio.to_thread(_top, intent, rows, names, limit)
    else:
        ids = _top(intent, rows, names, limit)
    if not ids:
        return []
    found = await s.scalars(select(Track).where(Track.id.in_(ids)))
    by_id = {t.id: t for t in found}
    return [by_id[i] for i in ids if i in by_id]
