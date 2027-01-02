"""«Моя волна» (MIXES.md 7): an endless stream for the user's taste, handed out 5 tracks at a time and picked again
after every action.

- A session (`WaveSession`) keeps a pool of candidates made by the generators of «Микс дня» (`app.mixes.build`:
  the same sources, filters and score), the tracks handed out and not started yet, the last 50 played, and the
  session's own skips and likes. Started from a track or an artist («Волна по треку») the pool comes from that
  seed's radios and the seed plays first; without one — from the taste profile, as a mix. A wave by a Navidrome
  artist (the app's «Радиостанции») adds the artist's library songs to its Deezer radios; its artist plays once in 3.
- Every `next` brings the events since the previous one and picks again: an early skip (< 30 s) or «Не нравится»
  lowers the artist and what sounds like the track (the embedder's vectors); a ♥ or a track played to its end adds
  its YouTube Music radio to the pool (`session_radio`) and raises what sounds like it. An artist plays at most once
  in 8 tracks; the mode keeps the familiar share of a mix.
- The tracks the client still has ahead (`queued`) are picked again with the rest: the answer replaces them.
- Sources answer at their own pace: a request waits for them `wave_wait_s`, what comes later joins the pool in the
  background (one lock per session). A pool running low is refilled from the radios of the next seeds.
- Tracks play as a stream from the Hub (their files are prefetched); one played to its end is downloaded quietly,
  as an economy import downloads a track once listened to (a ♥ downloads it anyway: the clients' ♥).
- For the admin's analytics (INSIGHTS.md 6.2–6.4) a session keeps where and by what client it was started, and every
  track handed out goes to `wave_items`; a session not asked for `KEEP` has its heavy state cleared to a summary,
  the row stays. Legacy sessions use these rows to restore recording identities.
"""

from __future__ import annotations

import asyncio
import logging
import time
import uuid
from datetime import datetime
from typing import Any

from sqlalchemy import func, select
from sqlalchemy.ext.asyncio import AsyncSession

from app.catalog.models import CatalogTrack, split_ref
from app.config import get_settings
from app.db import session_scope
from app.jobs.queue import enqueue, notify
from app.library.owned import ACTIVE_STATUSES
from app.mixes import (
    build,
    genres,
    moods,
    vocal,
    wave_admission,
    wave_batch,
    wave_refill,
    wave_store,
)
from app.mixes.contracts import RECOMMENDATION_EVENT_KINDS
from app.mixes.taste import EARLY_SKIP_S, Profile, TasteTrack, artist_key, build_profile
from app.mixes.taste_math import V2Profile
from app.mixes.taste_snapshot import TasteEvent
from app.mixes.wave_admission import MOOD_ROTATION, MOOD_ROTATION_GAP  # noqa: F401 - existing wave imports
from app.mixes.wave_batch import Batch, clear_language, title_of  # noqa: F401 - existing wave imports
from app.mixes.wave_error import WaveError
from app.mixes.wave_inputs import WaveMood, WaveTuning
from app.mixes.wave_pool import (  # noqa: F401 - shared with smart shuffle
    EMBED_NEW,
    Runtime,
    absorb,
    artist_radio,
    generators,
    radio_of,
    taste_of,
)
from app.mixes.wave_pool import gather as _gather
from app.mixes.wave_pool import save as _save
from app.mixes.wave_rank import (  # noqa: F401 - existing wave imports
    ARTIST_SONGS,
    BATCH,
    RELATED_ARTISTS,
    SESSION_RADIO,
    _center,
    _liked,
    _weighted_center,
    pick,
    top_generator,
    value,
    weights,
)
from app.mixes.wave_rank import (
    disliked as _disliked,
)
from app.mixes.wave_refill import WAVE_AHEAD, refill_generators
from app.mixes.wave_seed import (  # noqa: F401 - existing wave imports
    ARTIST_ALBUMS_MAX,
    ARTIST_SONGS_MAX,
    _artist_songs,
    _catalog_artist,
    _seed,
)
from app.mixes.wave_signals import (  # noqa: F401 - existing wave imports
    HISTORY_MAX,
    SIGNALS_MAX,
    _as_played,
    _match,
    _session_weights,
    _signal,
    _start,
)
from app.mixes.wave_state import Played, State, cand_json, cand_of, fp_of, playback_ref  # noqa: F401
from app.mixes.wave_store import IDLE, KEEP, PLAY_KINDS, record, save_items  # noqa: F401
from app.mixes.wave_vectors import ASK_AGAIN_S, VECTORS_TOP, _queue_preview_analysis, _vectors  # noqa: F401
from app.models import DownloadBatch, DownloadItem, PlayEvent, User, WaveSession, utcnow
from app.services import svc

