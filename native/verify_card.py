"""Test the Now Playing panel on private Xvfb with an isolated fixture backend."""

import json
import sys
import time
from pathlib import Path

from fixture_backend import TRACKS
from verify_desktop import Instance, NativeDisplay, backend

# Rust DefaultHasher keys for nd:fixture-1 and artist-info:fixture artist.
TRACK_HASH = "3018ca38f113f04b"
ARTIST_HASH = "f9fcff77f2b39aca"


def main():
    TRACKS[0].update(
        cover_url="/fixture/cover.png?id=999",
        cover_small_url="/fixture/cover.png?id=17",
    )
    TRACKS[1].update(
        cover_url="/fixture/cover.png?id=998",
        cover_small_url="/fixture/cover.png?id=18",
        artist="Очень длинное тестовое имя исполнителя с большим числом слов",
    )
    out = Path(sys.argv[1]).resolve()
    out.mkdir()
    display = NativeDisplay(out)
    try:
        display.start()
        with backend() as (fixture, base):
            fixture.listen_stream = True

            loaded = []

            def image(q):
                k = q.get("id", [""])[0]
                loaded.append(k)
                return b"broken" if k == "999" else fixture.cover

            fixture.image = image
            app = Instance(out, 1, base)
            try:
                app.until(lambda s: s["page"] == "home" and not s["status"])
                app.rpc("motion", mode=0)
                app.resize(1520, 1030)
                folder = app.root / "downloads" / TRACK_HASH
                folder.mkdir(parents=True, exist_ok=True)
                (folder / "lyrics.lrc").write_text(
                    "[00:00.00]Тест\n[00:04.00]Длинная строка, которая должна быть показана на нескольких строках текста песни\n[00:08.00]Короткая строка\n"
                )
                app.rpc("preferences")
                app.rpc("fixture_select_settings", widget="settings-sections", index=7)
                app.until(lambda s: s.get("settings-sections") == 7)
                app.rpc(
                    "fixture_toggle_setting",
                    widget="pref-lyrics_live_in_player",
                    enabled=True,
                )
                app.rpc("history_back")
                app.until(lambda s: s["page"] == "home")
                app.rpc("navigate", page="likes")
                app.until(
                    lambda s: (
                        s["page"] == "likes" and s["items"] == 6 and not s["status"]
                    )
                )
                app.until(
                    lambda s: any((app.root / "collections").glob("*-likes.json"))
                )
                root = (
                    app.root
                    / "metadata"
                    / next((app.root / "collections").glob("*-likes.json")).name[:16]
                )
                root.mkdir(parents=True, exist_ok=True)
                file = root / ARTIST_HASH
                file.write_text(
                    json.dumps(
                        {
                            "text": "Fixture Artist — Тестовый исполнитель с подробным описанием, не помещающимся в одну строку.",
                            "stats": {"title": "Fixture", "url": "", "listeners": 253},
                            "image": "/fixture/cover.png?id=9021",
                        }
                    )
                )
                app.rpc("play", index=0)
                app.until(
                    lambda s: (
                        s["playing"]
                        and s["now_has_cover"]
                        and s["player_live_lyrics_visible"]
                    )
                )
                app.rpc("pause")
                app.rpc("panel_tab", tab="now")

                def rect(name):
                    return app.rpc(probe_widget=name)["widget_rect"]

                def layout(label):
                    time.sleep(0.55)
                    s = app.rpc()
                    r = [
                        rect(name)
                        for name in (
                            "now-lyric-preview",
                            "now-artist-card",
                            "now-artist-open",
                            "now-artist-about",
                        )
                    ]
                    print(
                        label,
                        s["width"],
                        s["height"],
                        s["now_cover_size"],
                        s["now_cover_width"],
                        s["now_lyrics"],
                        r,
                        loaded[-10:],
                    )
                    app.screenshot(label)
                    return (r[0], r[1], s["now_cover_width"])

                short = layout("short")
                assert "999" in loaded and "17" in loaded and "9021" in loaded
                assert (
                    rect("now-artist-description")
                    and app.rpc()["now_cover_size"] == 288
                )
                app.rpc("seek", position=4.3)
                long = layout("long")
                app.rpc("seek", position=8.3)
                again = layout("again")
                assert (
                    short[0][1] == long[0][1] == again[0][1]
                    and short[2] == long[2] == again[2]
                )
                assert short[1][3] > long[1][3] and short[1][3] == again[1][3]
                print("PASS geometry and cover fallback")
                for key in (None, "Return", "space"):
                    for name in ("now-artist-about", "now-artist-open"):
                        time.sleep(0.4)
                        s = app.rpc(
                            "fixture_focus" if key else "status",
                            widget=name,
                            probe_widget=name,
                        )
                        if key:
                            display.pointer(s, s["widget_rect"], 0, key_only=key)
                        else:
                            display.pointer(s, s["widget_rect"], 0, click_only=True)
                        s = app.until(
                            lambda s: s["reader_inline"] or s["page"] != "likes",
                            timeout=4,
                        )
                        print(name, key, s["page"], s["reader_inline"])
                        if name.endswith("about"):
                            assert (
                                s["reader_inline"]
                                and s["page"] == "likes"
                                and s["paused"]
                            )
                            display.pointer(s, [2, 2, 4, 4], 0, key_only="Escape")
                            app.until(lambda s: not s["reader_inline"])
                        else:
                            assert (
                                s["page"] == "/api/nd/artists/fixture-artist"
                                and not s["reader_inline"]
                                and s["paused"]
                            )
                            app.rpc("history_back")
                            app.until(
                                lambda s: s["page"] == "likes" and s["items"] == 6
                            )
                        print("PASS", name, key)
                app.rpc("resize_panel", side="right", dx=-56)
                layout("wider")
                assert app.rpc()["now_cover_size"] == 384
                app.rpc("play", index=1)
                app.until(lambda s: s["playing"] and s["now_has_cover"])
                layout("next")
                assert "998" in loaded
                app.rpc("resize_panel", side="right", dx=10000)
                app.resize(1060, 880)
                layout("narrow")
                assert app.rpc()["now_cover_size"] == 288
                assert rect("now-artist-open")[2] < rect("now-artist-card")[2]
                assert not rect("now-artist-description")
                print("PASS switch")
            finally:
                app.close()
    finally:
        display.close()


if __name__ == "__main__":
    main()
