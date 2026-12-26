"""Normalized, hierarchical genre evidence from files and verified recording tags."""

import re
import unicodedata

from sqlalchemy import select

from app.catalog.recordings import identities
from app.db import session_scope
from app.models import Recording, Track

ALIASES = {
    "alternative music": "alternative", "alternativmusik": "alternative",
    "vaihtoehtoinen": "alternative", "альтернативная музыка": "alternative",
    "alt rock": "alternative rock", "indie-rock": "indie rock", "dnb": "drum and bass",
    "drum & bass": "drum and bass", "рок": "rock", "метал": "metal", "эмбиент": "ambient",
    "электроника": "electronic", "электронная музыка": "electronic", "elektro": "electronic",
    "electro": "electronic", "поп": "pop", "танцевальная музыка": "dance",
    "джаз": "jazz", "хип-хоп": "hip hop", "hip-hop": "hip hop",
}
PARENT = {
    "alternative rock": "rock", "art rock": "rock", "indie rock": "rock", "hard rock": "rock",
    "progressive rock": "rock", "psychedelic rock": "rock", "punk rock": "rock",
    "thrash metal": "metal", "death metal": "metal", "heavy metal": "metal",
    "drum and bass": "electronic", "techno": "electronic", "ambient": "electronic",
    "downtempo": "electronic", "house": "electronic", "dance pop": "pop", "synthpop": "pop",
    "bebop": "jazz", "smooth jazz": "jazz",
}
MOOD_GENRES = {
    "calm": {"ambient", "chill", "chillout", "downtempo", "lo-fi", "lounge", "sleep", "relaxation",
             "эмбиент", "лаунж"},
    "energetic": {"dance", "dance pop", "drum and bass", "hard rock", "hardcore", "metal", "punk",
                  "techno", "thrash metal", "танцевальная музыка", "метал", "панк", "техно"},
    "happy": {"happy", "feel good", "party", "disco", "funk", "power pop", "диско", "фанк"},
    "sad": {"sad", "melancholy", "melancholic", "sadcore", "slowcore", "dark ambient", "меланхолия"},
}
MOOD_TITLES = {"calm": "Спокойное", "energetic": "Энергичное", "happy": "Радостное", "sad": "Меланхоличное"}
MOOD_PLAYLISTS = {"calm": "Chill Hits", "energetic": "Workout Hits", "happy": "Feel Good", "sad": "Sad Songs"}
MOOD_OPPOSITES = {"calm": "energetic", "energetic": "calm", "happy": "sad", "sad": "happy"}
NOISE = {"music", "favorite", "favorites", "seen live", "all", "unknown", "00s", "90s", "80s"}


def normalize(value: str) -> str:
    value = " ".join(unicodedata.normalize("NFKC", value).casefold().split())
    return ALIASES.get(value, value)


def expand(tags: set[str]) -> set[str]:
    found = {value for tag in tags if (value := normalize(tag)) and value not in NOISE}
    return found | {PARENT[tag] for tag in found if tag in PARENT}


async def evidence(refs: set[str]) -> dict[str, set[str]]:
    if not refs:
        return {}
    local_ids = sorted(ref[3:] for ref in refs if ref.startswith("nd:"))
    tags: dict[str, set[str]] = {}
    async with session_scope() as session:
        for offset in range(0, len(local_ids), 500):
            stmt = select(Track.nd_song_id, Track.genre).where(
                Track.nd_song_id.in_(local_ids[offset:offset + 500]), Track.genre.is_not(None))
            for song_id, genre in await session.execute(stmt):
                tags[f"nd:{song_id}"] = {tag.strip().casefold() for tag in re.split(r"[;,/]", genre)}
        mbids = await identities(session, refs)
        recordings = sorted(set(mbids.values()))
        recorded = {}
        for offset in range(0, len(recordings), 500):
            stmt = select(Recording.mbid, Recording.metadata_json).where(
                Recording.mbid.in_(recordings[offset:offset + 500]))
            for mbid, metadata in await session.execute(stmt):
                recorded[mbid] = {item["name"].strip().casefold() for item in metadata.get("lastfm_track_tags", [])
                                  if item.get("name")}
    for ref, mbid in mbids.items():
        tags.setdefault(ref, set()).update(recorded.get(mbid, ()))
    return tags


async def library_candidates(wanted: set[str]):
    """Find tagged local files even when no external generator returns their catalog refs."""
    from app.mixes.resolve import library_track

    async with session_scope() as session:
        rows = await session.stream_scalars(select(Track).where(
            Track.nd_song_id.is_not(None), Track.genre.is_not(None),
        ).order_by(Track.acquired_at.desc(), Track.id.desc()).execution_options(yield_per=200))
        matches = []
        async for row in rows:
            if wanted & expand(set(re.split(r"[;,/]", row.genre))):
                matches.append(library_track(row).model_copy(update={
                    "ref": f"nd:{row.nd_song_id}", "source": "nd", "id": row.nd_song_id,
                }))
                if len(matches) >= 300:
                    break
        return matches
