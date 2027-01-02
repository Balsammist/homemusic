"""Keyboard and mouse regression tests on an isolated Xvfb display and fake Hub."""
import ctypes as c
import json
from pathlib import Path
import subprocess
import sys
import time

from verify_desktop import Instance, NativeDisplay, backend


class Keyboard:
    """Inject physical XKB keycodes without xdotool silently switching layouts."""

    def __init__(self):
        self.x = c.CDLL('libX11.so.6')
        self.xtest = c.CDLL('libXtst.so.6')
        self.x.XOpenDisplay.restype = c.c_void_p
        self.display = c.c_void_p(self.x.XOpenDisplay(None))
        assert self.display.value
        subprocess.run(['setxkbmap', '-layout', 'us,ru,gr'], check=True)

    def layout(self, index):
        assert self.x.XkbLockGroup(self.display, 0x100, index)
        self.x.XSync(self.display, 0)
        state = c.create_string_buffer(64)
        assert self.x.XkbGetState(self.display, 0x100, state) == 0
        assert state.raw[0] == index

    def press(self, *codes):
        for down, order in [(1, codes), (0, reversed(codes))]:
            for code in order:
                assert self.xtest.XTestFakeKeyEvent(self.display, code, down, 0)
        self.x.XSync(self.display, 0)
        time.sleep(.1)


CTRL, SHIFT, ALT, ESC, SPACE, LEFT, RIGHT = 37, 50, 64, 9, 65, 113, 114
Q, F, K, L, COMMA = 24, 41, 45, 46, 59


def focus(app):
    window = subprocess.check_output(['xdotool', 'search', '--onlyvisible', '--pid', str(app.app.pid)],
                                     text=True).splitlines()[0]
    subprocess.run(['xdotool', 'windowraise', window, 'windowfocus', window], check=True)


def click(app, display, widget=None, rect=None):
    state = app.rpc(probe_widget=widget)
    target = rect or state['widget_rect']
    assert target, widget
    display.pointer(state, target, 0, click_only=True)


def shortcuts(app, keyboard, display, index):
    press = keyboard.press
    keyboard.layout(index)
    focus(app)
    press(CTRL, K)
    app.until(lambda s: s['search_focused'])
    app.rpc('search', query='all')
    app.until(lambda s: app.rpc(probe_widget='search-suggestions')['widget_rect'])
    press(SPACE)
    assert ' ' in app.rpc()['search_query']
    app.rpc('search', query='all')
    press(ESC)
    state = app.rpc(probe_widget='search-suggestions')
    assert not state['widget_rect'] and not state['search_focused'] and state['search_query'] == 'all', (state['widget_rect'],state['search_focused'],state['search_query'])
    click(app, display, 'catalog-search')
    app.until(lambda s: s['search_focused'])
    app.rpc('search', query='a')
    press(ESC)
    state = app.rpc()
    assert not state['search_focused'] and state['search_query'] == 'a'
    press(CTRL, K)
    app.until(lambda s: s['search_focused'])
    click(app, display, rect=[3, 3, 2, 2])
    assert not app.rpc()['search_focused'] and app.rpc()['search_query'] == 'a'
    press(CTRL, K)
    app.until(lambda s: s['search_focused'])
    # Greek Ctrl+Q produces Ctrl+semicolon, which GTK reserves for its
    # emoji chooser inside editable text. Check Escape separately above.
    press(CTRL, Q)
    press(CTRL, SHIFT, Q)
    press(CTRL, COMMA)
    state = app.rpc()
    assert state['search_focused'] and state['page'] == 'home' and not state['playing']
    assert state['queue'] == 0 and state['panel_tab'] != 'queue'
    if index == 2:
        press(ESC)
    if app.rpc()['search_focused']:
        press(ESC)
    assert not app.rpc()['search_focused']
    print('PASS focus, Escape, typing, outside click', index)
    press(CTRL, COMMA)
    app.until(lambda s: s['page'] == 'settings')
    time.sleep(.4)
    press(ALT, LEFT)
    app.until(lambda s: s['page'] == 'home')
    time.sleep(.4)
    press(ALT, RIGHT)
    app.until(lambda s: s['page'] == 'settings')
    print('PASS settings, back, forward', index)
    app.rpc('navigate', page='likes')
    app.until(lambda s: s['page'] == 'likes' and s['items'] == 6)
    app.rpc('play', index=0)
    app.until(lambda s: s['playing'] and s['position'] > 1)
    press(SPACE)
    app.until(lambda s: s['paused'])
    press(CTRL, LEFT)
    app.until(lambda s: s['position'] < .5)
    press(SPACE)
    app.until(lambda s: not s['paused'])
    press(CTRL, RIGHT)
    app.until(lambda s: s['index'] == 1 and s['playing'])
    app.rpc('panel_tab', tab='now')
    press(CTRL, Q)
    app.until(lambda s: s['panel_tab'] == 'queue' and s['panel_width'] > 200)
    press(CTRL, L)
    app.until(lambda s: s['reader_inline'])
    app.rpc('fixture_click_settings', widget='reader-close')
    app.until(lambda s: not s['reader_inline'])
    print('PASS play/pause, restart, next, queue, details', index)
    press(CTRL, SHIFT, Q)
    assert app.app.wait(timeout=5) == 0
    print('PASS quit', index)