log = logging.getLogger(__name__)

POOL_LOW = 25  # fewer candidates left: the pool is refilled in the background
LANGUAGE_LIBRARY = "language_library"
GENRE_LIBRARY = "genre_library"
TITLES = {"seed": "С чего началась волна", SESSION_RADIO: "Похоже на понравившееся",
          MOOD_ROTATION: "Проверенное настроение из этой волны",
          ARTIST_SONGS: "Песни исполнителя", LANGUAGE_LIBRARY: "Подходит по языку вокала",
          GENRE_LIBRARY: "Подходит по жанру", RELATED_ARTISTS: "Похожие исполнители"}
# --- state --------------------------------------------------------------------------------------------------------


_rt: dict[str, Runtime] = {}


async def _runtime(sid: str, user: User) -> Runtime:
    rt = _rt.get(sid)
    if rt is None:
        saved = await wave_store.load(sid, user.id)
        if saved is None:
            raise WaveError(404, "Волна закончилась: запустите новую")
        mode, state = saved
        # Concurrent first requests must use the same lock and background tasks.
        rt = _rt.setdefault(sid, Runtime(user_id=user.id, mode=mode, state=state))
    elif rt.user_id != user.id:
        raise WaveError(404, "Волна закончилась: запустите новую")
    return rt


async def _profile(rt: Runtime, user: User) -> Profile:
    latest = rt.profile_event_id
    async with session_scope() as s:
        if rt.state.taste_model == "v2":
            latest = await s.scalar(select(func.max(PlayEvent.id)).where(
                PlayEvent.user_id == user.id,
                PlayEvent.kind.not_in(("progress", "error", "interrupted", *RECOMMENDATION_EVENT_KINDS)),
            )) or 0
            if rt.profile and rt.profile_event_id == latest and time.monotonic() < rt.profile_until:
                return rt.profile
        profile = await build_profile(s, user, model=rt.state.taste_model)
        until = time.monotonic() + 4
    if isinstance(profile, V2Profile):
        from app.mixes.taste_select import prepare
        await prepare(profile)
    # Cancellation during loading or preparation must leave the previous cache entry intact.
    rt.profile, rt.profile_event_id, rt.profile_until = profile, latest, until
    return profile


# --- generators ---------------------------------------------------------------------------------------------------


def _refill(sid: str, rt: Runtime) -> None:
    wave_refill.refill(sid, rt, refill_generators)


# --- session signals --------------------------------------------------------------------------------------------------------


async def _learn_v2(sid: str, rt: Runtime, events: list[PlayEvent]) -> None:
    st, liked = rt.state, []
    assert isinstance(rt.profile, V2Profile)
    for e in events:
        if e.user_id != rt.user_id or not e.event_id or e.event_id in st.seen:
            continue
        # Future/delayed events remain unconsumed until their occurrence time arrives.
        if e.ts > utcnow() or (e.client or "").lower().endswith("-debug"):
            continue
        st.seen.add(e.event_id)
        if (e.target_type or "track") != "track":
            continue
        matched = _match(st, e.ref, e.nd_song_id, e.playback_id)
        if matched is None:
            old = next((d for d in reversed(list(st.signals.values())) if
                        (e.ref and d.get("ref") == e.ref) or
                        (e.nd_song_id and d.get("nd_song_id") == e.nd_song_id)), None)
            if old is None:
                continue
            matched = "signal", Played(old["ref"], old.get("nd_song_id"), old["key"], old["artist"],
                                        bool(old.get("familiar")), track=old.get("track"))
        x = matched[1]
        if isinstance(x, build.Cand):
            x = _start(st, x, e.playback_id) if e.kind in PLAY_KINDS else _as_played(x)
        if e.kind in ("skip", "finish"):
            x.kind, x.position_s = e.kind, e.position_s
        values = {k: getattr(e, k) for k in TasteEvent.__dataclass_fields__}
        values["ts"], values["received_at"] = e.ts.isoformat(), e.received_at.isoformat()
        st.signals[e.event_id] = {**values, "key": x.key, "artist": x.artist,
                                  "length": (x.track or {}).get("duration_s"), "track": x.track,
                                  "familiar": x.familiar}
        if e.kind in ("finish", "like") and not e.reverts_event_id:
            liked.append(x)
            if e.kind == "finish":
                await _download(sid, rt, x)
    _session_weights(st, rt.profile)
    radios = []
    for x in liked:
        if x.ref not in st.radios and x.track:
            st.radios.append(x.ref)
            track = CatalogTrack.model_validate(x.track)
            radios.append((SESSION_RADIO, lambda track=track: radio_of(track)))
    await _gather(sid, rt, radios, lambda: False)


