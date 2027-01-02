"""Run with the verify_desktop private display and bus, one scenario per process."""

import http.client
import io
import json
import sys
import threading
import time
import wave
from contextlib import contextmanager
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.parse import parse_qs, urlsplit

from fixture_backend import TRACKS, WAVE_TRACKS, Fixture, backend
from verify_desktop import Instance, NativeDisplay

RATE_KIB = 56
LATENCY = 0.18
CUT_AFTER = 65536


@contextmanager
def slow_link(upstream, events, disconnect_ref=None):
    origin = urlsplit(upstream)
    interrupted = threading.Event()

    class Proxy(BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"

        def log_message(self, *_):
            pass

        def handle(self):
            try:
                super().handle()
            except ConnectionResetError:
                # GStreamer may close a keep-alive connection between requests.
                self.close_connection = True

        def handle_fixture(self):
            url = urlsplit(self.path)
            audio = url.path == "/api/listen/stream"
            ref = parse_qs(url.query).get("ref", [""])[0]
            length = int(self.headers.get("content-length", 0))
            body = self.rfile.read(length) if length else None
            time.sleep(LATENCY)
            if url.path == "/api/listen/prefetch":
                events.append(("prefetch", json.loads(body)["refs"], time.monotonic()))
            if audio:
                events.append(("stream", ref, time.monotonic()))
            connection = http.client.HTTPConnection(
                origin.hostname, origin.port, timeout=8
            )
            forward = {
                name: value
                for name, value in self.headers.items()
                if name.casefold()
                in {"cookie", "range", "content-type", "content-length"}
            }
            try:
                connection.request(self.command, self.path, body=body, headers=forward)
                response = connection.getresponse()
                self.send_response(response.status)
                for key, value in response.getheaders():
                    if key.casefold() not in {"server", "date", "connection"}:
                        self.send_header(key, value)
                self.end_headers()
                if self.command == "HEAD":
                    return
                if audio and ref == disconnect_ref and interrupted.is_set():
                    events.append(("resume", response.getheader("Content-Range"), time.monotonic()))
                sent = 0
                while chunk := response.read(8192):
                    self.wfile.write(chunk)
                    self.wfile.flush()
                    if audio:
                        time.sleep(len(chunk) / (RATE_KIB * 1024))
                        sent += len(chunk)
                        if ref == disconnect_ref and not interrupted.is_set() and sent >= CUT_AFTER:
                            interrupted.set()
                            # A seek may already have moved the stream before the cut.
                            content_range = response.getheader("Content-Range")
                            offset = int(content_range.split()[1].split("-")[0]) if content_range else 0
                            events.append(("disconnect", offset + sent, time.monotonic()))
                            self.close_connection = True
                            return
            except (BrokenPipeError, ConnectionResetError):
                pass
            finally:
                connection.close()

        do_GET = handle_fixture
        do_POST = handle_fixture
        do_HEAD = handle_fixture

    server = ThreadingHTTPServer(("127.0.0.1", 0), Proxy)
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    try:
        yield f"http://127.0.0.1:{server.server_port}"
    finally:
        server.shutdown()
        server.server_close()
        thread.join()


def main(mode, interrupt=False):
    out = Path(sys.argv[1]).resolve()
    out.mkdir()
    display = NativeDisplay(out)
    fixture = Fixture()
    fixture.listen_stream = True
    buffer = io.BytesIO()
    with wave.open(buffer, "wb") as sample:
        sample.setparams((1, 2, 16000, 0, "NONE", "not compressed"))
        sample.writeframes(b"\0\0" * 64000)
    fixture.audio = buffer.getvalue()

    events = []

    album = mode == "album"
    tracks = TRACKS if album else WAVE_TRACKS
    tracks[1]["wave_playback_ref"] = "file:hitmos_fm:strong"
    TRACKS[4]["playback_ref"] = "file:hitmoz:fast"
    try:
        display.start()
        cut = TRACKS[4]["playback_ref"] if interrupt else None
        with backend(fixture) as (_, base), slow_link(base, events, cut) as proxy:
            app = Instance(out, 1, proxy)
            try:
                app.until(lambda s: s["title"] == "Главная" and not s["status"])
                if interrupt:
                    app.rpc("preferences")
                    app.rpc("fixture_select_settings", widget="settings-sections", index=1)
                    app.until(lambda s: s.get("settings-sections") == 1)
                    app.rpc("fixture_toggle_setting", widget="pref-normalize_volume", enabled=True)
                page = "/api/nd/albums/fixture-album" if album else "likes"
                app.rpc("navigate", page=page)
                app.until(lambda s: s["page"] == page and s["items"] == 6)
                t0 = time.monotonic()
                if album:
                    app.rpc("play", index=0)
                else:
                    app.rpc("quick", kind="wave")

                def seen(ref):
                    moving = app.until(
                        lambda s: s["canonical_ref"] == ref and s["position"] > 0.1,
                        timeout=11,
                        timing_only=True,
                    )
                    observed = time.monotonic()
                    if not moving["playing"]:
                        app.until(
                            lambda s: s["canonical_ref"] == ref and s["playing"],
                            timeout=1,
                            timing_only=True,
                        )
                    lag = time.monotonic() - observed
                    print(
                        "moving",
                        ref,
                        round(observed - t0, 3),
                        "status lag",
                        round(lag, 3),
                    )
                    assert lag < 0.3, (ref, lag)

                seen(tracks[0]["ref"])
                assert app.rpc()["normalized"] == interrupt
                time.sleep(0.85)
                inserted = time.monotonic()
                app.rpc("enqueue", index=4, next=True)
                for ref in [TRACKS[4]["ref"], tracks[1]["ref"], tracks[2]["ref"]]:
                    seen(ref)
                    if interrupt and ref == TRACKS[4]["ref"]:
                        app.until(lambda s, ref=ref: s["canonical_ref"] == ref and s["position"] > 3.5,
                                  timeout=9, timing_only=True)
                if interrupt:
                    ranges = [v for k, v, _ in events if k == "resume"]
                    assert any(v and v.startswith(f"bytes {CUT_AFTER}-") for v in ranges), events
                for tab in ("queue", "history", "now"):
                    app.rpc("panel_tab", tab=tab, timing_only=True)
                    state = app.until(
                        lambda s, tab=tab: (
                            s["panel_tab"] == tab
                            and s["panel_motion"]["progress"] is None
                        ),
                        timing_only=True,
                    )
                    motion = state["panel_motion"]
                    print(
                        tab,
                        "first paint us",
                        motion["first_paint_us"],
                        "frame gaps us",
                        motion["frame_gaps_us"],
                    )
                for k, v, t in events:
                    print(k, v, round(t - t0, 3))
                requests = [(v, t) for k, v, t in events if k == "prefetch"]
                assert requests[0][0] == ["file:hitmos_fm:strong", tracks[2]["ref"]], (
                    requests
                )
                assert requests[1][0] == [
                    "file:hitmoz:fast",
                    "file:hitmos_fm:strong",
                ], requests
                assert requests[1][1] - inserted < 1.2
                assert requests[2][0] == requests[0][0]
                for ref in requests[1][0]:
                    assert any(
                        k == "stream" and v == ref and t > requests[1][1]
                        for k, v, t in events
                    )
                print(
                    "PASS",
                    mode,
                    "prefetch refresh after insert",
                    round(requests[1][1] - inserted, 3),
                )
            finally:
                app.close()
    finally:
        display.close()


if __name__ == "__main__":
    if len(sys.argv) < 3 or sys.argv[2] not in ("wave", "album") or sys.argv[3:] not in ([], ["--disconnect"]):
        raise SystemExit("usage: verify_prefetch.py NEW_OUTPUT_DIR wave|album [--disconnect]")
    main(sys.argv[2], bool(sys.argv[3:]))
