"""Recommendation replay uses bounded immutable snapshots and exact account attribution."""

from datetime import UTC, datetime, timedelta

import pytest
from sqlalchemy import delete, func, select

from app.catalog.recordings import bind_source, quarantine_source
from app.db import dispose, init_engine, session_scope
from app.mixes import offer_store, rank_eval
from app.mixes.offer_store import OfferCandidate, export_dataset, prune, remember
from app.models import PlayEvent, Recording, RecordingISRC, User

NOW = datetime(2026, 12, 9, 12)
MBID = "f2c21d20-7d1b-4a9c-9b2b-0230ee939ab6"
ISRC = "GBAYE9200070"


@pytest.fixture
async def accounts(db_file, monkeypatch):
    init_engine(db_file)
    monkeypatch.setattr(offer_store, "utcnow", lambda: NOW)
    try:
        async with session_scope() as s:
            a, b = [User(nd_username=name, nd_password_enc="fixture") for name in ("alice", "bob")]
            s.add_all([a, b])
            await s.flush()
        yield a.id, b.id
    finally:
        await dispose()


def offer(user_id, offer_id="offer-one", request_id="client-request", **overrides):
    return {"user_id": user_id, "offer_id": offer_id, "request_id": request_id, "session_id": "wave-session",
            "policy_version": rank_eval.BASELINE, "strict_filter": True,
            "candidates": [OfferCandidate("item-one", "dz:1", "local-song", .6, session_similarity=.1)], **overrides}


def journal(user_id, event_id, **overrides):
    fields = {"kind": "exposure", "client": "app/v3", "ref": "nd:local-song", "nd_song_id": "local-song",
              "request_id": "client-request", "offer_id": "offer-one", "item_id": "item-one",
              "session_id": "wave-session", "received_at": NOW + timedelta(minutes=5),
              "ts": NOW + timedelta(seconds=3), **overrides}
    return PlayEvent(user_id=user_id, event_id=event_id, **fields)


async def test_first_write_wins_and_verified_identity_is_frozen(accounts):
    alice, bob = accounts
    async with session_scope() as s:
        s.add(Recording(mbid=MBID, metadata_json={}))
        await s.flush()
        s.add(RecordingISRC(mbid=MBID, isrc=ISRC))
        await s.flush()
        assert await bind_source(s, "dz:1", MBID, isrc=ISRC)
        assert await bind_source(s, "nd:local-song", MBID, isrc=ISRC)
        assert await remember(s, **offer(alice))
        assert await remember(s, **offer(bob, candidates=[OfferCandidate("item-one", "dz:2", None, .2)]))
        assert not await remember(s, **offer(alice, candidates=[OfferCandidate("item-one", "dz:3", None, .9)]))
        await quarantine_source(s, "dz:1")
        await quarantine_source(s, "nd:local-song")
    async with session_scope() as s:
        a = await export_dataset(s, user_id=alice, start=NOW - timedelta(days=1), as_of=NOW + timedelta(days=1))
        b = await export_dataset(s, user_id=bob, start=NOW - timedelta(days=1), as_of=NOW + timedelta(days=1))
    assert a.kind == "recorded" and a.offers[0].strict_filter
    first = a.offers[0].candidates[0]
    assert first.recording_id == f"mb:{MBID}" and first.v2_score == .6
    assert first.features_at == NOW.replace(tzinfo=UTC) and first.session_similarity == .1
    assert first.genre_match is None
    assert b.offers[0].candidates[0].recording_id == "dz:2"


async def test_export_requires_matching_journal_and_never_invents_exposure(accounts):
    alice, bob = accounts
    async with session_scope() as s:
        assert await remember(s, **offer(alice))
        assert await remember(s, **offer(alice, offer_id="other-revision"))
        s.add_all([
            journal(alice, "heard", kind="finish", ts=NOW + timedelta(seconds=120)),
            journal(alice, "displayed"),
            journal(alice, "wrong-offer", offer_id="absent"),
            journal(alice, "wrong-request", request_id="another-request"),
            journal(alice, "wrong-session", session_id="other-session"),
            journal(alice, "wrong-item", item_id="other-item"),
            journal(alice, "wrong-ref", ref="dz:wrong", nd_song_id=None),
            journal(alice, "navidrome-import", client="navidrome"),
            journal(alice, "dev", client="app/v3-debug"),
            journal(alice, "late", received_at=NOW + timedelta(days=2)),
            journal(alice, "older", ts=NOW - timedelta(seconds=1)),
            journal(alice, "unexposed-skip", offer_id="other-revision", kind="skip", position_s=70, listened_ms=4000),
            journal(bob, "other-account"),
        ])
    async with session_scope() as s:
        replay = await export_dataset(s, user_id=alice, start=NOW - timedelta(hours=1), as_of=NOW + timedelta(days=1))
        other = await export_dataset(s, user_id=bob, start=NOW - timedelta(hours=1), as_of=NOW + timedelta(days=1))
    assert [o.request_id for o in replay.offers] == ["offer-one", "other-revision"]
    assert {e.event_id for e in replay.events} == {"displayed", "heard", "unexposed-skip"}
    assert next(e.position_s for e in replay.events if e.event_id == "unexposed-skip") == 4
    index = rank_eval.event_index(replay)
    assert rank_eval.judge(replay.offers[0], index, observation_end=NOW.replace(tzinfo=UTC) + timedelta(days=1))[0] == {
        "item-one": 1,
    }
    assert rank_eval.judge(replay.offers[1], index, observation_end=NOW.replace(tzinfo=UTC) + timedelta(days=1))[0] == {}
    assert not other.offers and not other.events


async def test_capture_is_bounded_and_invalid_optional_values_remain_missing(accounts, monkeypatch):
    alice, _ = accounts
    monkeypatch.setattr(offer_store, "MAX_CANDIDATES", 3)
    visited = []

    def candidates():
        for i in range(10):
            visited.append(i)
            yield OfferCandidate(f"item-{i}", f"dz:{i}", None, .5, facet_similarity=1.1, genre_match=float("nan"))

    async with session_scope() as s:
        assert await remember(s, **offer(alice, candidates=candidates()))
        data = await export_dataset(s, user_id=alice, start=NOW - timedelta(days=1), as_of=NOW + timedelta(days=1))
        assert len(data.offers[0].candidates) == 3
        assert all(c.facet_similarity is c.genre_match is None for c in data.offers[0].candidates)
    assert visited == [0, 1, 2]


async def test_retention_limits_each_account_and_expires_inactive_accounts(accounts, monkeypatch):
    alice, bob = accounts
    monkeypatch.setattr(offer_store, "MAX_OFFERS_PER_USER", 2)
    current = NOW
    monkeypatch.setattr(offer_store, "utcnow", lambda: current)
    async with session_scope() as s:
        assert await remember(s, **offer(bob))
        for i in range(3):
            current = NOW + timedelta(seconds=i + 1)
            assert await remember(s, **offer(alice, offer_id=f"offer-{i}"))
    async with session_scope() as s:
        remaining = await export_dataset(s, user_id=alice, start=NOW - timedelta(days=1), as_of=NOW + timedelta(days=1))
        assert [o.request_id for o in remaining.offers] == ["offer-1", "offer-2"]
        assert await prune(s, now=NOW + offer_store.RETENTION + timedelta(seconds=1)) == 1
        assert await s.scalar(select(func.count()).select_from(offer_store._snapshots)) == 2
        await s.execute(delete(User).where(User.id == alice))
        assert await s.scalar(select(func.count()).select_from(offer_store._snapshots)) == 0