# --- the session's events ----------------------------------------------------------------------------------------


async def _learn_language(sid: str, rt: Runtime, events: list[PlayEvent]) -> None:
    st = rt.state
    policy = st.language_policy
    if policy is None or policy.mode != "auto" or policy.languages:
        return
    refs = []
    for event in events:
        if (event.kind not in ("select", "replay") or event.session_id != sid or event.user_id != rt.user_id
                or not event.event_id or event.event_id in st.seen or event.ts > utcnow()):
            continue
        st.seen.add(event.event_id)
        if found := _match(st, event.ref, event.nd_song_id):
            item = found[1]
            refs.append(f"nd:{item.nd_song_id}" if item.nd_song_id else
                        item.ref if isinstance(item, Played) else item.track.ref)
    if not refs:
        return
    labels = await vocal.observations(rt.user_id, set(refs))
    for ref in refs:
        if language := clear_language(labels.get(ref, vocal.UNKNOWN)):
            if st.language_choices and st.language_choices[-1][0] == ref:
                continue
            st.language_choices = [*st.language_choices[-1:], (ref, language)]
            if st.language_anchor is None or [code for _, code in st.language_choices] == [language, language]:
                st.language_anchor = language


async def learn(sid: str, rt: Runtime, events: list[PlayEvent]) -> None:
    """What the session's events say: starts, early skips, likes, tracks played to the end."""
    await _learn_language(sid, rt, events)
    events = [e for e in events if e.kind not in RECOMMENDATION_EVENT_KINDS]
    if rt.state.taste_model == "v2":
        await _learn_v2(sid, rt, events)
        return
    st = rt.state
    liked: list[Played] = []
    for e in events:
        if e.event_id and e.event_id in st.seen:
            continue
        if e.event_id:
            st.seen.add(e.event_id)
        if (e.target_type or "track") != "track" or e.reverts_event_id:
            continue  # Typed subjects and causal rollbacks are journal data, not a track playback signal.
        m = _match(st, e.ref, e.nd_song_id, e.playback_id)
        if m is None:
            continue
        x = m[1]
        if isinstance(x, build.Cand):  # handed out: it starts now (a ♥ of a track ahead doesn't start it)
            x = _start(st, x, e.playback_id) if e.kind in PLAY_KINDS else _as_played(x)
        if e.kind in ("skip", "finish"):
            x.kind, x.position_s = e.kind, e.position_s
        if (e.kind == "skip" and (e.position_s or 0) < EARLY_SKIP_S) or e.kind == "dislike":
            st.skips[x.artist] = st.skips.get(x.artist, 0) + 1
            _signal(st.neg, x.key)
            if x.key in st.pos:
                st.pos.remove(x.key)
        elif e.kind in ("finish", "like"):
            _signal(st.pos, x.key)
            if x.key in st.neg:
                st.neg.remove(x.key)
            liked.append(x)
            if e.kind == "finish":
                await _download(sid, rt, x)
    radios: list[tuple[str, build.Gen]] = []
    for x in liked:
        if x.ref in st.radios or not x.track:
            continue
        st.radios.append(x.ref)
        t = CatalogTrack.model_validate(x.track)
        radios.append((SESSION_RADIO, lambda t=t: radio_of(t)))
    await _gather(sid, rt, radios, lambda: False)


