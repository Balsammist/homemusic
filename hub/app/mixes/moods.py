"""Recording evidence shared by personal mixes and the wave. Never infer mood from an artist or title."""
import re
from dataclasses import asdict, dataclass

from sqlalchemy import func, select

from app.catalog.models import CatalogTrack
from app.catalog.musicbrainz import normalize_isrc
from app.db import session_scope
from app.mixes import genres, mood_audio, mood_catalog, mood_themes
from app.mixes.resolve import library_track
from app.models import Mix, MixItem, PersonalMixSeries, Track

VERSION = "mood-3"
LIBRARY_LIMIT_PER_MOOD = 300
# Recording IDs only link evidence to the playable edition. Never assign
# mood by ID, title, artist or a listener's personal feedback.
# Broad genre associations (e.g. funk -> happy) are insufficient. Strong
# contrary styles still veto a weak or contradictory calm tag.
DIRECT = {
    "calm": {"calm", "quiet", "peaceful", "relaxing", "спокойное", "тихое", "chill", "ambient",
             "downtempo", "relaxation", "chillout", "sleep", "dark ambient"},
    "energetic": {"energetic", "high energy", "энергичное", "hard rock", "hardcore", "thrash metal",
                  "death metal", "drum and bass"},
    "happy": {"happy", "feel good", "joyful", "cheerful", "радостное", "весёлое"},
    "sad": {"sad", "melancholy", "melancholic", "sadcore", "dark ambient", "грустное", "меланхолия"},
}


@dataclass(frozen=True)
class Assessment:
    recording: str
    energy: str | None
    tone: str | None
    sources: tuple[str, ...]
    confidence: dict[str, float]
    version: str = VERSION
    themes: tuple[str, ...] = ()

    def accepts(self, mood: str) -> bool:
        return mood in self.themes or all(part in (self.energy, self.tone) for part in mood.split("_"))

    def details(self):
        return asdict(self)


def assess(ref, tags, *, isrc=None, energy=None, tone=None, mismatch=False, file_tags=None, mbid=None, features=None):
    code = normalize_isrc(isrc)
    evidence = genres.expand(tags)
    local = genres.expand(file_tags or set())
    scores = {}
    sources = set()
    for name, terms in DIRECT.items():
        for tag in terms & evidence:
            origin = f"file:{ref}" if tag in local else f"lastfm:{mbid}" if mbid else f"tag:{ref}"
            sources.add(f"{origin}:{tag}")
            scores[name] = max(scores.get(name, 0.), .85 if tag in local else .8)
        if (name in ("calm", "energetic") and name == energy) or (name in ("happy", "sad") and name == tone):
            sources.add(f"{mood_audio.prefix()}{ref}:{name}")
            scores[name] = max(.7, scores.get(name, 0.))
    if features:
        for name in filter(None, features.axes()):
            scores[name] = max(.7, scores.get(name, 0.))
            sources.add(f"catalog-features-1:{ref}:{name}")
    if "metal" in evidence:
        scores.setdefault("energetic", .4)
        sources.add(f"tag:{ref}:metal")
    if mismatch:
        sources.add("identity_conflict")

    def axis(left, right):
        if mismatch or (left in scores and right in scores):
            return None
        return next((k for k in (left, right) if scores.get(k, 0.) >= .7), None)

    recording = f"mb:{mbid}" if mbid else f"isrc:{code}" if code else ref
    themes = ()
    conflict = ("calm" in scores and "energetic" in scores) or ("happy" in scores and "sad" in scores)
    if features and not mismatch and not conflict:
        themes = mood_themes.matching(features)
        if themes:
            sources.add(f"catalog-features-1:{ref}:themes")
    return Assessment(recording, axis("calm", "energetic"), axis("happy", "sad"),
                      tuple(sorted(sources)), scores, themes=themes)


