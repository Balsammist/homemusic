"""Present one published personal edition without further database reads."""

from app.api.schemas import MixTrackOut
from app.mixes.personal_read import Edition, personal_title


def personal_groups(edition: Edition, tracks: dict[int, list[MixTrackOut]]) -> list[dict]:
    groups = []
    for mix, series, kind, daily_number in edition.numbered():
        group = {"id": series.id, "title": personal_title(mix, series, daily_number), "mix_id": mix.id,
                 "kind": kind, "tracks": tracks[mix.id], "custom_title": series.custom_title}
        if kind == "daily":
            number = series.anchors.get("series_number", daily_number)
            group.update(series_number=number, description=mix.title)
        if kind == "mood":
            group["mood"] = series.anchors["mood"]
            count = len(group["tracks"])
            if count < 30:
                group["description"] = f"Подходит треков — {count}" if count else "Пока нет подходящих треков"
        groups.append(group)
    order = {"supermix": 0, "daily": 1, "new_releases": 2, "mood": 3}
    groups.sort(key=lambda g: (order[g["kind"]], g.get("series_number", 0), g.get("mood", "")))
    return groups