async def _download(sid: str, rt: Runtime, x: Played) -> None:
    """A track played to its end that the library lacks: a quiet download (`query_json.wave`), unless one is under
    way already (the ♥ one, another session's)."""
    from app.jobs.downloads import query_from_track

    st = rt.state
    if not rt.download_finished or x.nd_song_id or not x.track or x.ref in st.downloads or not x.ref.startswith("dz:"):
        return
    st.downloads.append(x.ref)
    t = CatalogTrack.model_validate(x.track)
    async with session_scope() as s:
        active = (await s.execute(select(DownloadItem.id).where(
            DownloadItem.status.in_(ACTIVE_STATUSES),
            func.json_extract(DownloadItem.query_json, "$.meta.track_ref") == x.ref).limit(1))).scalar_one_or_none()
        if active is not None:
            return
        from app.library.owned import find_existing

        if await find_existing(s, artist=t.artist, title=t.title, duration_s=t.duration_s, isrc=t.isrc,
                               deezer_track_id=t.id) is not None:
            return
        row = await s.get(WaveSession, sid)
        if row is None:
            return
        if row.batch_id is None:
            batch = DownloadBatch(user_id=rt.user_id, origin="wave", title="Моя волна")
            s.add(batch)
            await s.flush()
            row.batch_id = batch.id
        item = DownloadItem(batch_id=row.batch_id, user_id=rt.user_id, query_json={
            "query": query_from_track(t).model_dump(),
            "meta": {"track_ref": x.ref, "deezer_track_id": t.id, "artists": t.artists or [t.artist]},
            "wave": {"session": sid}})
        s.add(item)
        await s.flush()
        await enqueue(s, "download_item", {"item_id": item.id})
    notify()
    log.info("wave %s: played to the end, downloading %s — %s", sid, t.artist, t.title)


# --- the API's two calls --------------------------------------------------------------------------------------------


def _batch(sid: str, rt: Runtime, seed: dict[str, Any] | None, tracks: list[build.Cand], recorded=None) -> Batch:
    return wave_batch.make_batch(
        sid, rt.state, rt.mode, seed, tracks, recorded,
        pending=any(not task.done() for task in rt.tasks),
        language_candidates=bool(rt.language_candidates),
        continuous=isinstance(rt.profile, V2Profile) and rt.profile.continuous,
    )


async def clear_old(s: AsyncSession, now: datetime | None = None) -> int:
    cleared = await wave_store.clear_old(s, now)
    for sid in cleared:
        if (rt := _rt.pop(sid, None)) is not None:
            for task in rt.tasks:
                task.cancel()
    return len(cleared)


