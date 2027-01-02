"""Shared edition visibility and numbering for the home page and search."""

from dataclasses import dataclass

from sqlalchemy.ext.asyncio import AsyncSession

from app.mixes import genres, personal, personal_store
from app.models import Mix, PersonalMixSeries, PersonalMixSnapshot


@dataclass(frozen=True)
class Edition:
    snapshot: PersonalMixSnapshot | None
    rows: list[tuple[Mix, PersonalMixSeries]]
    stale: bool = False

    def numbered(self):
        daily_number = 0
        for mix, series in self.rows:
            kind = personal.kind(series.anchors)
            if kind == "daily":
                daily_number += 1
            yield mix, series, kind, daily_number


async def current(s: AsyncSession, user_id: int) -> Edition:
    snapshot = await personal_store.latest(s, user_id)
    if snapshot is None:
        return Edition(None, [])
    rows = await personal_store.personal_rows(s, snapshot.id)
    if any((mix.stats_json or {}).get("personal_edition") != personal_store.EDITION_VERSION for mix, _ in rows):
        # Keep the period and basis for the loading state, but hide every list.
        return Edition(snapshot, [], stale=True)
    return Edition(snapshot, rows)


def personal_title(mix: Mix, series: PersonalMixSeries, daily_number: int) -> str:
    if series.custom_title:
        return series.custom_title
    if personal.kind(series.anchors) == "daily":
        return f"Микс дня №{series.anchors.get('series_number', daily_number)}"
    return genres.MOOD_TITLES.get(series.anchors.get("mood"), mix.title)
