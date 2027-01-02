"""One private Linux/X11 sample block. Timings include test IPC, never physical audio."""

import json
import os
import time
from pathlib import Path

from fixture_backend import TRACKS, Fixture, backend
from navigation_case import LONG, A, B
from verify_desktop import Instance, NativeDisplay


class Library(Fixture):
    def response(self, method, path, body, query):
        if path in (A, B):
            return 200, dict(name=path[-1], tracks=LONG if path == A else TRACKS)
        return super().response(method, path, body, query)


def memory(pid):
    return {
        line.split(":")[0] + "_KiB": int(line.split()[1])
        for line in Path(f"/proc/{pid}/smaps_rollup").read_text().splitlines()
        if line.startswith(("Rss:", "Pss:"))
    }


def idle(pid):
    def counters():
        usage = Path(f"/proc/{pid}/stat").read_text().rsplit(")", 1)[1].split()
        switches = {}
        for task in Path(f"/proc/{pid}/task").iterdir():
            try:
                lines = (task / "status").read_text().splitlines()
            except (FileNotFoundError, ProcessLookupError):
                continue
            switches[task.name] = sum(int(line.split()[1]) for line in lines if "ctxt_switches:" in line)
        return (int(usage[11]) + int(usage[12])) / os.sysconf("SC_CLK_TCK"), switches

    cpu, switches = counters()
    time.sleep(1)
    new_cpu, new_switches = counters()
    # A terminated thread disappears from /proc. Only compare surviving threads.
    delta = sum(new_switches[t] - switches[t] for t in switches.keys() & new_switches.keys())
    return dict(cpu_ms=round((new_cpu - cpu) * 1000), context_switches=delta, **memory(pid))


def elapsed(start):
    return round(1000 * (time.perf_counter() - start), 3)


def measure(app, start, repeats):
    app.until(lambda s: s["window_visible"])
    window = elapsed(start)
    app.until(lambda s: s["page"] == "home" and not s["status"])
    first = elapsed(start)
    app.rpc("motion", mode=0)
    result = dict(window_ms=window, home_ms=first, idle=idle(app.app.pid), samples=[])

    def show(page, count, cached):
        start = time.perf_counter()
        state = app.rpc("navigate", page=page, cached=cached)
        while state["items"] != count or state["status"] or state["page_loader_visible"]:
            if elapsed(start) > 5000:
                raise TimeoutError(page)
            time.sleep(0.005)
            state = app.rpc()
        assert state["page"] == page
        return elapsed(start)

    def audio(action, predicate, **kwargs):
        start = time.perf_counter()
        app.rpc(action, timing_only=True, **kwargs)
        app.until(predicate, timing_only=True)
        return elapsed(start)

    for i in range(repeats):
        sample = {}
        for cache in ("cold", "warm"):
            show(B, len(TRACKS), True)
            sample[cache + "_ms"] = show(A, len(LONG), cache == "warm")
        show(B, len(TRACKS), True)
        index = i % len(TRACKS)
        sample["switch_ms"] = audio(
            "play",
            lambda s, index=index: (
                s["playing"] and s["canonical_ref"] == TRACKS[index]["ref"] and 0 < s["position"] < 3
            ),
            index=index,
        )
        sample["seek_ms"] = audio("seek", lambda s: 8 <= s["position"] < 12, position=9)
        result["samples"].append(dict(**sample, **memory(app.app.pid)))
    app.rpc("clear_fixture_playback")
    result["stopped"] = idle(app.app.pid)
    return result


if __name__ == "__main__":
    import sys

    output = Path(os.environ["HOMEMUSIC_ROOT"]) / "evidence"
    display = NativeDisplay(output)
    try:
        display.start()
        with backend(Library()) as (fixture, base):
            start = time.perf_counter()
            app = Instance(output, 1, base)
            try:
                print(json.dumps(measure(app, start, int(sys.argv[1]))))
            finally:
                app.close()
    finally:
        display.close()