async def start(user: User, seed: dict[str, Any] | None, mode: str | None, *, origin: str | None = None,
                client: str | None = None, restart_of: str | None = None,
                request: dict[str, Any] | None = None, language_policy: vocal.LanguagePolicy | None = None,
                mood: WaveMood | None = None, seed_as_anchor: bool = False,
                preset_id: str | None = None, preset_revision: int | None = None,
                tuning: WaveTuning | None = None) -> Batch:
    """A new session. `origin`, `client`, `restart_of` and `request` (the start's body as it came) are kept for the
    analytics. A search launch with a playing seed respects the explicit track selection."""
    from app.mixes.core import settings_of

    cfg = get_settings().cfg.mixes
    search = origin == "search"
    if search:
        if not seed or seed.get("by_artist") or not (seed.get("ref") or seed.get("nd_song_id")):
            raise WaveError(422, "Для продолжения поиска нужен выбранный трек")
        mode, language_policy, mood, tuning = "normal", None, None, None
        preset_id = preset_revision = None
    taste_model = "v2" if preset_id or tuning else cfg.taste_model
    async with session_scope() as s:
        await clear_old(s)
        mode = mode or (await settings_of(s, user.id)).mode
    seed_track, seed_artist = await _seed(seed, user) if seed else (None, None)
    seed_json = ({"ref": seed_track.ref, "artist": seed_track.artist, "title": seed_track.title} if seed_track
                 else {k: v for k, v in (("artist_ref", seed_artist.get("ref")), ("artist", seed_artist["name"]),
                                         ("nd_artist_id", seed_artist.get("nd_artist_id"))) if v}
                 if seed_artist else None)
    strict = language_policy is not None and language_policy.mode == "strict"
    local = await vocal.library_candidates(user.id, language_policy) if strict else []
    if tuning and tuning.strict_genre and not seed:
        wanted = {genres.normalize(tag) for tag in tuning.genres}
        if strict:
            tags = await genres.evidence({track.ref for track in local})
            local = [track for track in local if genres.expand(tags.get(track.ref, set())) & wanted]
        else:
            local = await genres.library_candidates(wanted)
    if mood and not seed and not strict and not (tuning and tuning.strict_genre):
        local = await moods.library_candidates(mood)
    state = State(taste_model=taste_model, language_policy=language_policy, mood=mood,
                  preset_id=preset_id, preset_revision=preset_revision, tuning=tuning,
                  unique_recordings=True, search_continuation=search,
                  artist_frontier=[seed_track.artist_ref] if seed_track and seed_track.artist_ref else [])
    # Even recently heard records are useful starting points for discovering singers
    # in the requested language. Their recording keys remain excluded from playback.
    hints = [track.artist for track in local if track.artist]
    if search and seed_track and not seed_track.artist_ref and seed_track.artist:
        hints.append(seed_track.artist)
    state.artist_hints = list(dict.fromkeys(hints))
    async with session_scope() as s:
        state.recent_recordings = await wave_store.recent_recordings(s, user.id, state.repeat_days)
    rt = Runtime(user_id=user.id, mode=mode, state=state)
    profile = await _profile(rt, user)
    seeds: list[TasteTrack] = []
    local_first = seed is None and bool(local)
    if seed_track is None and seed_artist is None:
        if local_first and isinstance(profile, V2Profile):
            from app.mixes.taste_select import select_profile_seeds

            seeds = [track for track in select_profile_seeds(profile, cfg.seeds) if track.artist and track.title]
        elif isinstance(profile, V2Profile):
            from app.mixes.taste_select import seeds as select_seeds
            seeds = await select_seeds(profile, cfg.seeds)
        else:
            seeds = profile.seeds(cfg.seeds) or await build.cold_seeds(profile, cfg.seeds)
        if not seeds and not strict and not local_first and not profile.empty:
            seeds = [t for t in profile.tracks.values()
                     if t.nd_song_id and t.score > 0 and t.artist and t.title][:cfg.seeds]
        if (profile.empty or not seeds) and not strict and not local_first and not mood:
            raise WaveError(409, "Волне не от чего оттолкнуться: послушайте что-нибудь или выберите исполнителей")
    sid = uuid.uuid4().hex[:16]
    rt.state.seeds_used = [t.key for t in seeds]
    if language_policy and language_policy.mode == "auto" and not language_policy.languages and seeds:
        refs = {f"nd:{t.nd_song_id}" if t.nd_song_id else t.ref for t in seeds[:4]} - {None}
        labels = await vocal.observations(user.id, refs)
        languages = [code for label in labels.values() if (code := clear_language(label))]
        for language in set(languages):
            if languages.count(language) >= 2 and languages.count(language) * 2 > len(languages):
                rt.state.language_anchor = language
    if seed_artist:
        rt.state.seed_artist = artist_key(seed_artist["name"])
    elif search and seed_track:
        rt.state.seed_artist = artist_key(seed_track.artist)
    async with rt.lock:
        first = None
        if seed_track is not None:
            first = build.Cand(track=seed_track, gens={"seed": 0})
            await build.link_library({seed_track.ref: first})
            if language_policy is not None or mood or seed_as_anchor or search:
                explicit_ref = (seed or {}).get("ref") or ""
                explicit_nd = (seed or {}).get("nd_song_id") or (explicit_ref[3:] if explicit_ref.startswith("nd:") else None)
                if explicit_nd:
                    if first.nd_song_id != explicit_nd:
                        first.library_track_id = None
                    first.nd_song_id = explicit_nd
            if _disliked(first, profile):
                if not seed_as_anchor and origin != "search":
                    first = None
            else:
                first.familiar = build.keep(first, profile, cfg) and first.familiar
                first.score = build.score(first, weights(), profile)
        if first is not None and language_policy is not None and (
            (strict and not seed_as_anchor) or (language_policy.mode == "auto" and not language_policy.languages)
        ):
            ref = playback_ref(first)
            label = (await vocal.observations(user.id, {ref})).get(ref, vocal.UNKNOWN)
            if not language_policy.accepts(label):
                raise WaveError(409, "language_seed_mismatch")
            if language_policy.mode == "auto":
                rt.state.language_anchor = clear_language(label)
        if first is not None:
            rt.state.mark_heard(first)  # the radios' copies of the seed stay out
            if seed_as_anchor or search:
                rt.state.anchor_key = first.key
                rt.state.heard.update({first.track.ref, playback_ref(first)})
            if seed_as_anchor:
                first = None
        await wave_store.create(sid, user.id, mode, seed_json, origin=origin, client=client,
                                restart_of=restart_of, taste_model=taste_model, request=request)
        _rt[sid] = rt
        started = time.perf_counter()
        if local_first:
            source = LANGUAGE_LIBRARY if strict else GENRE_LIBRARY if tuning and tuning.strict_genre else "mood_library"
            await absorb(rt, [build.GenResult(source, local)])
        if mood and seed is None and isinstance(profile, V2Profile):
            # The local language library may contain only familiar songs.
            # Include discovery candidates before the client buffers its first 20.
            saved = await moods.saved_candidates(rt.user_id, mood)
            rt.saved_mood_loaded = True
            if saved:
                await absorb(rt, [build.GenResult("mood_library", saved)])
        if seeds or seed_track is not None or seed_artist is not None:
            sources = generators(profile, seed_track, seed_artist, seeds)
            if local_first and isinstance(profile, V2Profile) and "favorites" in sources:
                # Deferred radios must not keep the local history out of the first batch.
                favorites = sources.pop("favorites")
                await absorb(rt, [build.GenResult("favorites", await favorites())])
            retrievers = list(sources.items())
            if search and seed_track and svc.deezer is not None:
                async def anchor_artist_top() -> list[CatalogTrack]:
                    ref = seed_track.artist_ref or await build.artist_by_name(seed_track.artist)
                    if not ref or not ref.startswith("dz:"):
                        return []
                    return await svc.deezer.get_artist_top(split_ref(ref)[1], limit=10)

                retrievers.insert(0, (ARTIST_SONGS, anchor_artist_top))
            await _gather(sid, rt, retrievers,
                          lambda: (not strict or local_first) and len(rt.state.pool) >= BATCH,
                          defer=local_first and bool(rt.state.pool))
        if strict and not local_first:
            await absorb(rt, [build.GenResult(LANGUAGE_LIBRARY, local)])
        if not rt.state.pool and not seed and not state.strict_filters:
            liked = sorted((t for t in profile.tracks.values() if t.nd_song_id and t.score > 0),
                           key=lambda t: -t.score)
            fallback = [track.model_copy(update={"ref": f"nd:{t.nd_song_id}", "source": "nd", "id": t.nd_song_id})
                        for t in liked[:200] if (track := build.taste_track(t)) is not None]
            await absorb(rt, [build.GenResult("favorites", fallback)])
        log.debug("wave retrieval model=%s pool=%d pending=%d elapsed_ms=%.2f",
                  taste_model, len(rt.state.pool), len(rt.tasks), (time.perf_counter() - started) * 1000)
        tracks = await _hand_out(sid, rt, set(), first)
        if rt.state.strict_filters:
            rt.strict_short = len(tracks) < BATCH
        if ((strict or mood) and rt.verified_ahead < WAVE_AHEAD) or search or (seed_as_anchor and len(tracks) < BATCH):
            _refill(sid, rt)
        return _batch(sid, rt, seed_json, tracks)


