"""Ordered Page and CollectionCache contract for the real GTK client."""

from fixture_backend import TRACKS

A = "/api/playlists/nav-a"
B = "/api/playlists/nav-b"
LIKES = "/api/nd/liked"
LONG = [dict(TRACKS[0], ref=f"nd:row-{i}", nd_song_id=f"row-{i}", title=f"Row {i:02}") for i in range(60)]
SHORT = TRACKS[1:4]
STEPS = [
    "initial",
    "cold.B",
    "cold.late",
    "error.B",
    "error.late",
    "warm.B",
    "warm.late",
    "anchor",
    "return",
    "aba.B",
    "aba.A2",
    "aba.late",
    "collection.B",
    "collection.late",
    "collection.return",
]


def refs(tracks):
    return [track["ref"] for track in tracks]


def exercise(app, fixture, events):
    def navigate(page, cached=False):
        app.rpc("navigate", page=page, cached=cached)

    def fence():
        receipt = app.rpc("navigation_fence")
        assert receipt["workers"] == receipt["expected"]

    def at_middle(state):
        return state["list_scroll"][0] > 500 and any(
            row["text"] == "Row 30" and row["width"] > 0 for row in state["track_titles"]
        )

    def ready(route, count):
        return app.until(
            lambda s: (
                s["page"] == route
                and s["items"] == count
                and not s["status"]
                and not s["page_loader_visible"]
                and (
                    count > 10
                    or (len(s["track_titles"]) == count and all(row["width"] > 0 for row in s["track_titles"]))
                )
            )
        )

    def snapshot(step, route=B, title="Second", tracks=SHORT):
        state = app.rpc()
        probe = app.rpc("navigation_probe")
        with fixture.lock:
            requests = [r for r in fixture.requests[start:] if r["path"] in (A, B, LIKES)]
        visible = {
            k: state[k]
            for k in (
                "page",
                "title",
                "subtitle",
                "status",
                "page_loader_visible",
                "queue_refs",
                "index",
                "canonical_ref",
                "paused",
            )
        }
        visible.update(
            rows=probe["rows"],
            selection=probe["selected"],
            loading=probe["loading"],
            scroll=state["list_scroll"][0],
            labels=[r["text"] for r in state["track_titles"] if r["width"] > 0],
        )
        events.append(
            dict(step=step, visible=visible, playlists=probe["playlists"], likes=probe["likes"], requests=requests)
        )
        assert state["page"] == route and state["title"] == title
        assert not state["status"] and not state["page_loader_visible"] and not probe["loading"]
        assert probe["rows"] == refs(tracks)
        if len(tracks) < 10:
            assert visible["labels"] == [t["title"] for t in tracks]
        assert state["queue_refs"] == queue
        return events[-1]

    def immediate(path, name, tracks):
        gate = fixture.hold_next(path, dict(name=name, tracks=tracks))
        gate.release.set()
        navigate(path)
        ready(path, len(tracks))
        assert gate.entered.is_set()

    def held(path, payload, status=200):
        gate = fixture.hold_next(path, payload, status)
        navigate("likes" if path == LIKES else path)
        assert gate.entered.wait(5)
        return gate

    def late(gate):
        gate.release.set()
        fence()

    app.until(lambda s: s["page"] == "home" and not s["status"])
    app.rpc("motion", mode=0)
    navigate("likes")
    ready("likes", len(TRACKS))
    fence()
    app.rpc("enqueue", index=2)
    queue = app.rpc()["queue_refs"]
    assert queue
    start = len(fixture.requests)
    snapshot("initial", "likes", "Любимые треки", TRACKS)

    for case in ("cold", "error", "warm", "aba"):
        if case == "aba":
            immediate(A, "First", LONG)
            app.until(lambda s: s["list_scroll"][1] > 2500)
            app.rpc("scroll_list", fraction=0.5)
            app.until(at_middle)
            app.rpc("navigation_probe", select=30)
            anchor = snapshot("anchor", A, "First", LONG)["visible"]
            assert anchor["selection"] == 30
            navigate(B, cached=True)
            ready(B, len(SHORT))
            navigate(A, cached=True)
            ready(A, len(LONG))
            app.until(at_middle)
            assert abs(app.rpc()["list_scroll"][0] - anchor["scroll"]) <= 1
            restored = snapshot("return", A, "First", LONG)["visible"]
            assert restored["selection"] is None

        gate = (
            held(A, {"detail": "Obsolete error"}, 503)
            if case == "error"
            else held(A, dict(name="Obsolete", tracks=TRACKS[:1]))
        )
        try:
            if case in ("warm", "aba"):
                navigate(B, cached=True)
                ready(B, len(SHORT))
            else:
                immediate(B, "Second", SHORT)
            current = snapshot(case + ".B")
            if case == "aba":
                immediate(A, "Latest", TRACKS[3:])
                current = snapshot("aba.A2", A, "Latest", TRACKS[3:])
        finally:
            late(gate)
        end = snapshot("aba.late", A, "Latest", TRACKS[3:]) if case == "aba" else snapshot(case + ".late")
        for key in ("visible", "likes", "playlists"):
            assert current[key] == end[key]

    gate = held(LIKES, {"songs": TRACKS[4:]})
    try:
        ready("likes", len(TRACKS))
        navigate(B, cached=True)
        ready(B, len(SHORT))
        before = snapshot("collection.B")
    finally:
        late(gate)
    after = snapshot("collection.late")
    assert before["visible"] == after["visible"]
    assert before["likes"] == refs(TRACKS) and after["likes"] == refs(TRACKS[4:])
    navigate("likes", cached=True)
    ready("likes", 2)
    fence()
    end = snapshot("collection.return", "likes", "Любимые треки", TRACKS[4:])
    assert [(r["path"], r["status"]) for r in end["requests"]] == [
        (B, 200),
        (A, 200),
        (B, 200),
        (A, 503),
        (A, 200),
        (A, 200),
        (A, 200),
        (A, 200),
        (LIKES, 200),
    ]
    assert [event["step"] for event in events] == STEPS
