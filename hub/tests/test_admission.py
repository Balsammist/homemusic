"""Synthetic mix and wave inputs. No services or database are needed."""

from copy import deepcopy
from datetime import datetime, timedelta

import pytest

from app.catalog.models import CatalogTrack
from app.config import MixesCfg
from app.matching.normalize import fingerprint
from app.mixes import admission
from app.mixes.taste import Profile, TasteTrack, artist_key
from app.mixes.taste_math import V2Profile

NOW = datetime(2026, 12, 30, 12)


@pytest.fixture
def track():
    return CatalogTrack(
        ref="dz:42", source="dz", id="42", title="Тест 42", artist="Группа 42", artists=["Группа 42"], duration_s=200
    )


def decide(track, profile, *, familiar=False, days=None, song_id=None):
    before = deepcopy((track, profile))
    result = admission.decide(track, profile, MixesCfg(), nd_song_id=song_id, familiar=familiar, repeat_days=days)
    assert (track, profile) == before
    return result


@pytest.mark.parametrize("profile_type", [Profile, V2Profile])
def test_early_rejections_preserve_familiarity_and_priority(track, profile_type):
    profile = profile_type(user_id=1, now=NOW)
    track = track.model_copy(update={"title": "Тест 42 (Live)", "duration_s": 1})
    profile.disliked_ids.add(track.ref)
    assert decide(track, profile, familiar=True) == ("disliked", True)
    profile.disliked_ids.clear()
    assert decide(track, profile, familiar=True) == ("version", True)
    assert decide(track.model_copy(update={"title": "Тест 42"}), profile, familiar=True) == ("duration", True)


def test_artist_threshold_and_duration_edges(track):
    profile = Profile(user_id=1, now=NOW)
    key = artist_key(track.artist)
    profile.artist_listens[key] = 5
    assert decide(track.model_copy(update={"duration_s": 90}), profile, familiar=True) == (None, False)
    profile.artist_listens[key] += 1
    assert decide(track.model_copy(update={"duration_s": 600}), profile) == (None, True)


def test_v1_rejects_negative_before_recent_and_preserves_incoming_flag(track):
    profile = Profile(user_id=1, now=NOW)
    song = TasteTrack(key="nd:test", score=-1, last_played=NOW - timedelta(days=3))
    profile.by_id[song.key] = song.key
    profile.tracks[song.key] = song
    assert decide(track, profile, song_id="test", familiar=True) == ("negative_score", True)
    song.score = 0
    assert decide(track, profile, song_id="test") == ("recent", False)
    assert decide(track, profile, song_id="test", days=0) == (None, True)


def test_v2_checks_identity_and_updates_familiarity_even_on_rejection(track):
    profile = V2Profile(user_id=1, now=NOW)
    fp = fingerprint(track.artist, track.title)
    profile.recent_keys[fp] = 1
    assert decide(track, profile, familiar=True) == ("recent", False)
    song = TasteTrack(key="nd:test", heard30=True, last_heard=NOW - timedelta(days=2))
    profile.by_id[fp] = song.key
    profile.tracks[song.key] = song
    assert decide(track, profile) == ("recent", True)
    profile.recent_keys.clear()
    profile.recent_keys[song.key] = 1
    assert decide(track, profile) == ("recent", True)
    assert decide(track, profile, days=2) == ("recent", True)
    assert decide(track, profile, days=1) == (None, True)
    song.heard30 = False
    song.downloaded = True
    assert decide(track, profile, days=0) == (None, False)
    song.liked = True
    assert decide(track, profile, days=0) == (None, True)