async def next_batch(user: User, sid: str, played: list[Any], queued: list[str], *, append: bool = False,
                     buffer_revision: int | None = None, request_id: str | None = None) -> Batch:
    rt = await _runtime(sid, user)
    st = rt.state
    strict = st.strict_language
    pending = {task for task in rt.tasks if not task.done()}
    current_revision = buffer_revision is None or buffer_revision == st.buffer_revision
    waiting_for_candidates = rt.strict_short if st.strict_filters else not st.pool
    if not st.retired and current_revision and pending and waiting_for_candidates:
        await asyncio.wait(pending, timeout=get_settings().wave_wait_s, return_when=asyncio.FIRST_COMPLETED)
    async with rt.lock:
        st = rt.state
        if st.retired:
            raise WaveError(404, "Волна заменена новой")
        if (request_id is not None and request_id == st.last_request_id
                and buffer_revision == st.buffer_revision - 1):
            seed_json, recorded = await wave_store.record_retry(sid, user.id, played)
            tracks = [st.out[ref] for ref in st.last_delivery if ref in st.out
                      and (MOOD_ROTATION in st.out[ref].gens
                           or (st.heard_recordings | st.recent_recordings).isdisjoint(st.recording_keys(st.out[ref])))]
            if st.strict_language:
                labels = await vocal.observations(user.id, {playback_ref(track) for track in tracks})
                tracks = [track for track in tracks if st.language_policy.accepts(
                    labels.get(playback_ref(track), vocal.UNKNOWN))]
                st.offered_languages.update((track.track.ref, labels.get(playback_ref(track), vocal.UNKNOWN))
                                            for track in tracks)
            if st.tuning and st.tuning.strict_genre:
                tags = await genres.evidence({playback_ref(track) for track in tracks})
                wanted = {genres.normalize(tag) for tag in st.tuning.genres}
                tracks = [track for track in tracks if genres.expand(tags.get(playback_ref(track), set())) & wanted]
            if st.mood:
                tags = await genres.evidence({playback_ref(c) for c in tracks})
                results = await moods.resolve(tracks, tags, st.verified_recordings)
                profile = await _profile(rt, user)
                tracks = [c for c in tracks if results[c.track.ref].accepts(st.mood) and not _disliked(c, profile)]
            return _batch(sid, rt, seed_json, tracks, recorded)
        if buffer_revision is not None and buffer_revision != st.buffer_revision:
            raise WaveError(409, "wave_buffer_changed")
        seed_json, recorded, events = await wave_store.record_next(sid, user.id, played, st.taste_model)
        await _profile(rt, user)  # Must follow the event transaction, including external state changes.
        await learn(sid, rt, events)
        if not strict and not st.search_continuation and (len(st.pool) < POOL_LOW or (st.mood and rt.strict_short)):
            _refill(sid, rt)
        tracks = await _hand_out(sid, rt, {q for q in queued if q in st.out},
                                 excluded=set(queued) if append else frozenset(), append=append,
                                 advance=True, request_id=request_id)
        if rt.state.strict_filters:
            rt.strict_short = len(tracks) < BATCH
        if (((strict or st.mood) and rt.verified_ahead < WAVE_AHEAD)
                or (st.search_continuation and len(tracks) + (len(queued) if append else 0) < WAVE_AHEAD)):
            _refill(sid, rt)
        return _batch(sid, rt, seed_json, tracks, recorded)


