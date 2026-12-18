"""Optional read-only public ListenBrainz artist radio."""

import asyncio

from app.catalog.cache import cached
from app.catalog.musicbrainz import map_recording, normalize_mbid
from app.catalog.recordings import identities, matches_recording
from app.db import session_scope
from app.mixes.resolve import resolve_hit
from app.mixes.sources import Hit
from app.net import make_client, request_with_backoff
from app.services import svc


HOST = "api.listenbrainz.org"
LIMIT = 8


async def recording_ids(artist_id: str) -> list[str]:
    async def fetch() -> list[str]:
        async with make_client(proxy_hosts={HOST}, timeout=6) as client:
            response = await request_with_backoff(
                client, "GET", f"https://{HOST}/1/lb-radio/artist/{artist_id}", retries=0,
                params={"mode": "medium", "max_similar_artists": 4, "max_recordings_per_artist": 2,
                        "pop_begin": 20, "pop_end": 100},
            )
            response.raise_for_status()
            payload = response.json()
        if not isinstance(payload, dict):
            raise ValueError("unexpected ListenBrainz radio shape")
        refs = dict.fromkeys(ref for rows in payload.values() if isinstance(rows, list) for row in rows
                             if isinstance(row, dict) and (ref := normalize_mbid(row.get("recording_mbid"))))
        return list(refs)[:LIMIT]

    return await cached(f"listenbrainz:radio:1:{artist_id}", 86400, fetch)


async def radio(seeds):
    """Use only the public artist UUID derived from a verified recording."""
    if svc.musicbrainz is None or not seeds:
        return []
    refs = [t.ref or (f"nd:{t.nd_song_id}" if t.nd_song_id else None) for t in seeds[:4]]
    async with session_scope() as session:
        verified = await identities(session, {ref for ref in refs if ref})
    seed_id = next((verified[ref] for ref in refs if ref in verified), None)
    if not seed_id:
        return []
    async with asyncio.timeout(18):
        source = await svc.musicbrainz.lookup_recording(seed_id)
        artist = map_recording(source).artist_ref
        if not artist or not (artist_id := normalize_mbid(artist.removeprefix("mb:"))):
            return []
        recordings = await recording_ids(artist_id)

        async def playable(mbid):
            try:
                record = await svc.musicbrainz.lookup_recording(mbid)
                track = map_recording(record)
                if not track.artist or not track.title or not track.duration_s:
                    return None
                match = await resolve_hit("listenbrainz", Hit(track.artist, track.title, track.duration_s, mbid))
                return match if match and matches_recording(match, record) else None
            except Exception:
                return None

        found = await asyncio.gather(*(playable(mbid) for mbid in recordings))
        return [track for track in found if track is not None]
