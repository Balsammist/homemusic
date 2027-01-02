"""Exercise refresh controls in a private GTK profile via tools/owned_gtk.sh."""

import os
from pathlib import Path

from fixture_backend import PERSONAL_GROUPS, backend
from verify_desktop import Instance, NativeDisplay

PATH = "/api/mixes/personal"
SERIES = "fixture-daily-0"
PAGE = "personal:" + SERIES


def exercise(app, fixture, display):
    def click(name):
        app.until(lambda _: app.rpc(probe_widget=name).get("widget_rect"))
        control = app.rpc(probe_widget=name)
        display.pointer(control, control["widget_rect"], 0, click_only=True)

    def navigate(page):
        app.rpc("navigate", page=page)
        app.until(lambda s: s["page"] == page and s["navigation_motion"]["progress"] is None)

    def rows(groups):
        expected = [t["ref"] for t in groups[0]["tracks"]]
        app.until(lambda s: s["page"] == PAGE and app.rpc("navigation_probe")["rows"] == expected)

    app.until(lambda s: s["page"] == "home" and not s["status"])
    app.rpc("motion", mode=0)
    navigate(PAGE)
    rows(PERSONAL_GROUPS)
    navigate("home")
    # Each POST receives a building snapshot, then the next poll sees the new order.
    start = len(fixture.requests)
    for widget in ("home-mixes-refresh", "personal-mix-refresh"):
        before = getattr(fixture, "personal_groups", PERSONAL_GROUPS)
        gate = fixture.hold_next(PATH, dict(groups=before, building=True))
        click(widget)
        assert gate.entered.wait(5)
        if widget == "home-mixes-refresh":
            fixture.personal_groups = [dict(g, tracks=g["tracks"][::-1]) for g in before]
        else:
            assert fixture.personal_groups[1:] == before[1:]
        assert fixture.personal_groups[0]["tracks"] == before[0]["tracks"][::-1]
        navigate("likes")
        navigate(PAGE)
        rows(before)
        gate.release.set()
        rows(fixture.personal_groups)
        navigate("home")
        navigate(PAGE)
        rows(fixture.personal_groups)
    app.rpc("navigation_fence")
    calls = [(r["method"], r["path"]) for r in fixture.requests[start:] if r["path"].startswith(PATH)]
    assert calls == [
        ("POST", PATH + "/refresh"), ("GET", PATH), ("GET", PATH),
        ("POST", PATH + "/" + SERIES + "/refresh"), ("GET", PATH), ("GET", PATH),
    ], calls
    print("Passed refresh all, single series, delayed GET, building, reopen and request counts", calls)


if __name__ == "__main__":
    output = Path(os.environ["HOMEMUSIC_ROOT"]) / "evidence"
    display = NativeDisplay(output)
    try:
        display.start()
        with backend() as (fixture, base):
            app = Instance(output, 1, base)
            try:
                exercise(app, fixture, display)
            finally:
                app.close()
    finally:
        display.close()