def _mood_rotation(rt: Runtime, excluded: set[str]) -> list[build.Cand]:
    return wave_admission.mood_rotation(rt.state, rt.profile, excluded, get_settings().cfg.mixes)


async def _admit(rt: Runtime, selection: wave_admission.Selection) -> None:
    assert rt.profile is not None
    st = rt.state
    language_rejected = set()
    if st.language_policy is not None:
        observations = await vocal.observations(rt.user_id, {playback_ref(c) for c in selection.tagged()})
        language_rejected = wave_admission.apply_language(selection, st.language_policy, observations)
    tagged = selection.tagged()
    tags = await genres.evidence({playback_ref(c) for c in tagged}) if st.mood or (st.tuning and st.tuning.genres) else {}
    assessments = await moods.resolve(tagged, tags, st.verified_recordings) if st.mood else {}
    eligible = wave_admission.apply_evidence(st, rt.profile, selection, language_rejected, tags, assessments)
    # Metadata enrichment can change eligibility without adding a new pool entry.
    if eligible is not None and eligible != rt.language_candidates:
        rt.language_scan_done = False
        rt.language_candidates = eligible


async def _hand_out(sid: str, rt: Runtime, queued: set[str], first: build.Cand | None = None, *,
                    excluded: set[str] = frozenset(), append: bool = False, advance: bool = False,
                    request_id: str | None = None) -> list[build.Cand]:
    """Pick files now: replacement returns old queue entries to the pool;
    append retains the entire persisted buffer and extends it without repeats."""
    from app import listen

    assert rt.profile is not None
    st = rt.state
    cfg = get_settings().cfg.mixes
    if isinstance(rt.profile, V2Profile):
        wave_admission.prune(st, rt.profile, cfg)
        _session_weights(st, rt.profile)
    values: dict[str, float] = {}
    preceding = tuple(c.artist for c in st.out.values()) if append else ()
    selection = wave_admission.prepare(st, rt.profile, cfg, first, excluded, append=append, advance=advance)
    await _admit(rt, selection)
    started = time.perf_counter()
    vectors = await _vectors(rt, selection.eligible())
    embedded = time.perf_counter()
    previous_key = next(reversed(st.out.values())).key if append and st.out else None
    tracks = pick(st, rt.profile, rt.mode, vectors, queued=queued, first=selection.first, values=values,
                  excluded=selection.excluded, preceding=preceding, previous_key=previous_key,
                  preferences=selection.preferences, candidates=selection.candidates)
    if st.strict_language or st.mood:
        rt.verified_ahead = selection.verified_ahead(st, rt.profile, queued, append)
    picked = time.perf_counter()
    wave_batch.apply_delivery(st, tracks, vectors, selection.labels, selection.genre_matches,
                              preceding,
                              append=append, advance=advance, request_id=request_id)
    await _save(sid, rt, tracks=tracks, values=values)
    log.debug("wave selection model=%s candidates=%d handed=%d vector_ms=%.2f selection_ms=%.2f sql_ms=%.2f",
              st.taste_model, len(values), len(tracks), (embedded - started) * 1000,
              (picked - embedded) * 1000, (time.perf_counter() - picked) * 1000)
    stream = [c.track.ref for c in tracks if not c.nd_song_id and c.track.source != "nd"]
    if stream:
        listen.prefetch(rt.user_id, stream)
    # the light copies for a metered network (app.light): library songs plain, the others after their files load
    listen.warm_light([f"nd:{c.nd_song_id}" if c.nd_song_id else c.track.ref for c in tracks
                       if c.nd_song_id or c.track.source != "nd"])
    return tracks


