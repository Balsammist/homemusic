"""Allocate a daily edition from a shared pool of playable, identified tracks."""

from collections import Counter
from dataclasses import dataclass, field

from app.catalog.musicbrainz import normalize_isrc
from app.matching.normalize import normalize_artist, normalize_title
from app.mixes import build
from app.mixes.taste import artist_key


@dataclass
class Draft:
    title: str
    anchors: dict
    pool: list[build.Cand]
    size: int
    mode: str
    preferred_artists: list[str] = field(default_factory=list)
    required_lead: bool = False
    songs: list[build.Cand] = field(default_factory=list)
    known_artists: set[str] = field(default_factory=set)
    daily_stages: dict[str, dict[str, int]] | None = None


def refs(candidate: build.Cand) -> set[str]:
    return {candidate.track.ref, f"nd:{candidate.nd_song_id}"} if candidate.nd_song_id else {candidate.track.ref}


def keys(candidate: build.Cand, verified: dict[str, str]) -> set[tuple[str, str]]:
    track = candidate.track
    aliases = refs(candidate)
    out = {("track", ref) for ref in aliases}
    out.update(("recording", verified[ref]) for ref in aliases if ref in verified)
    if isrc := normalize_isrc(track.isrc or ""):
        out.add(("isrc", isrc))
    title = normalize_title(track.title)
    if candidate.artist and (title.latin or title.text):
        out.add(("fingerprint", f"{candidate.artist}|{title.latin or title.text}"))
    if track.artist_ref:
        out.add(("artist_ref", track.artist_ref))
    for credit in [track.artist, *track.artists, *title.featured]:
        artist = normalize_artist(credit)
        out.update(("artist", name) for name in (artist.latin or artist.text, *map(artist_key, artist.featured))
                   if name)
    if track.album_ref:
        out.add(("album_ref", track.album_ref))
    album = normalize_title(track.album_title)
    if album_name := album.latin or album.text:
        # Some catalog and local tracks omit the album artist, especially on compilations.
        out.add(("album", album_name))
    return out


def recording_roots(footprints: list[set[tuple[str, str]]]) -> dict[tuple[str, str], tuple[str, str]]:
    """Link recording evidence even when no individual source carries every alias."""
    parents = {}

    def root(key):
        while parents.get(key, key) != key:
            parents[key] = parents.get(parents[key], parents[key])
            key = parents[key]
        return key

    for footprint in footprints:
        evidence = sorted(key for key in footprint if key[0] in {"track", "recording", "isrc", "fingerprint"})
        if evidence:
            first = root(evidence[0])
            for key in evidence[1:]:
                parents[root(key)] = first
            parents.setdefault(first, first)
    return {key: root(key) for key in parents}