async def resolve(candidates, tags, verified):
    """Evaluate the actual playback version. Never union unrelated catalog and file tags."""
    index = await mood_catalog.descriptors()
    local = {}
    ids = sorted({c.nd_song_id for c in candidates if c.nd_song_id})
    if ids:
        async with session_scope() as s:
            for i in range(0, len(ids), 500):
                stmt = mood_audio.cached_tracks().where(Track.nd_song_id.in_(ids[i:i+500]))
                for track, payload in await s.execute(stmt):
                    local[track.nd_song_id] = track, (payload or {}).get("v", {})
    result = {}
    for c in candidates:
        ref = f"nd:{c.nd_song_id}" if c.nd_song_id else c.track.ref
        row, audio = local.get(c.nd_song_id, (None, {}))
        code = normalize_isrc(c.track.isrc)
        local_code = normalize_isrc(row.isrc) if row else None
        conflict = bool((code and local_code and code != local_code) or
                        (ref in verified and c.track.ref in verified and verified[ref] != verified[c.track.ref]))
        result[c.track.ref] = assess(ref, tags.get(ref, set()), isrc=local_code if c.nd_song_id else code,
                                     energy=audio.get("energy"), tone=audio.get("tone"),
                                     features=mood_catalog.match(index, row or c.track) if index else None,
                                     mismatch=conflict, mbid=verified.get(ref),
                                     file_tags=set(re.split(r"[;,/]", row.genre)) if row and row.genre else None)
    return result


async def library_candidates(mood=None):
    """A shared edition gets the union of each card's newest local matches."""
    remaining = dict.fromkeys([mood] if mood else genres.MOOD_TITLES, LIBRARY_LIMIT_PER_MOOD)
    async with session_scope() as s:
        rows = await s.execute(mood_audio.cached_tracks().order_by(Track.acquired_at.desc(), Track.id.desc()).limit(1500))
        matches = []
        for row, payload in rows:
            ref = f"nd:{row.nd_song_id}"
            audio = (payload or {}).get("v", {})
            result = assess(ref, set(re.split(r"[;,/]", row.genre or "")), isrc=row.isrc,
                            energy=audio.get("energy"), tone=audio.get("tone"))
            eligible = [name for name in remaining if result.accepts(name)]
            if not eligible:
                continue
            matches.append(library_track(row).model_copy(update={
                "source": "nd", "id": row.nd_song_id, "ref": ref,
            }))
            for name in eligible:
                remaining[name] -= 1
                if not remaining[name]:
                    del remaining[name]
            if not remaining:
                break
        return matches


async def saved_candidates(user_id: int, mood: str) -> list[CatalogTrack]:
    """Bounded local candidates from recent editions, rechecked against today's filters."""
    mood_key = "sad" if mood == "calm_sad" else mood
    return await recent_candidates(user_id, {mood_key}, 360)


async def recent_candidates(user_id: int, moods: set[str], limit: int) -> list[CatalogTrack]:
    """An account's previous candidates are a source of metadata, never a taste signal."""
    async with session_scope() as s:
        stmt = select(MixItem.features_json).join(Mix, Mix.id == MixItem.mix_id).join(
            PersonalMixSeries, PersonalMixSeries.id == Mix.personal_series_id,
        ).where(Mix.user_id == user_id, PersonalMixSeries.user_id == user_id,
                MixItem.state == "active", func.json_extract(PersonalMixSeries.anchors, "$.mood").in_(moods),
        ).order_by(Mix.id.desc(), MixItem.position).limit(limit)
        unique = {}
        for row in await s.scalars(stmt):
            if row and row.get("track"):
                track = CatalogTrack.model_validate(row["track"])
                unique.setdefault(track.ref, track)
        return list(unique.values())

def affinity(candidate, profile, similarity=0.):
    track = profile.find(ref=candidate.track.ref, nd_song_id=candidate.nd_song_id)
    if track and track.score > 0:
        return "track", min(1., track.score / 2)
    artist = profile.artists.get(candidate.artist, 0.)
    if artist > 0:
        return "artist", min(1., artist)
    if candidate.nd_song_id:
        return "library", .5
    if similarity >= .35:
        return "facet", min(1., similarity)
    if any(key.startswith("direction_") for key in candidate.gens):
        return "direction", .25
    return None, 0.
