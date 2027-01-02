from types import SimpleNamespace
from unittest.mock import AsyncMock

from app.mixes import personal_read, personal_store


async def test_missing_snapshot_does_not_load_rows(monkeypatch):
    rows = AsyncMock()
    monkeypatch.setattr(personal_store, "latest", AsyncMock(return_value=None))
    monkeypatch.setattr(personal_store, "personal_rows", rows)
    assert await personal_read.current(None, 7) == personal_read.Edition(None, [])
    rows.assert_not_awaited()


async def test_one_outdated_mix_hides_whole_edition(monkeypatch):
    snapshot = SimpleNamespace(id=13)
    valid = SimpleNamespace(stats_json={"personal_edition": personal_store.EDITION_VERSION})
    rows = AsyncMock(return_value=[(valid, None), (SimpleNamespace(stats_json=None), None)])
    monkeypatch.setattr(personal_store, "latest", AsyncMock(return_value=snapshot))
    monkeypatch.setattr(personal_store, "personal_rows", rows)
    assert await personal_read.current(None, 7) == personal_read.Edition(snapshot, [], stale=True)
    rows.assert_awaited_once_with(None, 13)


def test_daily_numbers_skip_specials_and_titles_respect_overrides():
    mix = SimpleNamespace(title="Сохранённое")
    rows = [
        (mix, SimpleNamespace(anchors=anchors, custom_title=custom))
        for anchors, custom in [
            ({"series_number": 7}, None),
            ({"tracks": ["series:supermix"]}, None),
            ({"mood": "test"}, "Личное"),
            ({}, None),
        ]
    ]
    numbered = personal_read.Edition(None, rows).numbered()
    assert [personal_read.personal_title(m, s, n) for m, s, _, n in numbered] == [
        "Микс дня №7", "Сохранённое", "Личное", "Микс дня №2",
    ]
