"""Build independent personalized mixes and match their recurring taste clusters."""

import asyncio
import hashlib
import math
from collections import Counter, defaultdict
from dataclasses import dataclass, replace
from itertools import chain

from app.catalog.models import split_ref
from app.mixes import build, embedder, genres, moods, personal_select, vocal
from app.mixes.taste import TasteTrack, artist_key
from app.services import svc

DIRECTION_BUDGET_S = 29


def group_tracks(profile, *, day_key=None, supermix=True):
    from app.mixes.taste_select import facet_names
    positive = {t.key: t for t in profile.tracks.values()
                if t.score > 0 and (t.ref or t.nd_song_id)}
    def ordered(members):
        if day_key is None:
            return sorted(members, key=lambda t: (-t.score, t.key))
        def priority(t):
            digest = hashlib.sha256(f"{day_key}|{t.key}".encode()).digest()
            uniform = (int.from_bytes(digest[:8], "big") + 1) / (2**64 + 1)
            return -math.log(uniform) / max(t.score, 0.001), t.key

        return sorted(members, key=priority)

    groups = []
    used = set()
    if getattr(profile, "geometry", None):
        for facet in sorted(facet_names(profile), key=lambda f: (-f["weight"], f["id"])):
            members = ordered(positive[k] for k in facet["members"] if k in positive and k not in used)
            if len(members) >= 2:
                groups.append({"id": facet["id"], "title": " / ".join(facet["artists"]) or members[0].artist,
                               "members": members[:40], "anchors": members[:120]})
                used.update(t.key for t in members)
            if len(groups) == 6:
                break
    if len(groups) < 6:
        artists = defaultdict(list)
        for t in positive.values():
            if t.artist and t.key not in used:
                artists[artist_key(t.artist)].append(t)
        for artist, members in sorted(artists.items(), key=lambda kv: (-sum(t.score for t in kv[1]), kv[0])):
            if len(members) >= 2:
                ranked = ordered(members)
                selected = ranked[:40]
                groups.append({"id": f"artist:{artist}", "title": selected[0].artist,
                               "members": selected, "anchors": ranked[:120]})
            if len(groups) == 6:
                break
    # Round-robin across actual groups: no decorative empty directions.
    if supermix and len(groups) > 1:
        mixed, seen = [], set()
        for i in range(max(len(g["members"]) for g in groups)):
            for g in groups:
                if i < len(g["members"]) and g["members"][i].key not in seen:
                    t = g["members"][i]
                    mixed.append(t)
                    seen.add(t.key)
        groups.insert(0, {"id": "supermix", "title": "Супермикс", "members": mixed[:120]})
    return groups


@dataclass
class Direction:
    title: str
    anchors: dict
    songs: list[build.Cand]


def kind(anchors: dict) -> str:
    if anchors.get("mood"):
        return "mood"
    for special in ("new_releases", "supermix"):
        if f"series:{special}" in anchors.get("tracks", ()):
            return special
    return "daily"


@dataclass
class Refresh:
    title: str
    anchors: dict
    previous: list[build.Cand]
    occupied: list[build.Cand]
    job_id: int


def recurring_series(directions: list[Direction], previous: dict[str, dict]) -> dict[int, str]:
    """Use overlapping tracks first, then dominant artists, with one series per direction."""
    def overlap(a, b):
        left, right = set(a), set(b)
        return len(left & right) / len(left | right) if left or right else 0

    preferences = []
    for index, direction in enumerate(directions):
        for series_id, anchors in previous.items():
            current_kind = kind(direction.anchors)
            if current_kind != kind(anchors):
                continue
            if current_kind != "daily":
                if current_kind != "mood" or direction.anchors["mood"] == anchors["mood"]:
                    preferences.append((-1., -1., series_id, index))
                continue
            tracks = overlap(direction.anchors["tracks"], anchors.get("tracks", []))
            artists = overlap(direction.anchors["artists"], anchors.get("artists", []))
            if tracks >= .15 or artists >= .5:
                preferences.append((-tracks, -artists, series_id, index))
    assigned, used = {}, set()
    for _, _, series_id, index in sorted(preferences):
        if index not in assigned and series_id not in used:
            assigned[index] = series_id
            used.add(series_id)
    return assigned


