"""Wave scoring, sound centers and stable selection from an in-memory candidate pool."""

from __future__ import annotations

import math

from app.config import get_settings
from app.matching.normalize import fingerprint
from app.mixes import build
from app.mixes.taste import Profile
from app.mixes.taste_math import V2Profile
from app.mixes.wave_state import Played, State, fp_of

BATCH = 5
ARTIST_GAP = 8  # an artist at most once in this many tracks
SEED_ARTIST_GAP = 3  # ... the artist a wave started from: at most once in this many
SKIP_ARTIST_PENALTY = 0.6  # per early skip of the artist in this session
SOUND_WEIGHT = 1.0  # × (closeness to the session's likes − to its skips)
CONTINUITY_WEIGHT = 0.20  # modest measured sound continuity, below queued retention bonus
ANCHOR_WEIGHT = 0.45
# Search context can break close ties even when audio vectors are unavailable.
# Both bonuses stay below a queued item or an early skip.
SEARCH_ARTIST_BONUS = 0.18
SEARCH_RELATED_BONUS = 0.08
QUEUED_BONUS = 0.3  # a track the client has queued already is not swapped for a hair better one
SESSION_RADIO = "session_radio"
ARTIST_SONGS = "artist_songs"
RELATED_ARTISTS = "wave_related_artists"
SESSION_WEIGHTS = {"seed": 10.0, SESSION_RADIO: 1.2, ARTIST_SONGS: 1.2}


def weights() -> dict[str, float]:
    return {**get_settings().cfg.mixes.weights, **SESSION_WEIGHTS}


def top_generator(c: build.Cand) -> str:
    w = weights()
    return max(c.gens, key=lambda g: w.get(g, 0.5) / math.log2(c.gens[g] + 2)) if c.gens else "seed"


def _center(keys: list[str], vectors: dict[str, list[float]]) -> list[float] | None:
    vs = [vectors[k] for k in keys if vectors.get(k)]
    if not vs:
        return None
    c = [sum(x) / len(vs) for x in zip(*vs, strict=False)]
    n = math.sqrt(sum(x * x for x in c)) or 1.0
    return [x / n for x in c]


def _weighted_center(weights: dict[str, float], vectors: dict[str, list[float]]) -> list[float] | None:
    rows = [(vectors[k], weight) for k, weight in weights.items() if k in vectors and weight > 0]
    if not rows:
        return None
    center = [sum(v[i] * weight for v, weight in rows) for i in range(len(rows[0][0]))]
    norm = math.sqrt(sum(x * x for x in center))
    return [x / norm for x in center] if norm > 1e-12 else None


def positive_center(st: State, vectors: dict[str, list[float]]) -> list[float] | None:
    return _weighted_center(st.positive_weights, vectors) if st.taste_model == "v2" else _center(st.pos, vectors)


def session_centers(st: State, vectors: dict[str, list[float]]) -> tuple[list[float] | None, list[float] | None]:
    # V2 penalizes proximity to individual skipped tracks instead of a single negative center.
    return positive_center(st, vectors), None if st.taste_model == "v2" else _center(st.neg, vectors)


def value(c: build.Cand, st: State, vectors: dict[str, list[float]], pos: list[float] | None,
          neg: list[float] | None, queued: bool = False, maturity: float = 1.0) -> float:
    """The mix's score, minus the session's early skips of the artist, plus closeness by sound to what the session
    liked minus to what it skipped."""
    tuning = st.tuning
    audio = tuning.audio_weight if tuning else 1.0
    session = tuning.session_weight if tuning else 1.0
    v = (c.score + (audio - 1) * build.SIM_WEIGHT * maturity * (c.sim or 0)
         - session * SKIP_ARTIST_PENALTY * st.skips.get(c.artist, 0) + (QUEUED_BONUS if queued else 0.0))
    if st.search_continuation and st.anchor_key and st.seed_artist:
        if c.artist == st.seed_artist:
            v += SEARCH_ARTIST_BONUS
        elif RELATED_ARTISTS in c.gens:
            v += SEARCH_RELATED_BONUS
    vec = vectors.get(c.key)
    if vec is not None:
        if st.anchor_key:
            v += audio * ANCHOR_WEIGHT * max(0.0, build._cos(vec, vectors.get(st.anchor_key)))
        if st.taste_model == "v2":
            nearest = max((max(0.0, build._cos(vec, vectors.get(key))) for key in st.neg), default=0.0)
            v += audio * session * SOUND_WEIGHT * (build._cos(vec, pos) - .5 * nearest)
        else:
            v += audio * session * SOUND_WEIGHT * (build._cos(vec, pos) - build._cos(vec, neg))
    return v