def allocate(drafts: list[Draft], occupied: list[build.Cand], verified: dict[str, str],
             cap: int, vectors: dict[str, list[float]]) -> None:
    occupied_keys = [keys(c, verified) for c in occupied]
    footprints = {c.track.ref: keys(c, verified) for draft in drafts for c in draft.pool}
    roots = recording_roots([*occupied_keys, *footprints.values()])
    excluded = {roots.get(key, key) for footprint in occupied_keys for key in footprint}
    footprints = {ref: {roots.get(key, key) for key in footprint} for ref, footprint in footprints.items()}
    owners: dict[tuple[str, str], int] = {}
    counts: list[Counter] = [Counter() for _ in drafts]
    chosen: list[set] = [set() for _ in drafts]

    def available(index, c):
        footprint = footprints[c.track.ref]
        for key in footprint:
            kind, _ = key
            if key in excluded or owners.get(key, index) != index:
                return False
            if kind in {"artist", "artist_ref", "album", "album_ref"}:
                if counts[index][key] >= (cap if kind.startswith("artist") else 2):
                    return False
            elif key in chosen[index]:
                return False
        return True

    def add(index, candidate):
        drafts[index].songs.append(candidate)
        footprint = footprints[candidate.track.ref]
        chosen[index].update(footprint)
        counts[index].update(footprint)
        owners.update(dict.fromkeys(footprint, index))

    # Give each daily mix its declared lead before any other mix can claim that artist.
    anchor_names: list[list[str]] = [[] for _ in drafts]
    for index, draft in enumerate(drafts):
        if not draft.preferred_artists:
            continue
        lead = draft.preferred_artists[0]
        if candidate := next((c for c in draft.pool if c.artist == lead and available(index, c)), None):
            add(index, candidate)
            anchor_names[index].append(lead)
    for index, draft in enumerate(drafts):
        if not draft.preferred_artists or anchor_names[index]:
            continue
        # Respect the remaining anchors before falling back to the radio ranking.
        priority = {a: i for i, a in enumerate(draft.preferred_artists)}
        lead = None if draft.required_lead else min(
            (c for c in draft.pool if c.artist and available(index, c)),
            key=lambda c: priority.get(c.artist, len(priority)), default=None)
        if lead is None:
            draft.pool = []
        else:
            add(index, lead)
            anchor_names[index].append(lead.artist)

    for index, draft in enumerate(drafts):
        for artist in draft.preferred_artists:
            if artist in anchor_names[index]:
                continue
            if len(anchor_names[index]) >= 3 or len(draft.songs) >= draft.size:
                break
            if candidate := next((c for c in draft.pool if c.artist == artist and available(index, c)), None):
                add(index, candidate)
                anchor_names[index].append(artist)
        if anchor_names[index]:
            names = [next(c.track.artist for c in draft.songs if c.artist == key) for key in anchor_names[index]]
            draft.title = " / ".join(names)
            draft.anchors["artists"] = anchor_names[index]

    # Fill the mixes in rounds, allowing each eligible direction to claim extra artists.
    while True:
        added = False
        for index, draft in enumerate(drafts):
            if len(draft.songs) >= draft.size:
                continue
            share = build.MODES.get(draft.mode, build.MODES["normal"])
            want_familiar = sum(c.familiar for c in draft.songs) < round(share * (len(draft.songs) + 1))

            artist_album_counts = counts[index]

            # Split discovery between new songs by known artists and strangers.
            want_known = sum(c.artist in draft.known_artists for c in draft.songs) < round(
                (share + (1 - share) * .4) * (len(draft.songs) + 1))

            def value(c, tallies=artist_album_counts, familiar=want_familiar,
                      artists=draft.known_artists, known=want_known):
                repeats = sum(tallies[key] for key in footprints[c.track.ref] if key[0] in {"artist", "album"})
                return c.familiar == familiar, (c.artist in artists) == known, c.score - 0.3 * repeats

            candidate = max((c for c in draft.pool if available(index, c)), key=value, default=None)
            if candidate is not None:
                add(index, candidate)
                added = True
        if not added:
            break

    def final_constraint(index, c):
        footprint = footprints[c.track.ref]
        if any(key in excluded or owners.get(key, index) != index for key in footprint):
            return "other_mix"
        if any(key[0] in {"artist", "artist_ref"} and counts[index][key] >= cap for key in footprint):
            return "artist_cap"
        if any(key[0] in {"album", "album_ref"} and counts[index][key] >= 2 for key in footprint):
            return "album_cap"
        if any(key[0] not in {"artist", "artist_ref", "album", "album_ref"} and key in chosen[index]
               for key in footprint):
            return "same_recording"
        return None

    for index, draft in enumerate(drafts):
        if draft.daily_stages is not None:
            # Classify the final constraints, independent of traversal order.
            selected = {c.track.ref for c in draft.songs}
            draft.daily_stages["unselected_familiar"] = dict(Counter(
                final_constraint(index, c) or "ranking" for c in draft.pool
                if c.familiar and c.track.ref not in selected
            ))
        if not draft.songs:
            continue
        first = draft.songs[0]
        ordered = build.order(draft.songs, vectors)
        if draft.preferred_artists:
            ordered.remove(first)
        else:
            first = ordered.pop(0)
        # Spread the actual supply of familiar songs through the playlist.
        # Artist/album spacing takes priority over this soft target.
        familiar_share = sum(c.familiar for c in draft.songs) / len(draft.songs)
        draft.songs = [first]
        delivered = int(first.familiar)
        while ordered:
            want_familiar = delivered < round(familiar_share * (len(draft.songs) + 1))
            recent_keys = [footprints[c.track.ref] for c in reversed(draft.songs[-3:])]

            def distance(c, recent=recent_keys):
                groups = {key for key in footprints[c.track.ref] if key[0].startswith(("artist", "album"))}
                return next((i for i, preceding in enumerate(recent) if groups & preceding), 3)

            pick = max(ordered, key=lambda c: (distance(c), c.familiar == want_familiar))
            delivered += pick.familiar
            ordered.remove(pick)
            draft.songs.append(pick)