async def direction_candidates(catalog, artist_id, slots):
    """Use a bounded mix of top tracks and artist radio within one direction.

    Thirteen top lists alone can supply only 26 tracks at the default artist cap.
    Spend four of the same thirteen requests on broader radio recommendations.
    Keep completed batches if a slow peer consumes the remaining time.
    """
    batches = {}

    async def fetch(key, radio):
        try:
            async with slots:
                if radio:
                    rows = await catalog.get_artist_radio(key)
                else:
                    rows = await catalog.get_artist_top(key, limit=4)
        except Exception:
            return
        batches[key, radio] = rows

    async def related_ids():
        try:
            async with slots:
                related = await catalog.get_artist_related(artist_id)
        except Exception:
            return []
        return [a.id for a in related if a.id != artist_id]

    ids = [artist_id]
    try:
        async with asyncio.timeout(DIRECTION_BUDGET_S), asyncio.TaskGroup() as tasks:
            tasks.create_task(fetch(artist_id, True))
            tasks.create_task(fetch(artist_id, False))
            ids.extend(dict.fromkeys(await related_ids()))
            for key in ids[1:4]:
                tasks.create_task(fetch(key, True))
            for key in ids[1:9]:
                tasks.create_task(fetch(key, False))
    except TimeoutError:
        pass
    # Stable ordering even when provider responses finish out of order.
    ordered = [batches[key, radio] for key in ids for radio in (False, True) if (key, radio) in batches]
    unique = {}
    for track in build._interleave(ordered):
        if track.ref and track.artist and track.title:
            unique.setdefault(track.ref, track)
    return list(unique.values())


