"""Exercise GTK shutdown before first login with disposable fixture profiles."""

import json
import os
from contextlib import contextmanager
from pathlib import Path

from fixture_backend import backend
from verify_desktop import Instance, NativeDisplay


@contextmanager
def session(out, name, base, seed=None):
    app = Instance(out, name, base, seed)
    try:
        yield app, app.root / "settings.json"
    finally:
        app.close()
    assert app.app.returncode == 0


def playback(path):
    return json.loads(path.read_text())["playback"]


def exercise(out):
    with backend() as (_, base):
        with session(out, "initial", base) as (app, saved):
            app.until(lambda s: s["page"] == "home" and not s["status"])
            app.rpc("navigate", page="likes")
            app.until(lambda s: s["items"] == 6)
            app.rpc("play", index=1)
            app.until(lambda s: s["playing"] and s["position"] > 1)
            app.rpc("pause")
            state = app.until(lambda s: s["paused"])
    expected = playback(saved)
    assert expected["position"] > 0 and len(expected["queue"]) > 1
    with session(out, "offline", base, saved) as (app, offline):
        app.until(lambda s: s["status"] and not s["queue"])
    actual = playback(offline)
    for snapshot in (expected, actual):
        print(len(snapshot["queue"]), snapshot["index"], snapshot["position"])
    assert actual == expected, "offline shutdown overwrote playback"
    with backend() as (_, base):
        with session(out, "online", base, offline) as (app, cleared):
            restored = app.until(lambda s: s["paused"] and s["position"] > 0)
            for key in ("queue_refs", "index", "track"):
                assert restored[key] == state[key], key
            assert abs(restored["position"] - expected["position"]) < 0.22
            app.rpc("clear_fixture_playback")
        assert not playback(cleared)["queue"]
        with session(out, "empty", base, cleared) as (app, _):
            assert not app.until(lambda s: s["page"] == "home")["queue"]
    print("PASS offline exit, online restore and explicit reset")


if __name__ == "__main__":
    output = Path(os.environ["HOMEMUSIC_ROOT"]) / "evidence" / "offline"
    output.mkdir()
    display = NativeDisplay(output)
    try:
        display.start()
        exercise(output)
    finally:
        display.close()