def editor(output, base, display, keyboard):
    app = Instance(output, 3, base)
    seed = app.root / 'settings.json'
    try:
        app.until(lambda s: s['page'] == 'home' and not s['status'])
        focus(app)
        keyboard.layout(1)
        app.rpc('preferences')
        app.rpc('fixture_select_settings', widget='settings-sections', index=4)
        app.until(lambda s: s.get('settings-sections') == 4)
        time.sleep(.6)
        def caption():
            return app.rpc(probe_widget='shortcut-search')['widget_button_label']
        original = caption()
        assert original
        for keys, conflict in [((ESC,), ''), ((), ''), ((CTRL, Q), 'очередь'), ((CTRL, SHIFT, Q), 'выход')]:
            click(app, display, 'shortcut-search')
            assert caption() != original, caption()
            if keys:
                keyboard.press(*keys)
            else:
                click(app, display, rect=[2, 2, 2, 2])
            assert caption() == original, caption()
            if conflict:
                assert conflict in app.rpc()['status'], app.rpc()['status']
        click(app, display, 'shortcut-search')
        keyboard.press(CTRL, F)
        assert caption() != original
        assert json.loads(seed.read_text())['shortcuts']['search'] == '<Control>f'
        keyboard.press(CTRL, F)
        app.until(lambda s: s['search_focused'])
        print('PASS cancel, conflicts and immediate save')
    finally:
        app.close()
    app = Instance(output, 4, base, settings_seed=seed)
    try:
        app.until(lambda s: s['page'] == 'home' and not s['status'])
        keyboard.layout(2)
        focus(app)
        keyboard.press(CTRL, F)
        app.until(lambda s: s['search_focused'])
        keyboard.press(ESC)
        app.rpc('preferences')
        app.rpc('fixture_select_settings', widget='settings-sections', index=4)
        app.until(lambda s: s.get('settings-sections') == 4)
        app.rpc('fixture_click_settings', widget='settings-reset')
        time.sleep(.4)
        assert 'shortcuts' not in json.loads((app.root / 'settings.json').read_text())
        keyboard.press(CTRL, K)
        app.until(lambda s: s['search_focused'])
        print('PASS restored binding after restart and reset')
        app.rpc('search', query='all')
        time.sleep(.9)
        x, y, w, h = app.rpc(probe_widget='search-suggestions')['widget_rect']
        assert h > 100
        click(app, display, rect=[x+w/2, y+30, 2, 2])
        state = app.until(lambda s: not s['search_focused'] and (s['playing'] or s['page'] != 'settings'))
        assert state['search_query'] == 'all'
        print('PASS suggestion click', state['page'], state['playing'])
    finally:
        app.close()


def main(output):
    output.mkdir()
    display = NativeDisplay(output)
    try:
        display.start()
        keyboard = Keyboard()
        with backend() as (_, base):
            editor(output, base, display, keyboard)
            for index in range(3):
                app = Instance(output, index, base)
                try:
                    app.until(lambda s: s['page'] == 'home' and not s['status'])
                    shortcuts(app, keyboard, display, index)
                finally:
                    app.close()
    finally:
        display.close()


if __name__ == '__main__':
    main(Path(sys.argv[1]).resolve())