async def directions(profile, user, mode, period, cfg, *, refresh: Refresh | None = None
                     ) -> tuple[str, list[Direction]]:
    from sqlalchemy import select

    from app.auth import user_navidrome
    from app.catalog.recordings import identities
    from app.db import session_scope
    from app.mixes.taste_select import prepare, select_profile_seeds
    from app.models import Track

    requested = kind(refresh.anchors) if refresh else None

    async with user_navidrome(user) as nd:
        unnamed = [t for t in profile.tracks.values() if t.score > 0 and not t.artist and (t.ref or t.nd_song_id)]
        if unnamed:
            recovered = await hydrate_tracks([{"members": unnamed[:120]}], nd)
            for t in unnamed[:120]:
                t.track = recovered[t.key]
                t.artist, t.title, t.duration_s = t.track.artist, t.track.title, t.track.duration_s
        await prepare(profile)
        groups = group_tracks(profile, day_key=f"{user.id}:{period}", supermix=False)
        if not groups and profile.picked_artists:
            # An onboarding artist provides a real direction before there is track history.
            seeds = await build.cold_seeds(profile, 12)
            starter = replace(profile, tracks={seed.key: replace(seed, score=1) for seed in seeds}, geometry=None)
            groups = group_tracks(starter, day_key=f"{user.id}:{period}", supermix=False)
        if refresh and requested == "daily":
            preferred = refresh.anchors.get("artists", [])
            previous_refs = set().union(*(personal_select.refs(c) for c in refresh.previous))
            matches = [t for t in profile.tracks.values() if t.score > 0 and (t.ref or t.nd_song_id)
                       and (artist_key(t.artist) in preferred or t.ref in previous_refs
                            or f"nd:{t.nd_song_id}" in previous_refs)]
            matched_refs = {t.ref or f"nd:{t.nd_song_id}" for t in matches}
            matches.extend(TasteTrack(key=c.track.ref, ref=c.track.ref, artist=c.track.artist, title=c.track.title,
                                      nd_song_id=c.nd_song_id, track=c.track, score=1)
                           for c in refresh.previous if c.track.ref not in matched_refs and c.artist in preferred)
            if matches:
                matched_keys = {t.key for t in matches}
                closest = max(groups, key=lambda g: sum(t.key in matched_keys for t in g["members"]), default=None)
                groups = [{"id": closest["id"] if closest else "refresh", "title": refresh.title,
                           "members": sorted(matches, key=lambda t: (artist_key(t.artist) not in preferred[:1],
                                                                     -t.score, t.key))[:40],
                           "anchors": matches[:120]}]
            else:
                groups = []
        if not groups and not refresh and not any(t.score > 0 for t in profile.tracks.values()):
            return "artists", []
        hydrated = await hydrate_tracks(groups, nd)

    retrieval_seeds = [t for group in groups for t in group["members"][:1]]
    if len(retrieval_seeds) < cfg.seeds:
        used = {t.key for t in retrieval_seeds}
        retrieval_seeds.extend(t for t in select_profile_seeds(profile, cfg.seeds) if t.key not in used)
    def bounded(generator):
        return lambda: asyncio.wait_for(generator(), timeout=35)

    sources = build.generators(profile, retrieval_seeds[:cfg.seeds])
    related_slots = asyncio.Semaphore(6)

    async def direction_radio(member):
        artist = hydrated[member.key].artist_ref
        if not artist or not artist.startswith("dz:"):
            artist = await build.artist_by_name(member.artist)
        if not artist or svc.deezer is None:
            return []
        return await direction_candidates(svc.deezer, split_ref(artist)[1], related_slots)

    for index, group in enumerate(groups):
        sources[f"direction_{index}"] = lambda member=group["members"][0]: direction_radio(member)
    if requested in (None, "mood") and svc.deezer is not None:
        for mood, theme in genres.MOOD_PLAYLISTS.items():
            if not refresh or refresh.anchors["mood"] == mood:
                sources[f"mood_{mood}"] = lambda theme=theme: svc.deezer.playlist_candidates(theme)
    results = await build.run_generators({name: bounded(generator) for name, generator in sources.items()})
    candidates = build.merge([r for r in results if not r.name.startswith("mood_")], exact_refs=True)
    member_tracks = {t.key: t for group in groups for t in group["members"]}
    for key, track in hydrated.items():
        member = member_tracks[key]
        if track.title and track.artist:
            familiar = candidates.setdefault(track.ref, build.Cand(track, {"favorites": 0}))
            familiar.track = familiar.track.model_copy(update={
                name: getattr(track, name) for name in ("artists", "artist_ref", "album_ref", "album_title",
                                                         "album_artist", "isrc", "duration_s",
                                                         "cover_url", "cover_small_url")
                if not getattr(familiar.track, name) and getattr(track, name)
            })
            familiar.nd_song_id = member.nd_song_id or (track.id if track.source == "nd" else None)
    prior_refs = {c.track.ref for c in refresh.previous} if refresh else set()
    if refresh:
        for c in refresh.previous:
            candidates.setdefault(c.track.ref, c)
    # Keep supplemental picks out of the main ranking and its 600-track budget.
    primary_refs = set(candidates)
    if requested in (None, "mood"):
        for track in await moods.library_candidates():
            candidates.setdefault(track.ref, build.Cand(track, {"mood_library": 0}))
    for result in results:
        if result.name.startswith("mood_"):
            for pos, track in enumerate(result.tracks):
                candidates.setdefault(track.ref, build.Cand(track, {"mood_playlist": pos}))
    await build.link_library(candidates)
    anchor_refs = {t.ref for t in hydrated.values()} | prior_refs
    edition_seed = str(refresh.job_id) if refresh else f"{user.id}:{period}"
    kept = []
    for candidate in candidates.values():
        track = candidate.track
        if track.source == "mb" and not candidate.nd_song_id:
            continue  # Recording identity alone is not playable.
        if profile.disliked(ref=track.ref, nd_song_id=candidate.nd_song_id, artist=track.artist,
                            artist_ref=track.artist_ref):
            continue
        reason = build.keep_reason(candidate, profile, cfg)
        if reason is None or (reason == "recent" and candidate.track.ref in anchor_refs):
            candidate.score = build.score(candidate, cfg.weights, profile)
            # Keep the variation stable within an edition, including when the sources return a cached pool.
            digest = hashlib.sha256(f"{edition_seed}|{track.ref}".encode()).digest()
            candidate.score += int.from_bytes(digest[:2], "big") / 65535 * .25
            if track.ref in prior_refs:
                candidate.score -= .20
            kept.append(candidate)
    kept.sort(key=lambda c: (-c.score, c.track.ref))
    supplements = [c for c in kept if c.track.ref not in primary_refs]
    primary = [c for c in kept if c.track.ref in primary_refs]
    kept = primary[:600]
    # A common score cutoff can starve small directions. Keep their own radio
    # results available without increasing the embedding or supermix budget.
    reserve = [c for c in primary[600:] if any(g.startswith("direction_") for g in c.gens)]
    # Mood admission must also see rare matches below the general ranking cutoff.
    all_candidates = [*primary, *supplements] if requested in (None, "mood") else [*kept, *reserve]

    vectors = {}
    if profile.geometry is not None and embedder.configured():
        try:
            async with embedder.EmbedderClient() as client:
                vectors = (await client.vectors_v2([c.key for c in kept], profile.geometry)).vectors
        except embedder.EmbedderDown:
            pass
    refs = set().union(*(personal_select.refs(c) for c in all_candidates))
    occupied = refresh.occupied if refresh else []
    occupied_refs = set().union(*(personal_select.refs(c) for c in occupied))
    async with session_scope() as s:
        verified = await identities(s, refs | occupied_refs)
        local_ids = sorted(ref[3:] for ref in refs | occupied_refs if ref.startswith("nd:"))
        local_metadata = {}
        for offset in range(0, len(local_ids), 500):
            rows = await s.execute(select(Track.nd_song_id, Track.album, Track.album_artist, Track.isrc).where(
                Track.nd_song_id.in_(local_ids[offset:offset + 500])).order_by(Track.id))
            local_metadata.update((song, (album, artist, isrc)) for song, album, artist, isrc in rows)
    for candidate in [*all_candidates, *occupied]:
        song_id = candidate.nd_song_id or (candidate.track.id if candidate.track.source == "nd" else None)
        if song_id:
            candidate.nd_song_id = song_id
            track = candidate.track
            album, artist, isrc = local_metadata.get(song_id, (None, None, None))
            candidate.track = track.model_copy(update={"album_title": track.album_title or album,
                                                        "album_artist": track.album_artist or artist,
                                                        "isrc": track.isrc or isrc})
    labels = await vocal.observations(user.id, refs)
    tagged = await genres.evidence(refs) if requested in (None, "mood") else {}

    def language(ref, nd_song_id=None):
        label = labels.get(ref) or labels.get(f"nd:{nd_song_id}") or vocal.UNKNOWN
        if label.language_confidence >= vocal.MIN_CONFIDENCE and len(label.vocal_languages) == 1:
            return label.vocal_languages[0]
        return None

    facets = {f.id: f.center for f in profile.geometry.facets} if profile.geometry else {}
    group_refs = [{hydrated[t.key].ref for t in group["members"]} for group in groups]
    own_direction = {ref: index for index, refs in enumerate(group_refs) for ref in refs}
    similarities = {
        c.key: {facet: sum(a * b for a, b in zip(center, vector, strict=True)) for facet, center in facets.items()}
        for c in kept if (vector := vectors.get(c.key))
    }
    drafts = []
    size = min(50, max(30, cfg.size))
    for index, group in enumerate(groups if requested in (None, "daily") else []):
        anchors = group["anchors"]
        artists = Counter(artist_key(t.artist) for t in anchors if t.artist)
        members = group_refs[index] | prior_refs
        langs = Counter(code for t in group["members"] if (code := language(hydrated[t.key].ref, t.nd_song_id)))
        preferred = langs.most_common(1)[0][0] if langs and max(langs.values()) * 2 > sum(langs.values()) else None
        ranked = []
        direction = f"direction_{index}"
        for c in chain(kept, (pick for pick in reserve if direction in pick.gens)):
            if own_direction.get(c.track.ref, index) != index:
                continue
            measured = similarities.get(c.key, {})
            sim = measured.get(group["id"], 0)
            best_match = sim >= .35 and sim >= max(measured.values(), default=0) - .08
            member = c.track.ref in members
            related = direction in c.gens
            if not (member or related or c.artist in artists or best_match):
                continue
            evidence = language(c.track.ref, c.nd_song_id)
            if preferred and evidence and evidence != preferred and not member:
                continue
            ranked.append(replace(c, score=c.score + sim + (0.25 if preferred and evidence == preferred else 0)))
        ranked.sort(key=lambda c: (-c.score, c.track.ref))
        lead = (refresh.anchors.get("artists") or [None])[0] if refresh else artist_key(
            group["title"].split(" / ", 1)[0])
        eligible_artists = dict.fromkeys(c.artist for c in ranked if c.artist)
        preferred_artists = list(dict.fromkeys([lead, *sorted(artists, key=lambda a: (-artists[a], a)),
                                               *eligible_artists]))
        preferred_artists = [artist for artist in preferred_artists if artist]
        drafts.append(personal_select.Draft(group["title"], {
            "tracks": sorted({verified.get(t.ref) or verified.get(f"nd:{t.nd_song_id}") or t.key for t in anchors}),
            "artists": [],
        }, ranked, size, mode, preferred_artists, required_lead=refresh is not None))

    if requested in (None, "mood"):
        assessments = await moods.resolve(all_candidates, tagged, verified)
        if facets and embedder.configured():
            missing = [c.key for c in all_candidates if c.key not in vectors and
                       (assessments[c.track.ref].energy or assessments[c.track.ref].tone)]
            if missing:
                try:
                    async with embedder.EmbedderClient() as client:
                        extra = (await client.vectors_v2(missing[:300], profile.geometry)).vectors
                    for key, vector in extra.items():
                        similarities[key] = {facet: build._cos(center, vector) for facet, center in facets.items()}
                    vectors.update(extra)
                except embedder.EmbedderDown:
                    pass
        for mood, title in genres.MOOD_TITLES.items():
            if refresh and refresh.anchors["mood"] != mood:
                continue
            ranked = []
            for candidate in all_candidates:
                result = assessments[candidate.track.ref]
                if not result.accepts(mood):
                    continue
                similarity = max(similarities.get(candidate.key, {}).values(), default=0.)
                reason, bonus = moods.affinity(candidate, profile, similarity)
                if not reason:
                    continue
                parts = build.score_parts(candidate, cfg.weights, profile)
                parts["edition"] = candidate.score - parts["total"]
                parts["affinity"] = bonus
                parts["total"] = candidate.score + bonus
                evidence = dict(result.details(), affinity=reason, bonus=bonus)
                ranked.append(replace(candidate, score=parts["total"], mood_evidence=evidence, parts=parts))
            drafts.append(personal_select.Draft(title, {"tracks": [], "artists": [], "mood": mood},
                                               ranked, min(size, 30), mode))
    if requested in (None, "supermix"):
        drafts.append(personal_select.Draft("Супермикс", {"tracks": ["series:supermix"], "artists": []},
                                           kept, size, mode))
    if requested in (None, "new_releases"):
        fresh = [c for c in kept if "new_releases" in c.gens]
        drafts.append(personal_select.Draft("Новые релизы", {"tracks": ["series:new_releases"], "artists": []},
                                           fresh, 30, "discover"))
    personal_select.allocate(drafts, occupied, verified, max(1, cfg.max_per_artist), vectors)
    out = [Direction(draft.title, draft.anchors, draft.songs) for draft in drafts if draft.songs]
    if refresh and not out:
        out.append(Direction(refresh.title, refresh.anchors, []))
    return ("taste_facets" if any(g["id"] in facets for g in groups) else "artists"), out


