"""Synthetic delivery events and failure paths for artist seeds."""

from unittest.mock import AsyncMock

import pytest

from app import auth
from app.mixes import wave, wave_seed, wave_signals
from tests.test_wave import cand, state


def test_playback_id_precedes_requeued_track_but_must_match_its_identity():
    first, second = cand(1), cand(1)
    first.nd_song_id = second.nd_song_id = "song"
    st = state(first)
    played = wave._start(st, first, "old")
    st.out[second.track.ref] = second
    assert wave._match(st, "nd:song", None, "old") == ("played", played)
    assert wave._match(st, first.track.ref, None, "new") == ("out", second)
    assert wave._match(st, "nd:another", None, "old") is None
    assert wave._match is wave_signals._match


def test_history_and_signals_retain_only_recent_entries():
    st = state()
    for index in range(53):
        item = cand(index, familiar=index % 2 == 0)
        st.out[item.track.ref] = st.pool[item.track.ref] = item
        wave._start(st, item)
        wave._signal(st.pos, item.track.ref)
    wave._signal(st.pos, "dz:44")
    assert not st.out and not st.pool
    assert st.started == 53 and st.started_familiar == 27
    assert [x.ref for x in st.played] == [f"dz:{n}" for n in range(3, 53)]
    assert st.pos == ["dz:43", *(f"dz:{n}" for n in range(45, 53)), "dz:44"]


@pytest.mark.parametrize("seed", [{"ref": "nd:song", "by_artist": True}, {"nd_artist_id": "artist"}])
async def test_artist_failure_closes_client_and_preserves_api_error(monkeypatch, seed):
    nd = AsyncMock()
    nd.get_song.side_effect = nd.get_artist.side_effect = TimeoutError()
    monkeypatch.setattr(auth, "user_navidrome", lambda user: nd)
    with pytest.raises(wave.WaveError) as raised:
        await wave._seed(seed, object())
    assert wave._seed is wave_seed._seed
    assert raised.value.status == 404
    nd.aclose.assert_awaited_once()