def _liked(p: Profile, item: build.Cand | Played) -> bool:
    """Use the same recording aliases as admission, including buffered and started tracks."""
    if isinstance(item, Played):
        track = item.track or {}
        title = track.get("title")
        fp = fingerprint(track["artist"], title) if title and track.get("artist") else None
        ref = item.ref
    else:
        fp = fp_of(item)
        ref = item.track.ref
    known = p.find(ref=ref, nd_song_id=item.nd_song_id, fp=fp)
    return bool(known and known.liked)


def _prefer_liked(history: list[bool], familiar_count: int, share: float) -> bool:
    # Likes get about two of every five familiar slots. Prefer a familiar
    # opener and bound local runs, including across queue deliveries.
    if not history:
        return True
    if history[-1]:
        return False
    if share >= .75 and len(history) >= 2 and not history[-2]:
        return True
    return sum(history) < round(.4 * (familiar_count + 1))


def pick(st: State, p: Profile, mode: str, vectors: dict[str, list[float]], n: int = BATCH,
         queued: set[str] = frozenset(), first: build.Cand | None = None,
         values: dict[str, float] | None = None, excluded: set[str] = frozenset(),
         preceding: tuple[str, ...] = (), previous_key: str | None = None,
         preferences: dict[str, float] | None = None,
         candidates: list[build.Cand] | None = None) -> list[build.Cand]:
    """The next `n`: the best by `value` keeping the mode's familiar share, an artist at most once in `ARTIST_GAP`
    tracks (counting the played ones; the artist of a wave by an artist — once in `SEED_ARTIST_GAP`). If necessary
    the gap gives way, with consecutive tracks by the same artist allowed only in a strict language wave. «Не нравится» set since the candidate came in drops it. `queued` — refs the client has ahead already.
    `values` gets the `value` of every candidate ranked, by ref (the analytics of `wave_items`)."""
    pos, neg = session_centers(st, vectors)
    if candidates is None:
        candidates = [*st.out.values(), *st.pool.values()]
    pool = [c for c in candidates if c is not first and c.track.ref not in excluded and not disliked(c, p)]
    maturity = p.maturity if isinstance(p, V2Profile) else 1.0
    vals = {id(c): value(c, st, vectors, pos, neg, c.track.ref in queued, maturity) for c in pool}
    if preferences:
        for c in pool:
            vals[id(c)] += preferences.get(c.track.ref, 0)
    if values is not None:
        values.update((c.track.ref, vals[id(c)]) for c in pool)
    ranked = sorted(pool, key=lambda c: -vals[id(c)])
    if st.unique_recordings:
        keys = {id(c): st.recording_keys(c) for c in pool}
        if first is not None:
            seed_keys = st.recording_keys(first)
            ranked = [c for c in ranked if seed_keys.isdisjoint(keys[id(c)])]
    share = build.MODES.get(mode, build.MODES["normal"])
    tuning = st.tuning
    exact_novelty = tuning is not None and tuning.novelty is not None
    if exact_novelty:
        share = 1 - tuning.novelty
    gap_size = tuning.artist_gap if tuning else ARTIST_GAP
    continuity = CONTINUITY_WEIGHT * (tuning.audio_weight if tuning else 1)
    known_artists = set(p.artists) | set(p.artist_listens)
    if isinstance(p, V2Profile):
        from app.mixes.personal import daily_artists
        known_artists = daily_artists(p)

    def familiar(candidate):
        if not exact_novelty or isinstance(p, V2Profile):
            return candidate.familiar
        return p.known(ref=candidate.track.ref, nd_song_id=candidate.nd_song_id) or p.known(ref=st.selection_key(candidate))
    out: list[build.Cand] = [first] if first is not None else []
    # Carry rounding across deliveries. On replacement the buffered songs
    # compete again, so only include them when appending to the queue.
    prior = []
    if isinstance(p, V2Profile):
        prior = [*st.played, *(st.out.values() if preceding else ())][-20:]
    balance_likes = isinstance(p, V2Profile)
    liked = {id(c): _liked(p, c) for c in ranked if c.familiar} if balance_likes else {}
    like_history = [_liked(p, c) for c in [*prior, *out]] if balance_likes else []
    recent = [x.artist for x in st.played] + list(preceding)
    if st.search_continuation and st.anchor_key and st.seed_artist and first is None:
        # The client plays the anchor outside the session. Count it for spacing
        # without recording a synthetic play or changing the user's history.
        recent.insert(0, st.seed_artist)
    previous_key = previous_key or (st.played[-1].key if st.played else None)
    while len(out) < n and ranked:
        anchor = vectors.get(out[-1].key if out else previous_key)
        ranked.sort(key=lambda c: -(vals[id(c)] + continuity *
                    max(0.0, build._cos(vectors.get(c.key), anchor))))
        seq = recent + [c.artist for c in out]
        gap = set(seq[-(gap_size - 1):])
        seed_gap = set(seq[-(min(gap_size, SEED_ARTIST_GAP) - 1):])
        total, fam = st.started + len(out), st.started_familiar + sum(c.familiar for c in out)
        if exact_novelty or isinstance(p, V2Profile):
            total = len(prior) + len(out)
            fam = sum(c.familiar for c in prior) + sum(familiar(candidate) for candidate in out)
        want_fam = fam + 1 <= share * (total + 1) + 0.5
        ok = [c for c in ranked if c.artist not in (seed_gap if c.artist == st.seed_artist else gap)]
        best = None
        artist_target = tuning.new_artists if tuning else None
        if artist_target is None and isinstance(p, V2Profile):
            artist_target = (1 - share) * .65
        if artist_target is not None:
            new = sum(c.artist not in known_artists for c in [*prior, *out])
            want_new = new + 1 <= artist_target * (len(prior) + len(out) + 1) + 0.5
            if balance_likes and want_fam:
                want_like = _prefer_liked(like_history, fam, share)
                matching = [c for c in ok if c.familiar and liked[id(c)] == want_like]
                if matching:
                    ok = matching
            best = (next((c for c in ok if familiar(c) == want_fam and (c.artist not in known_artists) == want_new), None)
                    or next((c for c in ok if familiar(c) == want_fam), None)
                    or next((c for c in ok if (c.artist not in known_artists) == want_new), None))
        best = (best or next((c for c in ok if familiar(c) == want_fam), None) or (ok[0] if ok else None)
                or next((c for c in ranked if not seq or c.artist != seq[-1]), None))
        if best is None:
            if not (st.strict_filters or st.search_continuation):
                break
            best = ranked[0]
        ranked.remove(best)
        out.append(best)
        if balance_likes:
            like_history.append(liked.get(id(best), False))
        if st.unique_recordings:
            played_keys = keys[id(best)]
            ranked = [c for c in ranked if played_keys.isdisjoint(keys[id(c)])]
        elif st.preserve_recordings:
            key = st.selection_key(best)
            ranked = [candidate for candidate in ranked if st.selection_key(candidate) != key]
    return out


def disliked(c: build.Cand, p: Profile) -> bool:
    t = c.track
    return p.disliked(ref=t.ref if t.source in ("dz", "file") else None, nd_song_id=c.nd_song_id, artist=t.artist,
                      artist_ref=t.artist_ref)