async def hydrate_tracks(groups, nd):
    """Restore presentation records omitted by taste math, once per selected identity.

    Taste scores and canonical refs remain untouched. A provider outage retains the
    original member and its known metadata; missing duration never implies bad audio.
    """
    from urllib.parse import quote

    from app.catalog.models import CatalogTrack, split_ref
    from app.mixes.resolve import catalog_track

    members = {t.key: t for group in groups for t in group["members"]}
    semaphore = asyncio.Semaphore(4)

    async def one(t):
        async with semaphore:
            record = t.track
            if record is None and t.ref:
                record = await catalog_track(t.ref)
            ref = t.ref or f"nd:{t.nd_song_id}"
            source, id_ = split_ref(ref)
            record = record.model_copy(deep=True) if record else CatalogTrack(
                ref=ref, source=source, id=id_, title=t.title, artist=t.artist, duration_s=t.duration_s)
            if t.nd_song_id and (not record.cover_url or not record.title or not record.artist
                                 or not record.duration_s or not record.album_ref or not record.album_title):
                try:
                    song = await nd.get_song(t.nd_song_id)
                except Exception:
                    song = {}  # Preserve the member on a transient local-library failure.
                record.title = record.title or song.get("title") or ""
                record.artist = record.artist or song.get("artist") or ""
                record.duration_s = record.duration_s or song.get("duration")
                record.album_title = record.album_title or song.get("album")
                record.album_artist = record.album_artist or song.get("albumArtist")
                if not record.album_ref and song.get("albumId"):
                    record.album_ref = f"nd:{song['albumId']}"
                if not record.cover_url and song.get("coverArt"):
                    cover = quote(str(song["coverArt"]), safe="")
                    record.cover_url = f"/api/nd/cover/{cover}?size=1000"
                    record.cover_small_url = f"/api/nd/cover/{cover}?size=300"
            return t.key, record

    return dict(await asyncio.gather(*(one(t) for t in members.values())))
