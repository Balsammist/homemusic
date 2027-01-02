"""Check position and pause across a source change on an isolated GTK player."""

import io
import sys
import wave
from pathlib import Path

from fixture_backend import TRACKS, Fixture, backend
from verify_desktop import Instance, NativeDisplay
from verify_prefetch import slow_link


def exercise(app, events):
    app.until(lambda s: s["page"] == "home" and not s["status"])
    app.rpc("navigate", page="likes")
    app.until(lambda s: s["page"] == "likes" and s["items"] == 6)
    app.rpc("play", index=0)
    start = app.until(lambda s: s["playing"] and s["position"] > 1)["position"]
    first = "file:hitmoz:fast"
    app.rpc("pin", ref=first, provider="hitmoz", duration=20)

    def resumed(state):
        if state["source_selected"] != first or not state["playing"]:
            return False
        if state["resolving"] or not state["position"]:
            return False
        assert state["position"] >= start - 0.2, (start, state["position"])
        return state["position"] > start + 0.35

    moving = app.until(resumed)
    print("Restored", start, moving["position"])

    def recovered(_):
        offset = next((v for k, v, _ in events if k == "disconnect"), None)
        return offset is not None and any(
            k == "resume" and v and v.startswith(f"bytes {offset}-")
            for k, v, _ in events
        )

    app.until(recovered)
    app.rpc("pause")
    paused = app.until(lambda s: s["paused"])["position"]
    second = "file:hitmos_fm:strong"
    app.rpc("pin", ref=second, provider="hitmos_fm", duration=20)
    app.until(
        lambda s: (
            s["source_selected"] == second
            and not s["resolving"]
            and s["paused"]
            and abs(s["position"] - paused) < 0.22
        )
    )
    app.assert_paused_stable()
    print("Paused", paused)
    app.rpc("pause")
    app.until(lambda s: s["playing"] and s["position"] > paused + 0.3)
    app.rpc("pin", ref="file:fixture:0", provider="fixture", duration=20)
    app.until(lambda s: s["source_selected"] == "file:fixture:0" and s["resolving"])
    app.rpc("next")
    next_track = app.until(
        lambda s: (
            s["canonical_ref"] == TRACKS[1]["ref"]
            and s["position"] > 0.3
            and s["playing"]
        )
    )
    assert next_track["position"] < paused, next_track["position"]
    print("PASS source change, range recovery, paused restore and cancellation")


def main(out):
    out.mkdir()
    display = NativeDisplay(out)
    fixture = Fixture()
    fixture.listen_stream = True
    buffer = io.BytesIO()
    with wave.open(buffer, "wb") as sample:
        sample.setparams((1, 2, 16000, 0, "NONE", "not compressed"))
        sample.writeframes(b"\0\0" * 16000 * 20)
    fixture.audio = buffer.getvalue()
    events = []
    try:
        display.start()
        with (
            backend(fixture) as (_, base),
            slow_link(base, events, "file:hitmoz:fast") as proxy,
        ):
            app = Instance(out, 1, proxy)
            try:
                exercise(app, events)
            finally:
                app.close()
                for event in events:
                    print(*event)
    finally:
        display.close()


if __name__ == "__main__":
    main(Path(sys.argv[1]).resolve())
