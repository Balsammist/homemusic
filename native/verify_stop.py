"""Stop during a blocked Hub request. Run via tools/owned_gtk.sh."""

import os
import subprocess
import threading
import time
from pathlib import Path

from fixture_backend import Fixture, backend
from verify_desktop import NativeDisplay
from verify_offline import session


class SlowListen(Fixture):
    def __init__(self):
        super().__init__()
        self.pending = threading.Event()
        self.resume = threading.Event()
        self.sent = threading.Event()

    def response(self, method, path, body, query):
        if path != "/api/listen":
            return super().response(method, path, body, query)
        self.pending.set()
        assert self.resume.wait(10)
        result = super().response(method, path, body, query)
        self.sent.set()
        return result


def exercise(output):
    fixture = SlowListen()
    with backend(fixture) as (_, base), session(output, "stop", base) as (app, _):
        app.until(lambda s: s["page"] == "home" and not s["status"])
        app.rpc("navigate", page="likes")
        app.until(lambda s: s["items"] == 6)
        app.rpc("play", index=0)
        try:
            assert fixture.pending.wait(5)
            assert app.rpc()["resolving"]
            subprocess.run(
                [
                    "busctl",
                    "--user",
                    "call",
                    f"org.mpris.MediaPlayer2.homemusic.test.p{app.app.pid}",
                    "/org/mpris/MediaPlayer2",
                    "org.mpris.MediaPlayer2.Player",
                    "Stop",
                ],
                check=True,
                timeout=4,
            )
        finally:
            fixture.resume.set()
        assert fixture.sent.wait(5)
        app.until(lambda s: not s["resolving"])
        deadline = time.monotonic() + 1
        while time.monotonic() < deadline:
            state = app.rpc()
            assert not state["playing"] and not state["position"], "late playback"
            time.sleep(0.05)
        app.rpc("play", index=0)
        app.until(lambda s: s["playing"] and s["position"] > 0.2)
        print("PASS Stop rejects a late source and explicit replay works")


if __name__ == "__main__":
    if os.environ.get("HOMEMUSIC_VERIFY_PRIVATE_BUS") != "1":
        raise SystemExit("Run with tools/owned_gtk.sh")
    output = Path(os.environ["HOMEMUSIC_ROOT"]) / "evidence" / "stop"
    output.mkdir()
    display = NativeDisplay(output)
    try:
        display.start()
        exercise(output)
    finally:
        display.close()