async def retire(user: User, sid: str) -> None:
    rt = await _runtime(sid, user)
    async with rt.lock:
        if not rt.state.retired:
            rt.state.retired = True
            await _save(sid, rt)
            for task in tuple(rt.tasks):
                task.cancel()
            if rt.analysis_task:
                rt.analysis_task.cancel()


async def settle(sid: str) -> None:
    """Waits for the session's background sources (tests)."""
    rt = _rt.get(sid)
    while rt is not None and rt.tasks:
        tasks = list(rt.tasks)
        await asyncio.gather(*tasks, return_exceptions=True)
        # gather() can finish synchronously for done tasks, before their discard callbacks run.
        # Remove this completed snapshot ourselves; tasks spawned while awaiting remain tracked.
        rt.tasks.difference_update(tasks)


async def reset() -> None:
    """Forget the sessions in memory and stop their tasks (shutdown, tests): they load from the database again."""
    tasks = set()
    for rt in _rt.values():
        tasks.update(rt.tasks)
        if rt.analysis_task:
            tasks.add(rt.analysis_task)
    _rt.clear()
    for task in tasks:
        task.cancel()
    await asyncio.gather(*tasks, return_exceptions=True)


def generator_title(name: str) -> str:
    return TITLES.get(name) or build.GENERATOR_TITLES.get(name, name)


__all__ = ["BATCH", "Batch", "WaveError", "generator_title", "next_batch", "reset", "settle", "start"]
