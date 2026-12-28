"""Recording evidence shared by personal mixes and the wave. Never infer mood from an artist or title."""
import re
from dataclasses import asdict, dataclass

from app.catalog.musicbrainz import normalize_isrc
from app.db import session_scope
from app.mixes import genres, mood_audio
from app.mixes.resolve import library_track
from app.models import Track

VERSION = "mood-1"
# Small editorial reference set, keyed by recording, independent of provider or release.
# A missing axis is deliberately left open. Playlist membership never enters this table.
ANNOTATIONS = {
    "GBBKS1700120": {"sad"},
    "GBSTK0700010": {"calm", "sad"},
    "GBSTK0700013": {"calm", "sad"},
    "USGF19942512": {"calm", "sad"},
    "USGF19942501": {"energetic"},
    "AUAP09000020": {"energetic"},
}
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

    def accepts(self, mood: str) -> bool:
        return all(part in (self.energy, self.tone) for part in mood.split("_"))

    def details(self):
        return asdict(self)


def assess(ref, tags, *, isrc=None, energy=None, mismatch=False, file_tags=None, mbid=None):
    code = normalize_isrc(isrc)
    labels = ANNOTATIONS.get(code, set())
    evidence = genres.expand(tags)
    local = genres.expand(file_tags or set())
    scores = {}
    sources = set()
    for name, terms in DIRECT.items():
        for tag in terms & evidence:
            origin = f"file:{ref}" if tag in local else f"lastfm:{mbid}" if mbid else f"tag:{ref}"
            sources.add(f"{origin}:{tag}")
            scores[name] = max(scores.get(name, 0.), .85 if tag in local else .8)
        if name in labels:
            sources.add(f"annotation:{code}:{name}")
            scores[name] = 1.
        if name == energy and name in ("calm", "energetic"):
            sources.add(f"{mood_audio.PREFIX}{ref}:{name}")
            scores[name] = max(.7, scores.get(name, 0.))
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
    return Assessment(recording, axis("calm", "energetic"), axis("happy", "sad"),
                      tuple(sorted(sources)), scores)


async def resolve(candidates, tags, verified):
    """Evaluate the actual playback version. Never union unrelated catalog and file tags."""
    local = {}
    ids = sorted({c.nd_song_id for c in candidates if c.nd_song_id})
    if ids:
        async with session_scope() as s:
            for i in range(0, len(ids), 500):
                stmt = mood_audio.cached_tracks().where(Track.nd_song_id.in_(ids[i:i+500]))
                for track, payload in await s.execute(stmt):
                    local[track.nd_song_id] = track, (payload or {}).get("v", {}).get("energy")
    result = {}
    for c in candidates:
        ref = f"nd:{c.nd_song_id}" if c.nd_song_id else c.track.ref
        row, energy = local.get(c.nd_song_id, (None, None))
        code = normalize_isrc(c.track.isrc)
        local_code = normalize_isrc(row.isrc) if row else None
        conflict = bool((code and local_code and code != local_code) or
                        (ref in verified and c.track.ref in verified and verified[ref] != verified[c.track.ref]))
        result[c.track.ref] = assess(ref, tags.get(ref, set()), isrc=local_code if c.nd_song_id else code,
                                     energy=energy, mismatch=conflict, mbid=verified.get(ref),
                                     file_tags=set(re.split(r"[;,/]", row.genre)) if row and row.genre else None)
    return result


async def library_candidates(mood=None):
    """Include local versions even when external retrieval is unavailable."""
    async with session_scope() as s:
        rows = await s.execute(mood_audio.cached_tracks().order_by(Track.acquired_at.desc(), Track.id.desc()).limit(1500))
        matches = []
        for row, payload in rows:
            ref = f"nd:{row.nd_song_id}"
            result = assess(ref, set(re.split(r"[;,/]", row.genre or "")), isrc=row.isrc,
                            energy=(payload or {}).get("v", {}).get("energy"))
            eligible = result.accepts(mood) if mood else bool(result.energy or result.tone)
            if eligible:
                matches.append(library_track(row).model_copy(update={
                    "source": "nd", "id": row.nd_song_id, "ref": ref,
                }))
                if len(matches) == 300:
                    break
        return matches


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
