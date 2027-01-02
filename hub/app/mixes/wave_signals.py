"""Match delivery to playback and fold session signals without I/O."""

from __future__ import annotations

from datetime import datetime

from app.mixes import build, feedback
from app.mixes.taste import EARLY_SKIP_S, skip_weight
from app.mixes.taste_math import V2Profile, recommended, saturation, self_selected
from app.mixes.taste_snapshot import TasteEvent
from app.mixes.wave_state import Played, State

HISTORY_MAX = 50
SIGNALS_MAX = 10  # the session's latest likes / skips its sound centers are made of


def _match(st: State, ref: str | None, nd: str | None,
           playback_id: str | None = None) -> tuple[str, build.Cand | Played] | None:
    """The handed out track an event names (by its ref or Navidrome song; `nd:<song>` refs too)."""
    if ref and ref.startswith("nd:"):
        ref, nd = None, nd or ref[3:]
    if playback_id:
        for x in reversed(st.played):
            if x.playback_id == playback_id and ((ref and x.ref == ref) or (nd and x.nd_song_id == nd)):
                return "played", x
    for c in st.out.values():
        if (ref and c.track.ref == ref) or (nd and c.nd_song_id == nd):
            return "out", c
    for x in reversed(st.played):
        if (ref and x.ref == ref) or (nd and x.nd_song_id == nd):
            return "played", x
    return None


def _start(st: State, c: build.Cand, playback_id: str | None = None) -> Played:
    st.out.pop(c.track.ref, None)
    st.pool.pop(c.track.ref, None)
    x = _as_played(c)
    x.playback_id = playback_id
    st.played = [*st.played, x][-HISTORY_MAX:]
    st.mark_heard(c)
    st.started += 1
    st.started_familiar += c.familiar
    return x


def _signal(keys: list[str], key: str) -> None:
    if key in keys:
        keys.remove(key)
    keys.append(key)
    del keys[:-SIGNALS_MAX]


def _as_played(c: build.Cand) -> Played:
    return Played(ref=c.track.ref, nd_song_id=c.nd_song_id, key=c.key, artist=c.artist, familiar=c.familiar,
                  track=c.track.model_dump(mode="json"))


def _session_weights(st: State, profile: V2Profile) -> None:
    from app.favorites import fold
    from app.mixes.taste_snapshot import Subject

    events, by_id, positives, negative, skips = [], {}, {}, [], {}
    for eid, data in sorted(st.signals.items(), key=lambda x: (x[1]["ts"], x[0])):
        values = {k: data[k] for k in TasteEvent.__dataclass_fields__ if k in data}
        values["ts"] = datetime.fromisoformat(values["ts"])
        values["received_at"] = datetime.fromisoformat(values["received_at"])
        e = TasteEvent(**values)
        t = profile.find(ref=e.ref, nd_song_id=e.nd_song_id)
        key = t.key if t else data["key"]
        events.append(e)
        by_id[eid] = key, data["artist"]
    if profile.continuous:
        events = list(feedback.playback_events(events))
    for e in events:
        key, artist = by_id[e.event_id]
        data = st.signals[e.event_id]
        if e.reverts_event_id:
            continue
        if profile.continuous and e.kind in ("skip", "finish"):
            strength = feedback.signal(e, e.duration_s or data.get("length"),
                                       manual=self_selected(e.context), automatic=recommended(e.context))
            for name in list(skips):
                skips[name] *= .8
            if strength < 0:
                skips[artist] = min(2., skips.get(artist, 0.) - strength)
                if strength <= -.5:
                    negative.append(key)
            elif strength > 0:
                positives[key] = positives.get(key, 0) + strength
        elif e.kind == "finish":
            positives[key] = positives.get(key, 0) + 2
        elif e.kind == "skip" and e.position_s is not None:
            if e.position_s < EARLY_SKIP_S:
                negative.append(key)
                skips[data["artist"]] = skips.get(data["artist"], 0) + 1
            else:
                positives[key] = positives.get(key, 0) + skip_weight(e.position_s, e.duration_s or data.get("length"))
    subjects = [Subject(x.target_type, tuple(x.aliases), x.ref, x.nd_id, x.data or {})
                for x in profile.favorite_states.values()]
    for state in fold(events, subjects).values():
        if not state.liked:
            continue
        key, _ = by_id[state.event.event_id]
        current = profile.find(ref=state.ref, nd_song_id=state.nd_id)
        # A fresh global unlike removes only the session like, never finish/late-skip evidence.
        journalled = any(x.target_type == "track" and
                         ((state.ref and x.ref == state.ref) or (state.nd_id and x.nd_id == state.nd_id))
                         for x in profile.favorite_states.values())
        if not journalled or (current and current.liked):
            positives[key] = positives.get(key, 0) + 1
    explicit = {}
    for e in events:
        if e.kind in ("dislike", "undislike"):
            explicit[by_id[e.event_id][0]] = e
    for key, e in explicit.items():
        if e.kind == "dislike":
            negative.append(key)
            artist = by_id[e.event_id][1]
            skips[artist] = skips.get(artist, 0) + 1
    st.positive_weights = {key: saturation(weight) for key, weight in positives.items() if weight > 0}
    st.pos = list(st.positive_weights)[-SIGNALS_MAX:]
    st.positive_weights = {key: st.positive_weights[key] for key in st.pos}
    st.neg = list(dict.fromkeys(reversed(negative)))[:SIGNALS_MAX]
    st.skips = skips
