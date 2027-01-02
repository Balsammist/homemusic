"""Admission from synthetic evidence, without a database or catalog."""

import pytest

from app.config import MixesCfg
from app.mixes import moods, vocal, wave
from app.mixes import wave_admission as admission
from tests.test_wave import cand, profile, state


def prepare(st, first=None, *, append=False, advance=False):
    return admission.prepare(st, profile(), MixesCfg(), first, set(), append=append, advance=advance)


@pytest.mark.parametrize("append", [True, False])
def test_buffer_and_aliases_are_reserved_only_for_append(append):
    buffered, alias, recent, heard, fresh = map(cand, range(5))
    st = state(alias, recent, heard, fresh)
    st.unique_recordings = True
    st.out[buffered.track.ref] = buffered
    st.verified_recordings = {c.track.ref: "shared" for c in (buffered, alias)}
    st.recent_recordings.update(st.recording_keys(recent))
    st.mark_heard(heard)
    selection = prepare(st, append=append)
    assert selection.eligible() == ([fresh] if append else [buffered, alias, fresh])
    assert selection.verified_ahead(st, profile(), set(st.out), append) == (2 if append else 3)


def test_only_missing_language_on_otherwise_eligible_tracks_triggers_verification():
    seed, missing, wrong_genre, wrong_mood, local = map(cand, range(5))
    local.nd_song_id = "local"
    st = state(missing, wrong_genre, wrong_mood, local)
    st.tuning = wave.WaveTuning(genres=["rock"], strict_genre=True)
    st.mood = "calm"
    st.language_policy = vocal.LanguagePolicy(mode="strict", languages=["ru"])
    selection = prepare(st, seed)
    observation = vocal.VocalObservation(
        status="vocal", vocal_languages=["ru"], language_source="test", language_confidence=1
    )
    rejected = admission.apply_language(selection, st.language_policy, {"nd:local": observation})
    assert selection.first is None
    assert seed not in selection.tagged()
    tags = {wave.playback_ref(c): {"rock"} for c in (missing, wrong_mood, local)}
    results = {
        c.track.ref: moods.Assessment(c.track.ref, None if c is wrong_mood else "calm", None, (), {})
        for c in selection.tagged()
    }
    eligible = admission.apply_evidence(st, profile(), selection, rejected, tags, results)
    # The verifier only iterates the pool. A rejected seed may also be in the rescan set.
    assert eligible == {seed.track.ref, missing.track.ref}
    assert eligible & st.pool.keys() == {missing.track.ref}
    assert selection.eligible() == [local]
    assert selection.genre_matches[local.track.ref] == 1
    assert selection.preferences[local.track.ref] == pytest.approx(1.1)


@pytest.mark.parametrize("fresh_matches", [True, False])
def test_rotation_only_after_exhaustion_and_never_for_early_skips(fresh_matches):
    fresh = cand(10)
    st = state(fresh)
    st.mood = "calm"
    st.played = [wave._as_played(cand(i)) for i in range(6)]
    st.played[0].kind = "skip"
    st.played[0].position_s = 3
    selection = prepare(st, advance=True)
    assert [c.track.ref for c in selection.rotation] == [st.played[1].ref]
    results = {
        c.track.ref: moods.Assessment(c.track.ref, "calm" if c is not fresh or fresh_matches else None, None, (), {})
        for c in selection.tagged()
    }
    admission.apply_evidence(st, profile(), selection, set(), {}, results)
    assert selection.eligible() == ([fresh] if fresh_matches else selection.rotation)
