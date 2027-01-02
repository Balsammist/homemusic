"""Owned GTK instances against an in-memory fixture, with bounded IPC waits."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import socket
import select
import subprocess
import sys
import time
import traceback

from fixture_backend import backend, ColdStartFixture, PERSONAL_GROUPS, TRACKS

ROOT = Path(__file__).resolve().parent.parent


def fingerprint(path):
    return hashlib.sha256(path.read_bytes()).hexdigest() if path.exists() else None


def track_indicator(state, name):
    return [c['rect'] for c in state['ux']['controls'] if c['name'] == f'track-row-{name}']


class VirtualDisplay:
    """Private Broadway compositor and headless viewer; all sockets/profiles on /d."""
    def __init__(self, output):
        self.output = output
        self.processes = []
        self.logs = []
        self.pointer_serial = 0

    def start(self):
        runtime = self.output/'runtime'
        runtime.mkdir(mode=0o700)
        os.environ.update(XDG_RUNTIME_DIR=str(runtime), GDK_BACKEND='broadway', BROADWAY_DISPLAY=':7', GSK_RENDERER='broadway')
        with socket.socket() as reservation:
            reservation.bind(('127.0.0.1', 0))
            port = reservation.getsockname()[1]
        log = (self.output/'broadway.log').open('w')
        self.logs.append(log)
        daemon = subprocess.Popen(['gtk4-broadwayd', '-a', '127.0.0.1', '-p', str(port), ':7'],
                                  stdout=log, stderr=subprocess.STDOUT)
        self.processes.append(daemon)
        deadline = time.monotonic()+5
        while not list(runtime.glob('broadway*.socket')):
            if daemon.poll() is not None or time.monotonic() >= deadline:
                raise RuntimeError('Private Broadway display failed to start')
            time.sleep(.1)
        ready = self.output/'viewer-ready'
        viewer_code = """
import sys, select, json
from pathlib import Path
from playwright.sync_api import sync_playwright
with sync_playwright() as p:
    context = p.chromium.launch_persistent_context(sys.argv[2], executable_path='/usr/bin/chromium',
        headless=True, viewport={'width':2048,'height':1200},
        proxy={'server':'http://127.0.0.1:2080','bypass':'127.0.0.1,localhost'},
        args=['--disable-background-networking','--disable-component-update','--disable-sync'])
    page = context.new_page()
    page.on('console', lambda message: print(message.text, flush=True))
    page.on('pageerror', lambda error: print(error.stack, flush=True))
    page.goto(sys.argv[1], wait_until='networkidle', timeout=10000)
    Path(sys.argv[3]).write_text('ready')
    while True:
        if not select.select([sys.stdin], [], [], 0)[0]:
            page.wait_for_timeout(50)
            continue
        line = sys.stdin.readline()
        if not line.strip():
            break
        command = json.loads(line)
        try:
            origin = page.evaluate('''size => {
                for (const el of document.querySelectorAll('body *')) {
                    const r = el.getBoundingClientRect();
                    if (Math.abs(r.width-size[0])<2 && Math.abs(r.height-size[1])<2)
                        return {x:r.x,y:r.y,id:el.id,tag:el.tagName};
                }
                throw new Error('Owned Broadway surface geometry not found');
            }''', command['size'])
            x,y = origin['x']+command['x'], origin['y']+command['y']
            page.mouse.move(x,y)
            if command.get('key_only'):
                page.keyboard.press(command['key_only'])
                Path(command['reply']).write_text(json.dumps({'ok':True}))
                continue
            if command.get('click_only'):
                page.mouse.click(x, y, button=command['button'])
                Path(command['reply']).write_text(json.dumps({'ok':True}))
                continue
            if command.get('hover_only'):
                page.wait_for_timeout(250)
                page.screenshot(path=str(Path(command['reply']).with_suffix('.png')))
                Path(command['reply']).write_text(json.dumps({'ok':True}))
                continue
            page.mouse.down(button=command.get("button","left"))
            if command.get('release_before_move'): page.mouse.up(button=command.get("button","left"))
            if command.get('frames'):
                for step in range(1,9):
                    page.mouse.move(x+command['dx']*step/8,y+command.get('dy',0)*step/8)
                    if command.get('escape_during') and step==5: page.keyboard.press('Escape')
                    page.wait_for_timeout(35)
                    page.screenshot(path=str(Path(command['reply']).with_suffix(f'.frame-{step}.png')))
            else:
                page.mouse.move(x+command['dx'],y+command.get('dy',0),steps=12)
            page.wait_for_timeout(command.get('hold_ms', 0))
            if command.get("dy",0): page.screenshot(path=str(Path(command["reply"]).with_suffix(".drag.png")))
            if not command.get('release_before_move'): page.mouse.up(button=command.get("button","left"))
            page.screenshot(path=str(Path(command['reply']).with_suffix('.png')))
            if command.get('frames'):
                for step in range(1,5):
                    page.wait_for_timeout(45)
                    page.screenshot(path=str(Path(command['reply']).with_suffix(f'.after-{step}.png')))
            if command.get('escape_after'): page.keyboard.press('Escape')
            hit = page.evaluate('point => { const el = document.elementFromPoint(point[0], point[1]); return el ? {tag:el.tagName,id:el.id,cls:el.className} : null; }', [x,y])
            answer = {'ok': True, 'origin':origin, 'hit':hit, 'position':[x,y]}
        except Exception as error:
            answer = {'error': str(error)}
        Path(command['reply']).write_text(json.dumps(answer))
    context.close()
"""
        log = (self.output/'viewer.log').open('w')
        self.logs.append(log)
        viewer = subprocess.Popen([os.environ.get('HOMEMUSIC_VERIFY_PYTHON') or sys.executable, '-B', '-c', viewer_code,
                                   f'http://127.0.0.1:{port}', str(self.output/'browser-profile'), str(ready)],
                                  stdin=subprocess.PIPE, stdout=log, stderr=subprocess.STDOUT)
        self.processes.append(viewer)
        deadline = time.monotonic()+30
        while not ready.exists():
            if viewer.poll() is not None or time.monotonic() >= deadline:
                raise RuntimeError('Private Broadway viewer failed to start')
            time.sleep(.1)

    def drag(self, state, side, dx):
        rect = state['resize_handles'][0 if side == 'left' else 1]
        assert rect and rect[2] >= 6, rect
        self.pointer(state, rect, dx)

    def click_panel(self, state):
        self.pointer(state, state['panel_button_rect'], 0)

    def pointer(self, state, rect, dx, hold_ms=0, dy=0, button="left", escape_after=False, release_before_move=False, key_only=None, hover_only=False, frames=False, escape_during=False, click_only=False):
        self.pointer_serial += 1
        reply = self.output/f'pointer-{self.pointer_serial}.json'
        command = dict(size=[state['width'], state['height']], x=rect[0]+rect[2]/2,
                       y=rect[1]+rect[3]/2, dx=dx, dy=dy, hold_ms=hold_ms, button=button, escape_after=escape_after, release_before_move=release_before_move, key_only=key_only, hover_only=hover_only, frames=frames, escape_during=escape_during, click_only=click_only, reply=str(reply))
        viewer = self.processes[-1]
        viewer.stdin.write((json.dumps(command)+'\n').encode())
        viewer.stdin.flush()
        deadline = time.monotonic()+12
        while not reply.exists():
            if time.monotonic() >= deadline:
                raise RuntimeError('Owned pointer drag timed out')
            time.sleep(.05)
        answer = json.loads(reply.read_text())
        assert answer.get('ok'), answer

    def close(self):
        for process in reversed(self.processes):
            if process.poll() is None:
                if process.stdin:
                    try:
                        process.stdin.write(b'\n')
                        process.stdin.flush()
                    except BrokenPipeError:
                        pass
                else:
                    process.terminate()
                try:
                    process.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    process.kill()
                    process.wait(timeout=3)
            if process.stdin:
                process.stdin.close()
        for log in self.logs:
            log.close()


class NativeDisplay(VirtualDisplay):
    """Use a private X server for the same pointer suite when Broadway is unstable."""

    def start(self):
        runtime = self.output / 'runtime'
        runtime.mkdir(mode=0o700)
        display = next(n for n in range(90, 110) if not Path(f'/tmp/.X11-unix/X{n}').exists())
        log = (self.output / 'xvfb.log').open('w')
        self.logs.append(log)
        server = subprocess.Popen(
            [os.environ['HOMEMUSIC_VERIFY_XVFB'], f':{display}', '-displayfd', '1',
             '-nolisten', 'tcp', '-screen', '0', '2048x1200x24'],
            stdout=subprocess.PIPE, stderr=log, text=True,
        )
        self.processes.append(server)
        if not select.select([server.stdout], [], [], 10)[0] or server.stdout.readline().strip() != str(display):
            raise RuntimeError('Owned X11 server did not start on the requested display')
        os.environ.update(DISPLAY=f':{display}', GDK_BACKEND='x11', GSK_RENDERER='cairo',
                          GDK_SCALE='1', XDG_RUNTIME_DIR=str(runtime))
        if not os.environ.get('HOMEMUSIC_VERIFY_PRIVATE_BUS'):
            os.environ.pop('DBUS_SESSION_BUS_ADDRESS', None)

    def wheel(self, state, rect, down):
        window = subprocess.check_output(
            ['xdotool', 'search', '--onlyvisible', '--pid', str(state['_pid'])], text=True, timeout=5
        ).splitlines()[0]
        x, y, w, h = rect
        subprocess.run(
            ['xdotool', 'mousemove', '--window', window, str(round(x+w/2)), str(round(y+h/2)),
             'click', '5' if down else '4'], check=True, timeout=5
        )

    def move_pointer(self, state, x, y):
        window = subprocess.check_output(
            ['xdotool', 'search', '--onlyvisible', '--pid', str(state['_pid'])], text=True, timeout=5
        ).splitlines()[0]
        subprocess.run(
            ['xdotool', 'mousemove', '--window', window, str(round(x)), str(round(y))],
            check=True, timeout=5
        )

    def start_hold(self, state, x, y):
        self.move_pointer(state, x, y)
        subprocess.run(['xdotool', 'sleep', '0.16', 'mousedown', '1'], check=True, timeout=5)

    def end_hold(self):
        subprocess.run(['xdotool', 'mouseup', '1'], check=True, timeout=5)

    def pointer(self, state, rect, dx, hold_ms=0, dy=0, button="left", escape_after=False,
                release_before_move=False, key_only=None, hover_only=False, frames=False,
                escape_during=False, click_only=False):
        self.pointer_serial += 1
        button = {'left': 1, 'middle': 2, 'right': 3}[button]

        def run(*args):
            return subprocess.check_output(['xdotool', *map(str, args)], text=True, timeout=5)

        def capture(suffix=''):
            path = self.output / f'pointer-{self.pointer_serial}{suffix}.png'
            subprocess.run(['import', '-window', 'root', str(path)], check=True, timeout=8)

        window = run('search', '--onlyvisible', '--pid', state['_pid']).splitlines()[0]
        if run('getwindowfocus').strip() != window:
            run('windowraise', window, 'windowfocus', window)
        x, y, w, h = rect
        x, y = x + w / 2, y + h / 2

        def move(fraction):
            run('mousemove', '--window', window, round(x + fraction * dx), round(y + fraction * dy))

        move(0)
        if key_only:
            run('key', key_only)
            return
        if click_only:
            run('click', button)
            return
        if hover_only:
            time.sleep(.25)
            capture()
            return
        run('mousedown', button)
        try:
            if release_before_move:
                run('mouseup', button)
            for step in range(1, 9):
                move(step / 8)
                time.sleep(.035 if frames else .01)
                if escape_during and step == 5:
                    run('key', 'Escape')
                if frames:
                    capture(f'.frame-{step}')
            time.sleep(hold_ms / 1000)
            if dy:
                capture('.drag')
        finally:
            run('mouseup', button)
        capture()
        if frames:
            for step in range(1, 5):
                time.sleep(.045)
                capture(f'.after-{step}')
        if escape_after:
            run('key', 'Escape')

    def close(self):
        super().close()
        for process in self.processes:
            if process.stdout:
                process.stdout.close()


class OwnedWaylandDisplay(VirtualDisplay):
    """Connect only to an owned compositor already started by the benchmark."""

    def start(self):
        socket_path = Path(os.environ['HOMEMUSIC_VERIFY_WAYLAND_SOCKET']).resolve()
        if not socket_path.is_relative_to(self.output.parent) or not socket_path.is_socket():
            raise RuntimeError('Expected an owned Wayland socket alongside benchmark output')
        os.environ.update(XDG_RUNTIME_DIR=str(socket_path.parent), WAYLAND_DISPLAY=socket_path.name,
                          GDK_BACKEND='wayland',
                          GSK_RENDERER=os.environ.get('HOMEMUSIC_VERIFY_RENDERER', 'cairo'),
                          GDK_SCALE='1')
        os.environ.pop('DISPLAY', None)


def test_display(output):
    if os.environ.get('HOMEMUSIC_VERIFY_WAYLAND_SOCKET'):
        return OwnedWaylandDisplay(output)
    if os.environ.get('HOMEMUSIC_VERIFY_XVFB'):
        return NativeDisplay(output)
    return VirtualDisplay(output)


class Instance:
    def __init__(self, output, number, base, settings_seed=None, *, args=()):
        self.root = output/f'instance-{number}'  # Native must create this fresh directory.
        self.socket = self.root/'control.sock'
        self.log = (output/f'instance-{number}.log').open('w')
        env = dict(os.environ, HOMEMUSIC_TEST='1', HOMEMUSIC_TEST_ROOT=str(self.root),
                   HOMEMUSIC_TEST_API=base, HOMEMUSIC_THEME=str(output/'theme.json'), GSK_RENDERER=os.environ.get('GSK_RENDERER', 'cairo'))
        if env['GSK_RENDERER'] == 'cairo':
            # Match native/run.sh when launching the release binary directly.
            env['GDK_DISABLE'] = ','.join(filter(None, (env.get('GDK_DISABLE'), 'gl,egl,glx,vulkan')))
        if settings_seed: env['HOMEMUSIC_TEST_SEED_SETTINGS'] = str(settings_seed)
        self.app = subprocess.Popen([os.environ.get('HOMEMUSIC_VERIFY_BINARY',str(ROOT/'native/target/debug/homemusic-native')), *args],
                                    env=env, stdout=self.log, stderr=subprocess.STDOUT)

    def rpc(self, action='status', **kwargs):
        with socket.socket(socket.AF_UNIX) as conn:
            conn.settimeout(3)
            conn.connect(str(self.socket))
            conn.sendall((json.dumps(dict(action=action, **kwargs))+'\n').encode())
            with conn.makefile('rb') as stream:
                data = stream.readline(2*1024*1024)
            if not data:
                raise RuntimeError('IPC closed')
            state = json.loads(data)
            state['_pid'] = self.app.pid
            return state

    def until(self, predicate, timeout=15, *, timing_only=False):
        deadline = time.monotonic()+timeout
        last = None
        while time.monotonic() < deadline:
            if self.app.poll() is not None:
                raise RuntimeError(f'Owned GUI exited with {self.app.returncode}')
            try:
                last = self.rpc(timing_only=timing_only)
                if predicate(last):
                    return last
            except (OSError, ValueError):
                pass
            time.sleep(.015 if timing_only else .1)
        raise AssertionError(f'IPC condition timed out; last state: {last}')

    def resize(self, width, height=820):
        # GTK can clamp the first allocation to the old three-column minimum.
        # Keep resizing while responsive revealers settle, like a continuous drag.
        deadline = time.monotonic()+6
        attempt = 0
        while time.monotonic() < deadline:
            self.rpc('size', width=width+(attempt % 2), height=height)
            time.sleep(.25)
            state = self.rpc()
            if state['width'] == width and state['height'] == height:
                return
            attempt += 1
        raise AssertionError(f'Owned GTK resize did not settle at {width}: {state["width"]}')

    def assert_paused_stable(self):
        self.until(lambda s: s['paused'])
        time.sleep(.2)
        position = self.rpc()['position']
        deadline = time.monotonic()+.8
        while time.monotonic() < deadline:
            state = self.rpc()
            assert state['paused'] and abs(state['position']-position) < .15, state
            time.sleep(.1)

    def screenshot(self, name):
        time.sleep(.25)  # Allow GTK to paint after the asserted state transition.
        result = self.rpc('screenshot', name=name)['screenshot']
        for _ in range(4):
            if result.get('error') != 'Window has no rendered content':
                break
            time.sleep(.25)
            result = self.rpc('screenshot', name=name)['screenshot']
        if 'error' in result:
            raise AssertionError(result['error'])
        path = Path(result['path'])
        assert path.parent == self.root and path.read_bytes().startswith(b'\x89PNG\r\n\x1a\n')
        return str(path)

    def close(self):
        try:
            if self.app.poll() is None:
                try:
                    self.rpc('quit')
                except (OSError, ValueError, RuntimeError):
                    pass
                try:
                    self.app.wait(timeout=4)
                except subprocess.TimeoutExpired:
                    self.app.terminate()
                    try:
                        self.app.wait(timeout=3)
                    except subprocess.TimeoutExpired:
                        self.app.kill()
                        self.app.wait(timeout=3)
        finally:
            self.log.close()


def check_lyrics_provider_order(app):
    def prefs():
        return json.loads((app.root / 'settings.json').read_text())

    def move(key, direction):
        app.rpc('fixture_click_settings', widget=f'pref-lyrics_{key}-{direction}')

    app.rpc('fixture_toggle_setting', widget='pref-lyrics_kugou', enabled=False)
    move('lrcred', 'up')
    move('lrcred', 'up')
    move('unison', 'down')
    move('unison', 'up')
    move('kugou', 'down')
    expected = ['lyrics_lrcred', 'lyrics_lrclib', 'lyrics_simpmusic',
                'lyrics_kugou', 'lyrics_unison', 'lyrics_betterlyrics']
    assert prefs()['lyrics_provider_order'] == expected
    assert not prefs()['lyrics_kugou']
    app.rpc('fixture_toggle_setting', widget='pref-lyrics_kugou', enabled=True)
    assert prefs()['lyrics_kugou'] and prefs()['lyrics_provider_order'] == expected


def check_timeline_input(app, display):
    app.rpc('pause')
    app.rpc('seek', position=15.)
    start = app.until(lambda s: s['paused'] and abs(s['position'] - 15.) < .05)
    rect = start['timeline_rect']
    for down in (True, False):
        display.wheel(start, rect, down)
        time.sleep(.15)
        assert abs(app.rpc()['position'] - 15.) < .05, 'wheel moved timeline'
    display.pointer(start, rect, 0, click_only=True)
    middle = app.until(lambda s: abs(s['position'] - s['duration'] / 2) < .6)
    subprocess.run(['xdotool', 'key', 'Right'], check=True, timeout=5)
    app.until(lambda s: s['position'] > middle['position'] + .8)
    subprocess.run(['xdotool', 'key', 'Left'], check=True, timeout=5)
    app.until(lambda s: abs(s['position'] - middle['position']) < .1)
    display.pointer(start, rect, round(rect[2] * .2), hold_ms=120)
    app.until(lambda s: .64 < s['position'] / s['duration'] < .76)


def check_wavy_pointer_seek(app, display, playing):
    x, y, w, h = playing['timeline_rect']
    center_y = y + h / 2
    app.rpc('seek', position=.42 * playing['duration'])
    start = app.until(lambda s: abs(s['timeline_fraction'] - .42) < .02)

    def sample_until(condition):
        end = time.monotonic() + 2.
        while True:
            state = app.rpc()
            assert state['bars']['wave_level'] == 1., state
            if condition(state):
                return state
            assert time.monotonic() < end, (state['timeline_fraction'], state['position'], state['bars'])
            time.sleep(.01)

    def click_at(fraction):
        display.move_pointer(start, x + w * fraction, center_y)
        subprocess.run(['xdotool', 'click', '--delay', '0', '1'], check=True, timeout=5)

    click_at(.77)
    forward = sample_until(lambda s: .46 < s['timeline_fraction'] < .76)
    click_at(.19)
    backward = sample_until(lambda s: .24 < s['timeline_fraction'] < .46)
    assert forward['bars']['phase'] != backward['bars']['phase'], backward
    sample_until(lambda s: abs(s['timeline_fraction'] - .19) < .02
                 and abs(s['position'] / s['duration'] - .19) < .02)

    display.start_hold(start, x + .42 * w, center_y)
    try:
        held = sample_until(lambda s: abs(s['timeline_fraction'] - .42) < .02)
        for fraction in (.74, .06, .33):
            display.move_pointer(start, x + fraction * w, center_y)
            moved = sample_until(lambda s: abs(s['timeline_fraction'] - fraction) < .02)
            assert moved['bars']['phase'] != held['bars']['phase'], moved
            held = moved
    finally:
        display.end_hold()
    sample_until(lambda s: s['bars']['handle_width'] == 4.
                 and abs(s['timeline_fraction'] - .33) < .02
                 and abs(s['position'] / s['duration'] - .33) < .02)


def status_insets(state):
    x, y, _, height = state['progress-status']
    if state['sidebar_open']:
        sidebar_x, _, sidebar_width, _ = state['ux']['sidebar']
        left_edge = sidebar_x + sidebar_width
    else:
        left_edge = 0
    left = x - left_edge
    bottom = state['height'] - state['chrome']['bottom'] - (y + height)
    return left, bottom


def check_status_insets(state):
    left, bottom = status_insets(state)
    assert abs(left - 24) <= 1 and abs(bottom - 20) <= 1, (left, bottom)


def check_cold_start(output, display, captures):
    def widget(app, name):
        rect = app.rpc(probe_widget=name)['widget_rect']
        return rect if rect and rect[2] > 0 and rect[3] > 0 else None

    def click(app, name):
        app.until(lambda _: widget(app, name))
        state = app.rpc(probe_widget=name)
        display.pointer(state, state['widget_rect'], 0)

    def type_keys(app, *keys):
        state = app.rpc(probe_widget='taste-search')
        for key in keys:
            display.pointer(state, state['widget_rect'], 0, key_only=key)

    with backend(ColdStartFixture()) as (fixture, base):
        fixture.fail('/api/taste/onboarding', True)
        app = Instance(output, 'cold-start', base)
        try:
            app.until(lambda s: s['page'] == 'home' and s['status'] == '')
            app.resize(960)
            app.until(lambda _: widget(app, 'taste-picker') and not widget(app, 'home-wave'))
            app.until(lambda _: widget(app, 'taste-retry'))
            fixture.fail('/api/taste/onboarding', False)
            click(app, 'taste-retry')
            app.until(lambda _: widget(app, 'taste-artist-dz:3'))
            captures.append(app.screenshot('cold-start-artist-picker'))
            for i in (1, 2):
                click(app, f'taste-artist-dz:{i}')
            click(app, 'taste-submit')
            assert not any(r['path'] == '/api/taste/artists' for r in fixture.requests)

            click(app, 'taste-search')
            space = 'space' if isinstance(display, NativeDisplay) else 'Space'
            type_keys(app, 'A', 'r', 't', 'i', 's', 't', space, '3')
            app.until(lambda _: (widget(app, 'taste-artist-dz:3')
                                 and not widget(app, 'taste-artist-dz:4')))
            assert any(r['query'].get('q') == ['Artist 3'] for r in fixture.requests)
            assert widget(app, 'taste-picked-dz:1') and widget(app, 'taste-picked-dz:2')
            click(app, 'taste-artist-dz:3')
            app.until(lambda _: widget(app, 'taste-picked-dz:3'))
            for selected in (False, True):
                state = app.rpc(probe_widget='taste-artist-dz:3')
                display.pointer(state, state['widget_rect'], 0, key_only=space)
                app.until(lambda _: bool(widget(app, 'taste-picked-dz:3')) == selected)
            click(app, 'taste-search')
            if isinstance(display, NativeDisplay):
                type_keys(app, 'ctrl+a', 'BackSpace')
            else:
                type_keys(app, 'Control+a', 'Backspace')
            app.until(lambda _: widget(app, 'taste-artist-dz:6'))
            for i in (4, 5, 6):
                click(app, f'taste-artist-dz:{i}')
            assert not widget(app, 'taste-picked-dz:6')
            click(app, 'taste-picked-dz:2')
            click(app, 'taste-artist-dz:6')

            app.rpc('search', query='all')
            app.until(lambda s: s['page'] == 'search:all' and s['items'] > 0 and s['status'] == '')
            app.rpc('play', index=0)
            app.until(lambda s: s['position'] > 0.)
            app.rpc('navigate', page='home')
            app.until(lambda s: s['page'] == 'home' and s['status'] == '' and widget(app, 'taste-picked-dz:6'))
            captures.append(app.screenshot('cold-start-selected-artists-with-player'))
            fixture.fail('/api/taste/artists', True)
            click(app, 'taste-submit')
            app.until(lambda _: any(r['path'] == '/api/taste/artists' and r['status'] == 503
                                    for r in fixture.requests))
            assert widget(app, 'taste-picked-dz:6')
            fixture.fail('/api/taste/artists', False)
            click(app, 'taste-submit')
            state = app.until(lambda s: 'Исполнители сохранены' in s['status'] and s['progress-status'])
            assert fixture.picked == ['dz:1', 'dz:3', 'dz:4', 'dz:5', 'dz:6']
            assert not widget(app, 'taste-picker') and widget(app, 'home-wave')
            assert state['position'] > 0.
            check_status_insets(state)
            x, y, _, height = state['progress-status']
            assert y + height < state['player-like'][1] and abs(x - state['player-like'][0]) < 110
            captures.append(app.screenshot('status-above-player'))
            app.rpc('library_toggle')
            collapsed = app.until(lambda s: s['sidebar_width'] <= 1 and s['progress-status'])
            check_status_insets(collapsed)
            app.rpc('library_toggle')
            app.until(lambda s: s['sidebar_open'] and s['sidebar_width'] >= 256)
            click(app, 'home-wave-play')
            app.until(lambda s: s['page'] == 'home' and s['wave_id'] and s['playing'])
        finally:
            app.close()

    with backend(ColdStartFixture(report_onboarding=False)) as (fixture, base):
        app = Instance(output, 'cold-wave', base)
        try:
            app.until(lambda s: s['page'] == 'home' and widget(app, 'home-wave-play'))
            app.resize(960)
            click(app, 'home-wave-play')
            app.until(lambda s: s['page'] == 'home' and s['status'] == '' and widget(app, 'taste-artist-dz:1'))
            assert any(r['path'] == '/api/wave/start' and r['status'] == 409 for r in fixture.requests)
        finally:
            app.close()


def check_container_frames(app, captures, name, *, shared_artwork=False):
    deadline = time.monotonic() + 2
    frames = 0
    captured = False
    artwork_seen = False
    while time.monotonic() < deadline:
        state = app.rpc()
        motion = state['navigation_motion']
        if frames and motion['progress'] is None:
            break
        if shared_artwork and state['shared_artwork_progress'] is not None:
            assert state['shared_artwork_clip'] == state['page_stage_rect']
            assert motion['origin'][0] >= state['page_stage_rect'][2]
            artwork_seen = True
        if motion['progress'] is not None and motion['container']:
            x, y, width, height = motion['container']
            _, _, pane_width, pane_height = state['page_stage_rect']
            assert x >= 0 and y >= 0 and x + width <= pane_width + 1 and y + height <= pane_height + 1, (
                motion, state['page_stage_rect'])
            frames += 1
            if name and not captured and motion['progress'] >= .18:
                screenshot = app.rpc('screenshot', name=name)['screenshot']
                if 'path' in screenshot:
                    captures.append(screenshot['path'])
                    captured = True
        time.sleep(.012)
    assert frames and motion['progress'] is None, motion
    assert not shared_artwork or artwork_seen
    return motion['first_paint_us']


def check_navigation_motion(app, captures):
    previous_mode = app.rpc()['motion_mode']
    app.rpc('motion', mode=2)
    app.until(lambda s: s['navigation_motion']['progress'] is None)
    state = app.rpc('fixture_click_settings', widget='sidebar-mix')
    assert state['navigation_motion']['origin'][0] < 0
    ordinary_paint = check_container_frames(app, captures, 'sidebar-transition-frame')

    state = app.rpc('fixture_click_settings', widget='settings-button')
    _, y, _, height = state['navigation_motion']['origin']
    assert y + height <= 0 and state['page'] == 'settings' and state['settings_button_tonal']
    check_container_frames(app, captures, 'settings-transition-frame')
    state = app.rpc('fixture_click_settings', widget='settings-button')
    assert state['page'] == 'mix' and not state['settings_button_tonal']
    assert state['navigation_motion']['duration_ms'] == 280
    check_container_frames(app, captures, None)

    state = app.rpc('fixture_click_settings', widget='home-button')
    assert state['page'] == 'home' and state['navigation_motion']['duration_ms'] == 280
    home_paint = check_container_frames(app, captures, 'home-transition-frame')
    assert home_paint <= max(60_000, ordinary_paint + 35_000), (ordinary_paint, home_paint)

    # Undo the Home navigation, then return to the original page through history.
    app.rpc('history_back')
    check_container_frames(app, captures, None)
    state = app.rpc('history_back')
    assert state['page'] == 'home' and state['navigation_motion']['origin'][0] < 0
    check_container_frames(app, captures, None)
    captures.append(app.screenshot('sidebar-transition-settled'))
    app.rpc('motion', mode=previous_mode)
    return {'ordinary': ordinary_paint, 'home': home_paint}


def check_dismissal_frames(app):
    route = '/api/playlists/large'
    timings = {}
    for action, destination in [('home-button', 'home'), ('settings-button', route)]:
        app.rpc('navigate', page=route, cached=True)
        app.until(lambda s: s['items'] == 300 and s['status'] == ''
                  and s['navigation_motion']['progress'] is None)
        if action == 'settings-button':
            app.rpc('fixture_click_settings', widget=action)
            app.until(lambda s: s['settings_visible'] and s['navigation_motion']['progress'] is None)
        started = app.rpc('fixture_click_settings', widget=action)
        assert started['page'] == destination and started['navigation_motion']['duration_ms'] == 280
        settled = app.until(lambda s: s['page'] == destination and s['status'] == ''
                            and s['navigation_motion']['progress'] is None)
        motion = settled['navigation_motion']
        gaps = motion['frame_gaps_us']
        assert len(gaps) >= 8 and max(gaps) <= 100_000, (action, motion)
        assert destination == 'home' or settled['items'] == 300
        timings[action] = {'frames': len(gaps) + 1, 'longest_frame_gap_us': max(gaps),
                           'first_paint_us': motion['first_paint_us']}
    return timings


def check_audio_source_picker(app, display, fixture, captures):
    def rect(name):
        bounds = app.rpc(probe_widget=name)['widget_rect']
        return bounds if bounds and bounds[2] > 0 and bounds[3] > 0 else None

    def text(name):
        return app.rpc(probe_widget=name).get('widget_text') or ''

    facts = 'source-facts-file:hitmoz:fast'
    fixture.audio_picker_fallback.clear()
    fixture.audio_picker_details.clear()
    try:
        app.rpc('sources')
        app.until(lambda s: rect('source-file:hitmoz:fast'))
        hitmoz_widget = app.rpc(probe_widget='source-file:hitmoz:fast')['widget_instance']
        assert rect('source-file:ytdlp:low') is None
        assert text(facts) == 'MP3 · 320 кбит/с · ≈ 1.8 МБ'
    finally:
        fixture.audio_picker_fallback.set()
        fixture.audio_picker_details.set()
    app.until(lambda s: rect('source-file:ytdlp:low'))
    hitmoz = rect('source-file:hitmoz:fast')
    low = rect('source-file:ytdlp:low')
    other = rect('source-file:hitmos_fm:strong')
    assert hitmoz[1] < other[1] < low[1], (hitmoz, other, low)
    app.until(lambda s: text(facts) == 'MP3 · 320 кбит/с · 2.1 МБ')
    assert app.rpc(probe_widget='source-file:hitmoz:fast')['widget_instance'] == hitmoz_widget
    app.rpc('close_dialogs')


def check_release_confirmation(app, display, fixture, captures):
    def widget(name):
        return app.rpc(probe_widget=name)

    app.rpc('navigate', page='/api/nd/albums/fixture-album')
    app.until(lambda s: s['items'] > 1 and widget('album-download')['widget_rect'])
    album = widget('album-download')
    display.pointer(album, album['widget_rect'], 0)
    app.until(lambda s: widget('download-confirm')['widget_rect'])
    track = widget('download-track-nd:fixture-1')
    display.pointer(track, track['widget_rect'], 0)
    app.until(lambda s: widget('download-track-preview')['widget_rect'])
    app.until(lambda s: (widget('download-track-source').get('widget_choices') or 0) > 1)
    app.rpc('fixture_select_settings', widget='download-track-source', index=1)
    preview = widget('download-track-preview')
    display.pointer(preview, preview['widget_rect'], 0)
    app.until(lambda s: any(r['path'] == '/api/listen' and r['query'].get('ref') == ['file:hitmoz:fast']
                            for r in fixture.requests))
    app.until(lambda s: any(r['path'] == '/api/listen/stream' and r['query'].get('compare') == ['1']
                            for r in fixture.requests))
    app.until(lambda s: widget('download-preview-strip')['widget_rect'])
    captures.append(app.screenshot('redesign-download-preview'))
    opened = widget('download-queue')
    display.pointer(opened, opened['widget_rect'], 0)
    app.until(lambda s: widget('download-back-options')['widget_rect'])
    back = widget('download-back-options')
    display.pointer(back, back['widget_rect'], 0)
    assert widget('download-track-source')['widget_rect']
    assert not widget('download-preview-strip')['widget_rect']
    app.rpc('fixture_focus', widget='download-confirm')
    confirm = widget('download-confirm')
    display.pointer(confirm, confirm['widget_rect'], 0, key_only='Return')
    app.until(lambda s: not s['reader_inline'])
    submitted = [r for r in fixture.requests if r['method'] == 'POST' and r['path'] == '/api/downloads'][-1]
    assert len(submitted['body']['items']) > 1
    assert submitted['body']['items'][0]['source_ref'] == 'file:hitmoz:fast'

    app.rpc('navigate', page='/api/nd/artists/fixture-artist')
    app.until(lambda s: s['artist_visible'] and widget('artist-download-releases')['widget_rect'])
    action = widget('artist-download-releases')
    display.pointer(action, action['widget_rect'], 0)
    app.until(lambda s: widget('release-download-next')['widget_rect'])
    app.rpc('fixture_click_settings', widget='release-download-next')
    app.until(lambda s: widget('download-confirm')['widget_rect'])
    app.rpc('fixture_click_settings', widget='download-confirm')
    app.until(lambda s: not s['reader_inline'])
    submitted = [r for r in fixture.requests if r['method'] == 'POST' and r['path'] == '/api/downloads'][-1]
    refs = {row['catalog_ref'] for row in submitted['body']['items']}
    assert {'nd:fixture-ep', 'nd:fixture-single'} <= refs
    assert len(refs) > 2
    app.rpc('navigate', page='download_jobs')
    app.until(lambda s: s['items'] == len(refs) + 2)
    app.rpc('play', index=0)
    app.until(lambda s: s['items'] == 2)
    app.rpc('play', index=0)
    app.until(lambda s: s['items'] == len(refs) + 2)
    group = widget('download-batch-44')
    captures.append(app.screenshot('download-release-group'))
    display.pointer(group, group['widget_rect'], 0, button='right')
    app.until(lambda s: widget('download-batch-retry-action')['widget_rect'])
    app.rpc('fixture_click_settings', widget='download-batch-retry-action')
    app.until(lambda s: any(r['path'] == '/api/downloads/items/720/retry'
                            for r in fixture.requests))


def check_reader_container(app, display, checks, report):
    initial = app.rpc()
    if initial['page'] != 'home':
        app.rpc('navigate', page='home')
    app.until(lambda s: s['page'] == 'home' and s['navigation_motion']['progress'] is None
              and app.rpc(probe_widget='wave-presets')['widget_rect'])
    app.rpc('motion', mode=2)

    def wait_for_open():
        return app.until(lambda s: s['reader_inline'] and s['reader']['presence'] == 1.)['reader']

    def check_anchor(reader, bounds):
        for actual in (reader['origin'], reader['first_container_bounds']):
            assert actual and all(abs(a - b) <= 2 for a, b in zip(actual, bounds)), (reader, bounds)
        assert 0 <= reader['activation_to_first_paint_ms'] <= 150, reader
        assert reader['open_ms'] <= 420, reader
        return {key: round(reader[key], 1) for key in ('activation_to_first_paint_ms', 'open_ms')}

    measurements = {}
    report['reader_motion_ms'] = measurements
    for activation in ('mouse', 'repeat', 'keyboard'):
        control = app.rpc('fixture_focus' if activation == 'keyboard' else 'status',
                          widget='wave-presets', probe_widget='wave-presets')
        wave_bounds = control['widget_rect']
        display.pointer(control, wave_bounds, 0, click_only=True,
                        key_only='Return' if activation == 'keyboard' else None)
        reader = wait_for_open()
        measurements[activation] = check_anchor(reader, wave_bounds)
        display.pointer(control, wave_bounds, 0, key_only='Escape')
        app.until(lambda s: not s['reader_inline'])
    checks.append('expressive_reader_grows_from_mouse_or_keyboard_control_and_returns_on_escape')

    app.rpc('navigate', page='/api/nd/albums/fixture-album')
    app.until(lambda s: s['items'] > 1 and s['navigation_motion']['progress'] is None
              and app.rpc(probe_widget='album-download').get('widget_rect'))
    album = app.rpc(probe_widget='album-download')
    display.pointer(album, album['widget_rect'], 0, click_only=True)
    measurements['album_download'] = check_anchor(wait_for_open(), album['widget_rect'])
    display.pointer(album, album['widget_rect'], 0, key_only='Escape')
    app.until(lambda s: not s['reader_inline'])

    for mode in (1, 0):
        app.rpc('motion', mode=mode)
        display.pointer(album, album['widget_rect'], 0, click_only=True)
        reader = wait_for_open()
        assert reader['origin'] is None and reader['first_container_bounds'] is None, reader
        if mode == 1:
            assert 260 <= reader['open_ms'] <= 400, reader
            measurements['standard_open_ms'] = round(reader['open_ms'], 1)
        else:
            assert reader['open_ms'] is None, reader
        display.pointer(album, album['widget_rect'], 0, key_only='Escape')
        app.until(lambda s: not s['reader_inline'])
    app.rpc('motion', mode=initial['motion_mode'])
    checks.append('shared_reader_transition_covers_album_download_standard_and_reduced_motion')


def check_wave_redesign(fourth, display, fixture, captures, checks, report, strict):
    fourth.resize(1920, 1080)
    hd = fourth.until(lambda s: s['width'] == 1920 and s['height'] == 1080 and s['scale'] == 1)
    report['wave_geometry'] = [hd['width'], hd['height'], hd['scale']]
    if fourth.rpc()['page'] != 'home':
        fourth.rpc('navigate', page='home')
    initial = fourth.until(lambda s: s['page'] == 'home' and s['home_mix_count'] == 7)
    assert '/api/nd/albums/fixture-album' not in initial['home_recent_paths'], initial['home_recent_paths']
    report['mood_geometry'] = []
    def check_mood_width(width, full):
        viewport = fourth.rpc(probe_widget='home-mood-scroll')['widget_rect'][2]
        card = fourth.rpc(probe_widget='home-mood-open')['widget_rect'][2]
        fraction = (viewport - full * (card + 10)) / card
        assert 0.39 <= fraction <= 0.55 and card >= 192, (width, viewport, card)
        visible = full + fraction
        report['mood_geometry'].append([width, viewport, card, round(visible, 2)])

    for width in (1280, 1440, 1920):
        fourth.resize(width, 1080)
        check_mood_width(width, 3)
    checks.append('mood_shelf_shows_part_of_next_card_after_resize')
    wave = fourth.rpc(probe_widget='home-wave')
    display.pointer(wave, wave['widget_rect'], 0, click_only=True)
    still_home = fourth.rpc()
    assert still_home['page'] == 'home' and still_home['wave_id'] == initial['wave_id']
    checks.append('wave_card_surface_has_no_tracklist_action')

    def open_control(name):
        def visible(_):
            state = fourth.rpc(probe_widget=name)
            return state if state.get('widget_rect') else None
        control = fourth.until(visible)
        control = fourth.rpc(probe_widget=name)
        display.pointer(control, control['widget_rect'], 0, click_only=True)

    open_control('sidebar-likes')
    fourth.until(lambda s: s['page'] == 'likes' and s['items'] == 6)
    fourth.rpc('navigate', page='home')
    home = fourth.until(lambda s: s['page'] == 'home' and s['navigation_motion']['progress'] is None)
    assert home['home_recent_paths'] == initial['home_recent_paths'], home['home_recent_paths']
    open_control('home-mixes-refresh')
    fourth.until(lambda _: any(r['method'] == 'POST' and
        r['path'] == '/api/mixes/personal/refresh' for r in fixture.requests))
    checks.append('home_refreshes_all_personal_mixes')
    open_control('home-collection-open')
    fourth.until(lambda s: s['page'] == 'personal:fixture-daily-0' and s['items'] == 2)
    before_refresh = getattr(fixture, 'personal_groups', PERSONAL_GROUPS)
    open_control('personal-mix-refresh')
    fourth.until(lambda _: any(r['method'] == 'POST' and
        r['path'] == '/api/mixes/personal/fixture-daily-0/refresh' for r in fixture.requests))
    assert fixture.personal_groups[1:] == before_refresh[1:]
    assert fixture.personal_groups[0]['tracks'] == before_refresh[0]['tracks'][::-1]
    fourth.rpc('navigate', page='home')
    fourth.until(lambda s: s['page'] == 'home' and s['navigation_motion']['progress'] is None)
    mood = fourth.rpc('fixture_focus', widget='home-mood-open', probe_widget='home-mood-open')
    display.pointer(mood, mood['widget_rect'], 0, key_only='Return')
    fourth.until(lambda s: s['page'] == 'personal:fixture-mood-0' and s['items'] == 2)
    open_control('sidebar-mix')
    fourth.until(lambda s: s['page'] == 'mix')
    fourth.rpc('navigate', page='home')
    home = fourth.until(lambda s: s['page'] == 'home' and s['navigation_motion']['progress'] is None)
    assert home['home_recent_paths'] == initial['home_recent_paths'], home['home_recent_paths']
    captures.append(fourth.screenshot('redesign-home-mixes'))
    checks.append('opening_collections_does_not_log_recents_mixes_still_open_and_refresh')
    check_reader_container(fourth, display, checks, report)
    fourth.rpc('navigate', page='likes')
    fourth.until(lambda s: s['page'] == 'likes' and s['items'] == 6)
    manually_queued = fourth.rpc('enqueue', index=2)
    manual = manually_queued['queue_refs'][1]
    fourth.rpc('navigate', page='home')
    fourth.until(lambda s: s['page'] == 'home')
    captures.append(fourth.screenshot('redesign-home-hd'))

    def wave_control(name, key=None):
        fourth.until(lambda _: fourth.rpc(probe_widget=name).get('widget_rect'))
        control = fourth.rpc('fixture_focus' if key else 'status', widget=name, probe_widget=name)
        bounds = control['widget_rect']
        if name == 'wave-advanced':
            x, y, w, h = bounds
            bounds = [x, y, min(w, 120), min(h, 30)]
        display.pointer(control, bounds, 0, key_only=key)

    def wave_capture(name):
        if isinstance(display, NativeDisplay):
            path = display.output / (name + '.png')
            subprocess.run(['import', '-window', 'root', '-crop', '1920x1080+0+0', str(path)],
                           check=True, timeout=8)
            captures.append(str(path))
        else:
            captures.append(fourth.screenshot(name))

    wave_control('wave-presets')
    fourth.until(lambda s: fourth.rpc(probe_widget='wave-preset-discover')['widget_rect'])
    for duplicate in ('sad', 'calm', 'happy', 'energetic', 'instrumental'):
        assert not fourth.rpc(probe_widget=f'wave-preset-{duplicate}')['widget_rect']
    wave_capture('redesign-wave-hd')
    fixture.wave_strict_pending = True
    wave_control('wave-mood-calm')
    fourth.until(lambda s: s['wave_tuning_pending'] and s['wave_options_selected'].get('mood') == 'calm')
    empty = fourth.until(lambda s: not s['wave_tuning_pending'])
    assert empty['canonical_ref'] == strict['canonical_ref'] and empty['queue_refs'][1] == manual, empty
    assert empty['wave_options_confirmed'].get('mood') is None, empty
    fixture.wave_strict_pending = False

    wave_control('wave-reset')
    recovered = fourth.until(lambda s: s['wave_id'] != strict['wave_id'] and s['playing'])
    assert recovered['canonical_ref'] != strict['canonical_ref'] and recovered['queue_refs'][1] == manual
    fourth.rpc('seek', position=24.)
    fourth.until(lambda s: 24 <= s['position'] < 26 and s['timeline_display']['seek'] >= 24)
    fixture.delays['/api/wave/start'] = .6
    wave_control('wave-mood-calm')
    wave_control('wave-mood-calm')
    assert fourth.rpc()['wave_options_selected'].get('mood') == 'calm'
    wave_control('wave-mood-any')
    assert fourth.rpc()['wave_options_selected'].get('mood') is None
    wave_control('wave-mood-energetic')
    wave_control('wave-preset-discover', 'Return')
    preset_wave = fourth.until(lambda s: not s['wave_tuning_pending'] and s['wave_id'] != recovered['wave_id'])
    fixture.delays.pop('/api/wave/start', None)
    assert fixture.wave_start_bodies[preset_wave['wave_id']]['preset_id'] == 'discover'
    assert preset_wave['canonical_ref'] != recovered['canonical_ref'] and preset_wave['queue_refs'][1] == manual
    assert fourth.rpc(probe_widget='home-wave-caption')['widget_text'] == 'Открытия'
    clock = preset_wave['timeline_display']
    assert clock['seek'] < 3 and abs(clock['seek'] - preset_wave['position']) < .25, clock
    assert clock['fraction'] < .08, clock
    checks.append('wave_clicks_change_current_audio_latest_wins_preserves_manual_queue')
    wave_capture('redesign-wave-preset-hd')

    wave_control('wave-advanced')
    fourth.until(lambda _: fourth.rpc(probe_widget='wave-novelty').get('widget_rect'))
    fourth.rpc('fixture_value_setting', widget='wave-novelty', value=63.)
    wave_capture('redesign-wave-advanced-hd')
    draft = fourth.rpc()
    assert draft['wave_id'] == preset_wave['wave_id']
    wave_control('wave-apply', 'Return')
    custom = fourth.until(lambda s: not s['wave_tuning_pending'] and s['wave_id'] != preset_wave['wave_id'])
    assert custom['wave_options_confirmed']['tuning']['novelty'] == .63
    assert fourth.rpc(probe_widget='wave-character-custom')['widget_rect']
    checks.append('wave_advanced_slider_waits_for_apply_and_displays_custom_character')
    wave_control('wave-manage-presets', 'Return')
    fourth.until(lambda _: fourth.rpc(probe_widget='wave-preset-name').get('widget_rect'))
    fourth.rpc('fixture_text_setting', widget='wave-preset-name', text='Вечер')
    wave_control('wave-preset-save', 'Return')
    fourth.until(lambda _: len(fixture.wave_presets) == 1)
    preset_id = next(iter(fixture.wave_presets))
    fourth.until(lambda _: fourth.rpc(probe_widget=f'wave-preset-{preset_id}').get('widget_rect'))
    assert fixture.wave_presets[preset_id]['options']['tuning']['novelty'] == .63
    assert fourth.rpc()['wave_id'] == custom['wave_id']
    fourth.rpc('fixture_text_setting', widget='wave-preset-name', text='Вечерний')
    wave_control('wave-preset-rename', 'Return')
    fourth.until(lambda _: fixture.wave_presets[preset_id]['name'] == 'Вечерний')
    fourth.until(lambda _: fourth.rpc(probe_widget='wave-preset-status')['widget_text'] == 'Изменения сохранены')
    with fixture.lock:
        fixture.wave_presets[preset_id]['revision'] += 1
    wave_control('wave-preset-update', 'Return')
    fourth.until(lambda _: 'другом устройстве' in (fourth.rpc(probe_widget='wave-preset-status')['widget_text'] or ''))
    assert fourth.rpc()['wave_id'] == custom['wave_id']
    checks.append('wave_save_rename_and_revision_conflict_have_no_playback_effect')
    wave_control('wave-preset-delete', 'Return')
    fourth.until(lambda _: not fixture.wave_presets)
    wave_control('wave-close-settings')
    fourth.resize(820, 760)
    narrow = fourth.until(lambda s: s['width'] == 820 and s['height'] == 760 and s['scale'] == 1)
    report['wave_narrow_geometry'] = [narrow['width'], narrow['height'], narrow['scale']]
    captures.append(fourth.screenshot('redesign-home-narrow'))
    if isinstance(display, NativeDisplay):
        main = fourth.rpc()
        for _ in range(5):
            display.wheel(main, [300, 455, 460, 45], True)
        def mood_scrollbar(_):
            state = fourth.rpc(probe_widget='home-mood-scrollbar')
            rect = state['widget_rect']
            return state if rect and 70 < rect[1] < 640 else None
        fourth.until(mood_scrollbar)
        shelf = fourth.rpc(probe_widget='home-mood-scrollbar')
        check_mood_width(820, 2)
        x, y, w, h = shelf['widget_rect']
        assert shelf['home_mood_scroll'][1] > 0, shelf['home_mood_scroll']
        display.pointer(shelf, [x + w * .76, y, 4, h], 0, click_only=True)
        scrolled = fourth.until(lambda s: s['home_mood_scroll'][0] > 1)
        report['mood_horizontal_scroll'] = scrolled['home_mood_scroll']
        captures.append(fourth.screenshot('mood-row-scrolled-narrow'))
        fourth.rpc('scroll_media', area='home', fraction=0)
        checks.append('mood_shelf_scrolls_horizontally_with_pointer_in_narrow_layout')
    wave_control('wave-presets')
    wave_control('wave-close-settings', 'Return')
    fourth.until(lambda s: not s['reader_inline'])
    without_navigation = fourth.rpc()['wave_id']
    wave_control('home-wave-play')
    fourth.until(lambda s: s['page'] == 'home' and s['paused']
                 and s['home_wave_motion']['progress'] == 0.)
    wave_control('home-wave-play', 'Return')
    fourth.until(lambda s: s['page'] == 'home' and s['playing'] and s['wave_id'] == without_navigation
                 and s['home_wave_motion']['progress'] == 1.)
    checks.append('narrow_home_mouse_pause_keyboard_play_stays_on_home_and_keeps_session')

    fourth.rpc('navigate', page='likes')
    fourth.until(lambda s: s['page'] == 'likes' and s['items'] == 6)
    fourth.rpc('context', index=1)
    previous = fourth.rpc()
    wave_control('track-menu-wave')
    seeded = fourth.until(lambda s: not s['wave_tuning_pending'] and s['wave_id'] != previous['wave_id'])
    seeded_body = fixture.wave_start_bodies[seeded['wave_id']]
    assert seeded_body['seed'] and seeded_body['origin'] == 'track_menu', seeded_body
    assert seeded['wave_options_confirmed'] == previous['wave_options_confirmed'], seeded
    assert seeded['queue_refs'][1] == manual, seeded
    fourth.rpc('navigate', page='home')
    fourth.until(lambda s: s['page'] == 'home')
    wave_control('home-wave-play')
    resumed = fourth.until(lambda s: s['wave_id'] == previous['wave_id'] and s['playing'])
    assert resumed['canonical_ref'] == previous['canonical_ref']
    assert resumed['queue_refs'][1] == manual
    fourth.rpc('navigate', page='likes')
    fourth.until(lambda s: s['page'] == 'likes' and s['items'] == 6)
    fourth.rpc('context', index=1)
    wave_control('track-menu-wave')
    seeded = fourth.until(lambda s: not s['wave_tuning_pending'] and s['wave_id'] != previous['wave_id'])
    fourth.rpc('navigate', page='home')
    wave_control('wave-presets')
    wave_control('wave-mood-calm')
    wave_control('wave-mood-any')
    wave_control('wave-close-settings')
    fixture.delays['/api/wave/start'] = 7
    wave_control('home-wave-play')
    fourth.until(lambda s: s['wave_tuning_pending'])
    time.sleep(5.3)
    feedback = fourth.rpc(probe_widget='progress-status')
    assert feedback['wave_tuning_pending'] and feedback['widget_rect'], feedback
    assert feedback['widget_text'] == 'Подбираем треки…', feedback
    assert not fourth.rpc(probe_widget='home-wave-feedback')['widget_rect']
    check_status_insets(feedback)
    wave_capture('personal-wave-pending')
    wave_control('home-wave-play')
    cancelled = fourth.until(lambda s: not s['wave_tuning_pending'])
    assert cancelled['wave_id'] == seeded['wave_id'] and cancelled['queue_refs'][1] == manual, cancelled
    fixture.delays['/api/wave/start'] = 16
    wave_control('home-wave-play')
    personal = fourth.until(lambda s: not s['wave_tuning_pending'] and s['wave_id'] != seeded['wave_id'],
                            timeout=24)
    del fixture.delays['/api/wave/start']
    personal_body = fixture.wave_start_bodies[personal['wave_id']]
    assert 'seed' not in personal_body and personal_body['origin'] == 'home_card', personal_body
    assert personal['queue_refs'][1] == manual, personal
    checks.append('track_menu_seed_is_ephemeral_and_shared_wave_status_stays_visible_until_cancelled')

    before_timeout = fourth.rpc()
    fixture.delays['/api/wave/start'] = 25
    wave_control('wave-presets')
    started_at = time.monotonic()
    wave_control('wave-preset-favorites')
    fourth.until(lambda s: s['wave_tuning_pending'])
    timed_out = fourth.until(
        lambda s: not s['page_loader_visible'] and not s['wave_tuning_pending'],
        timeout=22,
    )
    assert time.monotonic() - started_at < 22, timed_out
    assert timed_out['canonical_ref'] == before_timeout['canonical_ref'], timed_out
    assert timed_out['wave_id'] == before_timeout['wave_id'], timed_out
    assert timed_out['wave_options_confirmed'] == before_timeout['wave_options_confirmed'], timed_out
    # The existing session may append more recommendations while the replacement times out.
    assert timed_out['queue_refs'][:len(before_timeout['queue_refs'])] == before_timeout['queue_refs'], timed_out
    fixture.delays.pop('/api/wave/start', None)
    wave_control('wave-close-settings', 'Return')
    fourth.until(lambda s: not s['reader_inline'])
    checks.append('unresponsive_wave_request_finishes_with_a_bounded_wait_and_keeps_playback')

    transport = fourth.rpc(probe_widget='home-wave-play')
    if isinstance(display, NativeDisplay):
        x, y, w, h = transport['widget_rect']
        display.move_pointer(transport, x + w / 2, y + h / 2)
        subprocess.run(['xdotool', 'click', '--repeat', '2', '--delay', '70', '1'],
                       check=True, timeout=5)
        fourth.until(lambda s: s['playing'] and s['wave_id'] == transport['wave_id'])
    display.pointer(transport, transport['player-next-face'], 0, click_only=True)
    following = fourth.until(lambda s: s['playing'] and s['canonical_ref'] != transport['canonical_ref'])
    assert following['home_recent_paths'] == transport['home_recent_paths']
    assert following['wave_id'] == transport['wave_id']
    checks.append('rapid_wave_transport_and_next_track_keep_home_recents_and_session')

    fourth.resize(1920, 1080)
    fourth.until(lambda s: s['width'] == 1920 and s['height'] == 1080)
    daily = 'personal:fixture-daily-0'
    if isinstance(display, NativeDisplay):
        tile = fourth.rpc(probe_widget='home-collection-open')
        x, y, w, h = tile['widget_rect']
        display.move_pointer(tile, x + w / 2, y + h / 2)
    wave_control('home-collection-play', 'Return')
    started = fourth.until(lambda s: s['playing'] and s['queue_collection'] == daily
                           and s['home_recent_paths'][:1] == [daily])
    assert len(started['home_recent_paths']) == len(following['home_recent_paths']) + 1
    active = fourth.rpc(probe_widget='home-collection-play')
    assert active['widget_collection_playing'] and active['widget_can_target'], active['widget_rect']
    wave_control('home-collection-play')
    fourth.until(lambda s: s['paused'] and s['queue_collection'] == daily)
    open_control('home-collection-open')
    page = fourth.until(lambda s: s['page'] == daily and s['items'] == 2 and s['collection_play_rect']
                        and s['navigation_motion']['progress'] is None)
    display.pointer(page, page['collection_play_rect'], 0, click_only=True)
    resumed = fourth.until(lambda s: s['playing'] and s['collection_play_label'] == 'Пауза')
    assert resumed['queue_refs'] == started['queue_refs'], resumed['queue_refs']
    fourth.rpc('navigate', page='home')
    fourth.until(lambda s: s['page'] == 'home' and s['navigation_motion']['progress'] is None)
    assert fourth.rpc(probe_widget='home-recent-play')['widget_collection_playing']
    captures.append(fourth.screenshot('collection-pause-home-and-recent'))
    open_control('sidebar-likes')
    likes = fourth.until(lambda s: s['page'] == 'likes' and s['items'] == 6 and s['collection_play_rect']
                         and s['navigation_motion']['progress'] is None)
    display.pointer(likes, likes['collection_play_rect'], 0, click_only=True)
    fourth.until(lambda s: s['queue_collection'] == 'likes' and s['playing']
                 and s['collection_play_label'] == 'Пауза')
    fourth.rpc('navigate', page='home')
    fourth.until(lambda s: s.get('home_recent_paths', [])[:2] == ['likes', daily])
    fourth.until(lambda _: fourth.rpc(probe_widget='home-likes-play')['widget_collection_playing'])
    assert not fourth.rpc(probe_widget='home-collection-play')['widget_collection_playing']
    wave_control('home-likes-play')
    fourth.until(lambda s: s['paused'] and s['queue_collection'] == 'likes')
    checks.append('intentional_play_adds_recents_and_home_collection_and_recent_controls_share_pause')

    before_artist_mix = fourth.rpc()['home_recent_paths']
    cover = fourth.rpc(probe_widget='home-artist-mix-cover')['widget_rect']
    assert cover and cover[2:] == [144., 144.], cover
    open_control('home-artist-mix-open')
    artist_mix = fourth.until(lambda s: s['page'] == 'artist-mix:nd:fixture-artist'
                              and s['items'] >= 10 and s['collection_play_rect']
                              and s['navigation_motion']['progress'] is None)
    assert artist_mix['title'] == 'Микс · Fixture Artist'
    assert artist_mix['paused'] and artist_mix['queue_collection'] == 'likes'
    seeded_mix = [(sid, body) for sid, body in fixture.wave_start_bodies.items()
                  if body.get('origin') == 'artist_mix']
    assert len(seeded_mix) == 1 and seeded_mix[0][1]['seed'] == {'nd_artist_id': 'fixture-artist'}
    display.pointer(artist_mix, artist_mix['collection_play_rect'], 0, click_only=True)
    mixed = fourth.until(lambda s: s['playing'] and s['collection_play_label'] == 'Пауза'
                         and s['queue_collection'] == artist_mix['page'])
    assert mixed['queue_refs'][:2] == ['nd:fixture-1', 'nd:wave-30'], mixed['queue_refs']
    fourth.rpc('navigate', page='home')
    fourth.until(lambda s: s.get('home_recent_paths') == [artist_mix['page'], *before_artist_mix][:4])
    fourth.until(lambda _: fourth.rpc(probe_widget='home-artist-mix-play')['widget_collection_playing'])
    assert any(request['path'] == f'/api/wave/{seeded_mix[0][0]}/retire' for request in fixture.requests)
    captures.append(fourth.screenshot('artist-mixes-home'))
    checks.append('artist_shelf_opens_a_seeded_mix_and_plays_artist_and_related_tracks')

    fourth.rpc('navigate', page='/api/nd/artists/fixture-artist')
    fourth.until(lambda s: s['artist_visible'] and s['navigation_motion']['progress'] is None)
    if isinstance(display, NativeDisplay):
        fourth.until(lambda _: fourth.rpc(probe_widget='media-card-play')['widget_rect'])
        release = fourth.rpc(probe_widget='media-card-play')['widget_rect']
        x, y, w, h = release
        display.move_pointer(fourth.rpc(), x + w / 2, y + h / 2)
    wave_control('media-card-play', 'Return')
    album_playing = fourth.until(lambda s: s['playing'] and
                                 (s['queue_collection'] or '').startswith('/api/nd/albums/'))
    assert fourth.rpc(probe_widget='media-card-play')['widget_collection_playing']
    wave_control('media-card-play')
    fourth.until(lambda s: s['paused'] and s['queue_collection'] == album_playing['queue_collection'])
    checks.append('artist_release_card_shows_pause_and_keeps_its_album_queue')

    if isinstance(display, NativeDisplay):
        fourth.rpc('navigate', page='likes')
        fourth.until(lambda _: fourth.rpc(probe_widget='track-list-row')['widget_rect'])
        row = fourth.rpc(probe_widget='track-list-row')['widget_rect']
        x, y, w, h = row
        display.move_pointer(fourth.rpc(), x + w / 2, y + h / 2)
        subprocess.run(['xdotool', 'click', '3'], check=True, timeout=5)
        wave_control('track-menu-download')
        fourth.until(lambda s: s['reader_inline'])
        captures.append(fourth.screenshot('track-download-from-context-menu'))
        subprocess.run(['xdotool', 'key', 'Escape'], check=True, timeout=5)
        fourth.until(lambda s: not s['reader_inline'])
        checks.append('track_download_opens_from_the_secondary_pointer_menu')


def run_redesign(output):
    output.mkdir()
    (output/'theme.json').write_text(json.dumps({'primary': '#c3b4ff', 'on_primary': '#2d1761'}))
    report = {'status': 'failed', 'checks': [], 'screenshots': []}
    display = test_display(output)
    app = None
    try:
        display.start()
        with backend() as (fixture, base):
            app = Instance(output, 'redesign', base)
            app.until(lambda s: s['page'] == 'home' and not s['status'])
            app.resize(1920, 1080)
            app.rpc('preferences')
            app.rpc('fixture_select_settings', widget='settings-sections', index=1)
            app.rpc('fixture_select_settings', widget='pref-wave_language', index=1)
            app.rpc('quick', kind='wave')
            strict = app.until(lambda s: s['playing'] and s['canonical_ref'] == 'dz:fixture-vocal')
            check_wave_redesign(app, display, fixture, report['screenshots'], report['checks'], report, strict)
            app.resize(1920, 1080)
            check_release_confirmation(app, display, fixture, report['screenshots'])
            report['checks'].append('album_and_artist_download_select_preview_and_confirm')
            usage = Path(f'/proc/{app.app.pid}/smaps_rollup').read_text()
            report['client_memory_kib'] = {line.split(':')[0]: int(line.split()[1])
                                           for line in usage.splitlines() if line.startswith(('Rss:', 'Pss:'))}
            report['status'] = 'passed'
    except Exception:
        report['error'] = traceback.format_exc()
    finally:
        if app:
            app.close()
        display.close()
        (output/'desktop.json').write_text(json.dumps(report, ensure_ascii=False, indent=2)+'\n')
    print(json.dumps(report, ensure_ascii=False))
    return int(report['status'] != 'passed')


def check_panel_geometry(app):
    def check(state):
        ux = state['ux']
        x, y, width, height = ux['main_pane']
        centers = []
        if state['sidebar_width'] > 0:
            left, _, size, _ = ux['sidebar']
            centers.append((left + size + x) / 2)
        if state['panel_width'] > 0:
            centers.append((x + width + ux['right_pane'][0]) / 2)
        lines = sorted(c['rect'] for c in ux['controls'] if 'resize-line' in c['classes'])
        if not centers or len(lines) != len(centers):
            return False
        for center, (lx, ly, lw, lh) in zip(centers, lines):
            if abs(lx + lw / 2 - center) > 1 or abs(ly + lh / 2 - y - height / 2) > 1:
                return False
        scrolls = [sc for sc in ux['scrolls'] if sc['upper'] > sc['page_size'] + 1
                   and sc['bar_rect'] and sc['bar_rect'][2] > 0]
        return bool(scrolls) and all(abs(sum(sc['rect'][::2]) - sum(sc['bar_rect'][::2])) <= 1
                                     for sc in scrolls)

    app.resize(1920, 1080)
    app.rpc('navigate', page='/api/playlists/large')
    app.until(lambda s: s['items'] == 300)
    app.rpc('panel_tab', tab='queue')
    app.until(lambda s: s['panel_tab'] == 'queue' and s['panel_width'] > 200)
    for sign, left, right in [(-1, 200, 240), (1, 480, 480)]:
        app.rpc('resize_panel', side='left', dx=sign * 10000)
        app.rpc('resize_panel', side='right', dx=-sign * 10000)
        app.until(lambda s: s['chrome']['sidebar_preferred'] == left and
                  s['chrome']['right_preferred'] == right and s['ux']['sidebar'][2] == left and
                  right <= s['ux']['right_pane'][2] < right + 64 and check(s))
    app.rpc('close_panel')
    app.resize(800, 680)
    app.until(lambda s: s['sidebar_width'] > 0 and s['panel_width'] == 0 and check(s))
    app.rpc('panel_tab', tab='queue')
    app.until(lambda s: s['sidebar_width'] == 0 and s['panel_width'] > 0 and check(s))


def check_keyboard_links(output, display):
    with backend() as (fixture, base):
        app = Instance(output, 'keyboard', base)

        def likes():
            app.rpc('navigate', page='likes')
            app.until(lambda s: s['page'] == 'likes' and s['items'] == 6 and not s['status'])

        def activate(name, key='Return'):
            before = app.rpc('fixture_focus', widget=name, probe_widget=name)
            assert before['widget_rect'], name
            display.pointer(before, before['widget_rect'], 0, key_only=key)
            if name.endswith('artist'):
                after = app.until(lambda s: s['artist_visible'] and s['artist_more_rect'])
            else:
                after = app.until(lambda s: s['page'] == '/api/nd/albums/fixture-album' and s['items'] == 6)
            assert not after['reader_inline'] and after['paused'], name
            assert before['queue_refs'] == after['queue_refs'], name

        try:
            app.until(lambda s: s['page'] == 'home' and not s['status'])
            app.rpc('motion', mode=0)
            for name in ('home-artist-mix-open', 'home-artist-mix-play', 'home-collection-open',
                         'home-collection-play', 'home-mood-open', 'home-wave-play'):
                app.until(lambda _: app.rpc(probe_widget=name)['widget_rect'])
                app.rpc('fixture_focus', widget=name)
                app.until(lambda s: any(c['name'] == name and c['focused'] and c['can_target']
                                        and c['opacity'] == 1 for c in s['ux']['controls']))

            fixture.search_unavailable = True
            app.rpc('search', query='all')
            failed = app.until(lambda s: s['page'] == 'search:all' and s['status'] and
                               any(r['path'] == '/api/search' and r['status'] == 503 for r in fixture.requests))
            assert not failed['items']
            fixture.search_unavailable = False
            for query, count in [('fixture', 6), ('all', 8)]:
                app.rpc('search', query=query)
                app.until(lambda s: s['page'] == 'search:' + query and s['items'] == count and not s['status'])
            likes()
            app.rpc('play', index=1)
            app.until(lambda s: s['playing'] and s['history_count'] > 0)
            app.rpc('pause')
            app.until(lambda s: s['paused'])
            space = 'space' if isinstance(display, NativeDisplay) else 'Space'
            for width, height in [(800, 680), (1920, 1080)]:
                app.resize(width, height)
                for name in ('search-featured-title', 'search-featured-artist', 'track-row-title',
                             'track-artist', 'track-album'):
                    app.rpc('search', query='all')
                    app.until(lambda s: s['page'] == 'search:all' and s['items'] == 8 and not s['status'])
                    app.until(lambda _: app.rpc(probe_widget=name)['widget_rect'])
                    activate(name)
                for field in ('artist', 'title', 'album'):
                    likes()
                    app.rpc('details_index', index=0)
                    name = 'reader-track-' + field
                    app.until(lambda s: s['reader_inline'] and app.rpc(probe_widget=name)['widget_rect'])
                    activate(name, space)
                for field in ('title', 'artist', 'album'):
                    likes()
                    app.rpc('panel_tab', tab='history')
                    name = 'history-track-' + field
                    app.until(lambda s: s['details'] and s['panel_tab'] == 'history' and
                              s['history_rendered'] and app.rpc(probe_widget=name)['widget_rect'])
                    activate(name)
                app.rpc('close_panel')
            check_panel_geometry(app)
        finally:
            app.close()


def run(output):
    output.mkdir()
    (output/'theme.json').write_text(json.dumps({'primary': '#c3b4ff', 'on_primary': '#2d1761'}))
    protected = [ROOT/'native/settings.json', ROOT/'native/source-pins.json', ROOT/'tmp/native-test.sock']
    # Socket contents are not read; preserve its inode and timestamp instead.
    def protected_state():
        return [fingerprint(p) if p.suffix == '.json' else
                ((p.stat().st_ino, p.stat().st_mtime_ns) if p.exists() else None) for p in protected]
    before = protected_state()
    instances, checks, captures = [], [], []
    report = dict(status='failed', build_profile='release' if '/release/' in os.environ.get('HOMEMUSIC_VERIFY_BINARY','') else 'debug', audio='generated fixture audio decoded to a synchronized GStreamer test sink')
    requests = []
    display = test_display(output)
    try:
        display.start()
        check_keyboard_links(output, display)
        checks.append('keyboard_search_reader_history_links_preserve_paused_queue')
        checks.append('home_card_controls_accept_focus_and_reveal_play')
        checks.append('search_recovers_after_http_503')
        checks.append('panel_dividers_centered_and_scrollbars_at_right_edge')
        check_cold_start(output, display, captures)
        checks.append('cold_start_artist_picker_search_limits_retries_save_and_wave')
        checks.append('status_above_player_beside_sidebar')
        with backend() as (fixture, base):
            requests = fixture.requests
            first = Instance(output, 1, base)
            instances.append(first)
            first.until(lambda s: s['title'] == 'Главная' and s['status'] == '')
            first.rpc('close_panel')
            first.until(lambda s: not s['details'] and s['content_right'] >= s['width']-16)
            assert abs(first.rpc()['volume'] - 20) < .1
            for width, height, slider in [(800, 680, 100), (1920, 1080, 163)]:
                first.resize(width, height)
                first.until(lambda s: abs(s['volume_rect'][2] - slider) <= 1)
            checks.append('fresh_volume_and_responsive_slider')
            first.resize(960)
            checks.append('startup_login_home')
            checks.append('hidden_panel_releases_horizontal_space')
            captures.append(first.screenshot('home'))
            report['first_navigation_paint_us'] = check_navigation_motion(first, captures)
            checks.append('expressive_left_sidebar_and_settings_transitions_clip_enter_and_return')
            checks.append('home_transition_paints_with_ordinary_latency_and_duration')
            for page, count in [('library', 1), ('playlists', 4 + len(PERSONAL_GROUPS)), ('/api/playlists/fixture-playlist', 6),
                                ('/api/nd/albums/fixture-album', 6), ('likes', 6)]:
                first.rpc('navigate', page=page)
                state = first.until(lambda s: s['page'] == page and s['status'] == '' and s['items'] == count)
                checks.append('navigate:'+page)
                if page == '/api/nd/albums/fixture-album':
                    assert state['collection_actions'] == dict(play=True, shuffle=False, playlist=False, album=True, jobs=False)
                    captures.append(first.screenshot('album'))
                elif page == '/api/playlists/fixture-playlist':
                    assert state['collection_actions'] == dict(play=True, shuffle=True, playlist=True, album=False, jobs=False)
            # Actual album subtitle pointer navigation used to hold a RefCell guard
            # while navigate cleared that same metadata, terminating GTK.
            first.resize(1920,1080)
            first.rpc('navigate', page='/api/nd/albums/fixture-album')
            album = first.until(lambda s: s['items'] == 6 and s['subtitle'].startswith('Fixture Artist'))
            album = first.until(lambda s: s['page_cover_rect'])
            display.pointer(album, album['page_cover_rect'], 0)
            cover = first.until(lambda s: (s.get('cover_viewer') or {}).get('image') and s['reader_inline'])
            assert 0. <= cover['reader']['presence'] <= 1.
            cover = first.until(lambda s: s['reader_inline'] and s['reader']['presence'] == 1.)
            assert not cover['reader']['expanded'] and cover['reader']['bounds'][2] < cover['width'] * .75
            captures.append(first.screenshot('cover-modal'))
            first.rpc('fixture_click_settings', widget='reader-expand')
            cover = first.until(lambda s: s['reader']['expanded'] and s['reader']['bounds'][2] >= s['width'] - 4)
            assert not cover['reader']['fullscreen']
            display.pointer(cover, cover['reader']['bounds'], 0, key_only='Escape')
            first.until(lambda s: s['reader_inline'] and not s['reader']['expanded'])
            first.rpc('fixture_click_settings', widget='cover-rotate-right')
            first.until(lambda s: abs((s.get('cover_viewer') or {}).get('angle', 0) - 1.5708) < .01)
            first.rpc('fixture_click_settings', widget='cover-zoom-in')
            first.until(lambda s: s['cover_viewer']['zoom'] == 1.25)
            first.rpc('fixture_click_settings', widget='cover-reset')
            first.until(lambda s: s['cover_viewer']['angle'] == 0 and s['cover_viewer']['zoom'] == 1)
            if isinstance(display, NativeDisplay):
                canvas = first.rpc(probe_widget='cover-viewer-canvas')['widget_rect']
                assert canvas, 'The viewer canvas must be mapped'
                x, y, w, h = canvas
                below_center = [x, y + h * .30, w, h]
                display.wheel(cover, below_center, down=False)
                zoomed = first.until(lambda s: s['cover_viewer']['zoom'] > 1)
                dx, dy = zoomed['cover_viewer']['offset']
                assert abs(dx) < 2 and dy < -4, zoomed['cover_viewer']
                display.pointer(zoomed, canvas, 0, dy=24)
                first.until(lambda s: s['cover_viewer']['offset'][1] > dy + 8)
                display.pointer(zoomed, canvas, 0, key_only='0')
                first.until(lambda s: s['cover_viewer']['zoom'] == 1 and s['cover_viewer']['offset'] == [0, 0])
                checks.append('cover_wheel_anchors_to_pointer_drag_pans_and_keyboard_resets')
            first.rpc('fixture_click_settings', widget='reader-detach')
            first.until(lambda s: not s['reader_inline'] and s['cover_viewer']['image'])
            first.rpc('close_dialogs')
            first.until(lambda s: not s['cover_viewer'])
            album = first.until(lambda s: s['page_cover_rect'])
            first.rpc('motion', mode=2)
            started = time.monotonic()
            display.pointer(album, album['page_cover_rect'], 0, click_only=True)
            first.until(lambda s: s['reader_inline'] and s['reader']['presence'] == 1.)
            opened_ms = round((time.monotonic() - started) * 1000)
            started = time.monotonic()
            closing = first.rpc('fixture_click_settings', widget='reader-close')
            assert closing['reader_inline'] and closing['reader']['closing']
            first.until(lambda s: not s['reader_inline'])
            report['expressive_reader_wall_ms'] = {
                'open': opened_ms, 'close': round((time.monotonic() - started) * 1000),
            }
            display.pointer(album, album['page_cover_rect'], 0, click_only=True)
            first.until(lambda s: s['reader_inline'])
            first.rpc('fixture_click_settings', widget='reader-close')
            first.rpc('motion', mode=1)
            assert not first.rpc()['reader_inline'], 'Changing the motion style must finish the reader close'
            checks.append('reader_remains_mounted_for_exit_animation_then_releases_focus')
            checks.append('expressive_reader_close_cleans_layers_when_motion_style_changes')
            checks.append('album_cover_pointer_opens_inline_viewer_with_rotation_zoom_reset_and_detach')
            first.rpc('motion', mode=2)
            display.pointer(album, album['subtitle_rect'], 0)
            artist = first.until(lambda s: s['artist_visible'] and s['artist_more_rect'])
            expanded = first.until(lambda s: s['navigation_motion']['progress'] is None)['navigation_motion']
            assert expanded['origin'] and expanded['container'], expanded
            assert expanded['container'][2] > expanded['origin'][2] * 1.5, expanded
            first.rpc('history_back')
            collapsed = first.until(lambda s: s['items'] == 6 and s['navigation_motion']['progress'] is None)
            restored = collapsed['navigation_motion']
            assert restored['origin'] and abs(restored['container'][2] - restored['origin'][2]) < 4, restored
            first.rpc('fixture_focus', widget='page-subtitle')
            display.pointer(collapsed, collapsed['subtitle_rect'], 0, key_only='Return')
            artist = first.until(lambda s: s['artist_visible'] and s['artist_more_rect'])
            checks.append('actual_hit_expands_container_and_history_collapses_to_origin')
            first.rpc('motion', mode=1)
            captures.append(first.screenshot('artist'))
            rows = [bool(first.rpc(probe_widget=f'artist-popular-{i}')['widget_rect']) for i in range(6)]
            assert rows == [True] * 5 + [False], rows
            focused = first.rpc('fixture_focus', widget='media-card-play')
            assert any(c['name'] == 'media-card-play' and c['focused'] and c['can_target']
                       for c in focused['ux']['controls'])
            first.rpc('fixture_focus', widget='artist-all-tracks')
            display.pointer(artist, artist['artist_more_rect'], 0, key_only='Return')
            first.until(lambda s: s['page'].startswith('artist_tracks:') and s['items'] == 6)
            first.rpc('play', index=5)
            full = first.until(lambda s: s['index'] == 5 and s['queue'] == 6)
            assert full['queue_refs'] == [track['ref'] for track in TRACKS]
            checks.append('artist_keyboard_navigation_popular_five_and_full_order')
            first.rpc('pause')
            first.rpc('navigate', page='/api/nd/artists/fixture-artist')
            first.until(lambda s: s['artist_visible'])
            checks.append('album_artist_pointer_navigation_and_full_normal_track_list')
            for _ in range(3):
                first.rpc('navigate', page='/api/nd/albums/fixture-album')
                state = first.until(lambda s: not s['artist_visible'] and s['items'] == 6 and s['status']=='' and s['subtitle'].startswith('Fixture Artist')
                                    and s.get('page_cover_rect') and s['page_cover_rect'][2] == 140
                                    and s['navigation_motion']['progress'] is None)
                display.pointer(state, state['subtitle_rect'], 0)
                first.until(lambda s: s['artist_visible'])
            checks.append('repeated_album_artist_and_direct_artist_navigation_stays_alive')
            state = first.rpc()
            volume = state['volume_rect']
            assert volume[2] >= 100, volume
            display.pointer(state, volume, 0, hold_ms=1000)
            assert abs(first.rpc()['volume'] - 50) < 2, first.rpc()
            display.pointer(first.rpc(), volume, volume[2], hold_ms=1000)
            assert first.rpc()['volume'] >= 99, first.rpc()
            display.pointer(first.rpc(), volume, -volume[2], hold_ms=1000)
            assert first.rpc()['volume'] <= 1, first.rpc()
            display.pointer(first.rpc(), volume, 0, hold_ms=1000)
            midpoint = first.rpc()['volume']
            time.sleep(.3)
            assert abs(midpoint - 50) < 2 and abs(first.rpc()['volume'] - midpoint) < .01
            checks.append('volume_absolute_stationary_drag_both_bounds_and_release_outside')
            first.resize(960)
            fixture.fail('/api/nd/liked', True)
            first.rpc('navigate', page='likes')
            first.until(lambda s: 'Не удалось' in s['status'])
            captures.append(first.screenshot('backend-error'))
            fixture.fail('/api/nd/liked', False)
            first.rpc('navigate', page='likes')
            first.until(lambda s: s['status'] == '' and s['items'] == 6)
            checks.append('backend_failure_and_recovery')
            first.rpc('filter_list', text='track 2')
            assert first.rpc()['items'] == 1
            first.rpc('filter_list', text='no matching track')
            assert first.rpc()['items'] == 0
            first.rpc('filter_list', text='')
            assert first.rpc()['items'] == 6
            first.rpc('sort_list', index=2)
            first.rpc('navigate', page='/api/playlists/fixture-playlist')
            first.until(lambda s: s['items'] == 6 and s['list_sort'] == 0)
            first.rpc('navigate', page='likes')
            first.until(lambda s: s['items'] == 6 and s['list_sort'] == 2)
            first.rpc('sort_list', index=0)
            first.rpc('navigate', page='library')
            first.until(lambda s: s['artist_visible'] and s['items'] == 1)
            first.rpc('collection_view', index=1)
            first.until(lambda s: not s['artist_visible'] and s['collection_view'] == 1)
            first.rpc('navigate', page='playlists')
            first.until(lambda s: s['artist_visible'] and s['collection_view'] == 0)
            first.rpc('navigate', page='library')
            first.until(lambda s: not s['artist_visible'] and s['items'] == 1 and s['collection_view'] == 1)
            first.rpc('collection_view', index=0)
            first.rpc('navigate', page='artists')
            def artist_count_shown(state):
                return any(control['name'] == 'artist-album-count:/api/nd/artists/fixture-artist'
                           and control['text'] == '8 альбомов' for control in state['ux']['controls'])
            first.until(artist_count_shown)
            first.rpc('collection_view', index=1)
            first.until(lambda s: not s['artist_visible'] and artist_count_shown(s))
            first.rpc('collection_view', index=0)
            checks.append('artist_count_uses_catalog_in_grid_and_list')
            first.rpc('navigate', page='likes')
            first.until(lambda s: not s['artist_visible'] and s['items'] == 6 and s['status'] == '')
            checks.append('current_list_filter_and_per_section_sort_and_view')

            # A source that cannot be played yet shows the busy face and ignores clicks.
            prior_resolves = sum(r['path'] == '/api/listen' for r in requests)
            fixture.delays['/api/listen'] = 2
            fixture.delays['/fixture/audio.wav'] = 1.2
            started = time.monotonic()
            first.rpc('quick', kind='mix')
            pending = first.until(lambda s: s['resolving'] and 'Находим' in s['status'])
            assert pending['transport_face'] == {'loading': True, 'playing_shape': True, 'enabled': False}, pending['transport_face']
            pending = first.until(lambda s: s['player-loading-indicator'])
            loading = track_indicator(pending, 'loading-indicator')
            assert len(loading) == 1 and not track_indicator(pending, 'playing-level'), loading
            bx, by, bw, bh = pending['play_button_rect']
            lx, ly, lw, lh = pending['player-loading-indicator']
            assert abs(lx + lw / 2 - bx - bw / 2) <= 1 and abs(ly + lh / 2 - by - bh / 2) <= 1
            assert lx > bx and ly > by and lx + lw < bx + bw and ly + lh < by + bh
            display.pointer(pending, pending['play_button_rect'], 0)
            buffering = first.until(lambda s: not s['resolving'] and track_indicator(s, 'loading-indicator'))
            assert track_indicator(buffering, 'loading-indicator') == loading
            ready = first.until(lambda s: not s['resolving'] and s['playing'] and s['queue'] == 6
                                and s['transport_face']['enabled'] and not s['transport_face']['loading'])
            wave = track_indicator(ready, 'playing-level')
            assert wave == loading and not track_indicator(ready, 'loading-indicator'), wave
            assert ready['transport_face']['playing_shape'], ready['transport_face']
            assert sum(r['path'] == '/api/listen' for r in requests) == prior_resolves + 1
            checks.append('track_row_keeps_loader_through_source_resolution_and_replaces_it_with_wave')
            fixture.delays.clear()
            assert 'transport-expressive' not in ready['window_css_classes']
            assert ready['play_button_rect'][2] == 48
            first.rpc('motion', mode=2)
            def transport_widths(state):
                return tuple(state[name][2] for name in (
                    'player-previous-face', 'play_button_rect', 'player-next-face',
                ))

            def transport_gaps(state):
                previous = state['player-previous-face']
                play = state['play_button_rect']
                next_ = state['player-next-face']
                return (play[0] - previous[0] - previous[2], next_[0] - play[0] - play[2])

            for playing, rest_width, hover_widths, clicked_width in (
                (True, 64, (33, 74, 33), 48), (False, 48, (35, 55, 34), 64),
            ):
                display.pointer(first.rpc(), (2, 2, 0, 0), 0, hover_only=True)
                rest_widths = (38, rest_width, 38)
                rested = first.until(lambda s: transport_widths(s) == rest_widths)
                assert transport_gaps(rested) == (7, 7), transport_gaps(rested)
                for face, widths in (
                    ('player-previous-face', (44, rest_width - 6, 38)),
                    ('player-next-face', (38, rest_width - 6, 44)),
                ):
                    display.pointer(rested, rested[face], 0, hover_only=True)
                    side = first.until(lambda s: transport_widths(s) == widths)
                    assert transport_gaps(side) == (7, 7), transport_gaps(side)
                    assert side['paused'] != playing and side['index'] == rested['index']
                    display.pointer(side, (2, 2, 0, 0), 0, hover_only=True)
                    rested = first.until(lambda s: transport_widths(s) == rest_widths)
                display.pointer(rested, rested['play_button_rect'], 0, hover_only=True)
                hovered = first.until(lambda s: transport_widths(s) == hover_widths)
                assert all(abs(gap - 7) <= 1 for gap in transport_gaps(hovered)), transport_gaps(hovered)
                assert hovered['player-previous-face'][0] == rested['player-previous-face'][0]
                assert sum(hovered['player-next-face'][::2]) == sum(rested['player-next-face'][::2])
                assert hovered['paused'] != playing, hovered['transport_face']
                if isinstance(display, NativeDisplay):
                    x, y, w, h = hovered['play_button_rect']
                    # The outer edge remains clickable when the face shrinks under the pointer.
                    display.start_hold(hovered, x + w - 1, y + h / 2)
                    try:
                        held = first.until(lambda s: transport_widths(s) == rest_widths)
                        assert held['paused'] != playing, held['transport_face']
                        assert held['play_hit_rect'] == rested['play_hit_rect']
                    finally:
                        display.end_hold()
                else:
                    display.pointer(hovered, hovered['play_button_rect'], 0, click_only=True)
                clicked_widths = (38, clicked_width, 38)
                first.until(lambda s: s['paused'] == playing and transport_widths(s) == clicked_widths)
                time.sleep(.25)
                assert transport_widths(first.rpc()) == clicked_widths
            first.rpc('pause')
            first.assert_paused_stable()
            paused = first.until(lambda s: s['play_button_rect'][2] == 48)
            assert paused['transport_face'] == {'loading': False, 'playing_shape': False, 'enabled': True}, paused['transport_face']
            first.rpc('motion', mode=1)
            checks.append('transport_controls_share_hover_width_preserve_spacing_and_restore_on_click')
            report['resolve_and_pause_seconds'] = round(time.monotonic() - started, 3)

            fixture.fail('/fixture/audio.wav', True)
            first.rpc('quick', kind='mix')
            failed = first.until(lambda s: 'Ошибка воспроизведения' in s['status']
                                 and s['progress-status'] and s['progress-status'][1] > 0
                                 and all(abs(actual - expected) <= 1 for actual, expected
                                         in zip(status_insets(s), (24, 20))))
            assert not failed['playing'] and failed['queue'] == 6
            check_status_insets(failed)
            captures.append(first.screenshot('audio-error'))
            fixture.fail('/fixture/audio.wav', False)
            first.until(lambda s: not s['status'] and s['progress-status'] is None, timeout=7)
            checks.append('status_message_hides_after_idle_timeout')
            display.pointer(failed, failed['play_button_rect'], 0)
            first.until(lambda s: s['playing'] and s['position'] > .5)
            checks.append('play_retries_failed_audio_without_losing_queue')
            first.rpc('quick', kind='mix')
            first.until(lambda s: s['queue'] == 6 and s['playing'] and s['position'] > .5)
            checks.append('fixture_decode_position_advances')
            first.rpc('pause')
            first.assert_paused_stable()
            paused = first.rpc()
            checks.append('pause_stops_position')
            first.resize(1920,1080)
            liked=first.until(lambda s:s['canonical_ref'] and s['mini_like_color']==s['primary'])
            display.pointer(liked,liked['mini_title_rect'],0)
            album=first.until(lambda s:s['page']=='/api/nd/albums/fixture-album' and s['items']==6 and s['status']=='')
            checks.append('filled_player_heart_uses_accent_and_title_opens_album')
            rect=album['main_list_rect'];row=[rect[0]+5,rect[1]+5,rect[2]-10,48]
            display.pointer(album,row,180,dy=75,hold_ms=200,button='right')
            retained=first.until(lambda s:s['context_origins']>0)
            captures.append(first.screenshot('context-origin-hover'))
            display.pointer(retained,row,0,key_only='Escape')
            first.until(lambda s:s['context_origins']==0)
            display.pointer(first.rpc(),row,0,key_only='Tab')
            first.until(lambda s:s['keyboard_navigation'])
            checks.append('context_origin_retained_until_escape_and_keyboard_focus')
            first.resize(800)
            first.rpc('panel_tab', tab='queue')
            first.until(lambda s: s['panel_tab'] == 'queue' and not s['sidebar_open'] and s['sidebar_width'] <= 1
                        and s['panel_width'] >= 260 and len(s['track_titles']) == 6
                        and all(not row['ellipsized'] for row in s['track_titles']))
            checks.append('narrow_queue_preserves_readable_track_titles')
            # Positional duplicates and the user/source boundary update live.
            first.rpc('enqueue', index=3)
            first.rpc('enqueue', index=4)
            first.rpc('enqueue', index=3)
            first.rpc('enqueue', index=5, next=True)
            q = first.rpc()
            assert q['queue_refs'][1:5] == ['nd:fixture-6','nd:fixture-4','nd:fixture-5','nd:fixture-4'], q
            assert q['user_queue_end'] == 4 and q['queue'] == 10, q
            checks.append('user_queue_append_next_duplicates_live')
            first.resize(1920,1080)
            q = first.until(lambda s: len(s['queue_rows']) == 10)
            assert all(row['height'] >= 64 and row['title_link']
                       and row['artist_link'] and not row['has_album'] and not row['title_ellipsized']
                       and not row['artist_ellipsized'] for row in q['queue_rows']), q['queue_rows']
            source = next(r for r in q['queue_rows'] if r['index']==2)
            target = next(r for r in q['queue_rows'] if r['index']==6)
            rect = [source['x']+8,source['y'],44,source['height']]
            display.pointer(q,rect,0,dy=target['y']+2-source['y']-source['height']/2,hold_ms=200)
            moved = q['queue_refs'].copy()
            moved.insert(5,moved.pop(2))
            dropped = first.until(lambda s:s['queue_refs']==moved and s['user_queue_end']==3)
            if all(r['ready'] for r in q['ux']['queue_art']):
                assert all(r['ready'] for r in dropped['ux']['queue_art'])
            assert [r['row'] for r in dropped['ux']['queue_art'] if r['boundary']] == ['queue-row-4']
            first.rpc('queue_move',**{'from':5,'to':2})
            first.until(lambda s:s['queue_refs']==q['queue_refs'] and s['user_queue_end']==4)
            checks.append('physical_queue_insertion_across_boundary_reversible')
            for offset in (-12, 12):
                rect = [source['x']+80, source['y']+offset, 12, source['height']]
                display.pointer(q, rect, 0, dy=target['y']+2-source['y']-source['height']/2-offset, hold_ms=200)
                dropped = first.until(lambda s: s['queue_refs']==moved and s['user_queue_end']==3)
                assert dropped['page']==q['page'] and dropped['artist_visible']==q['artist_visible']
                first.rpc('queue_move', **{'from':5,'to':2})
                first.until(lambda s: s['queue_refs']==q['queue_refs'] and s['user_queue_end']==4)
            checks.append('queue_drag_from_title_and_artist_without_navigation')
            first.rpc('shuffle')
            shuffled=first.rpc()
            assert shuffled['queue_refs'][:5] == q['queue_refs'][:5], shuffled
            first.rpc('shuffle')
            assert first.rpc()['queue_refs']==q['queue_refs']
            checks.append('shuffle_keeps_user_queue_and_duplicate_positions')
            first.resize(800)

            # Reset the source explicitly for the existing reorder regression.
            first.rpc('quick', kind='mix')
            first.until(lambda s: s['queue'] == 6 and s['index'] == 0)
            first.rpc('pause')
            paused = first.rpc()
            old = paused['queue_refs']
            first.rpc('queue_move', **{'from': 1, 'to': 3})
            expected = old.copy()
            expected.insert(2, expected.pop(1))
            first.until(lambda s: s['queue_refs'] == expected)
            checks.append('future_queue_reorder')
            captures.append(first.screenshot('queue'))
            first.rpc('close_panel')
            first.until(lambda s: s['sidebar_open'] and s['library_active'] and not s['details']
                        and s['panel_width'] <= 1 and s['content_right'] >= s['width']-16)
            checks.append('close_queue_restores_library')
            captures.append(first.screenshot('library-restored'))
            first.rpc('panel_tab', tab='queue')
            first.until(lambda s: not s['sidebar_open'] and s['sidebar_width'] <= 1)
            first.rpc('library_toggle')
            first.until(lambda s: s['sidebar_open'] and not s['details'] and s['panel_width'] <= 1)
            checks.append('library_button_switches_from_queue')
            first.rpc('library_toggle')
            first.until(lambda s: not s['sidebar_open'] and not s['details'])
            first.rpc('panel_tab', tab='queue')
            first.until(lambda s: s['details'])
            first.rpc('close_panel')
            first.until(lambda s: not s['sidebar_open'] and not s['details'] and s['panel_width'] <= 1)
            checks.append('explicitly_hidden_library_stays_hidden')
            first.rpc('library_toggle')
            first.until(lambda s: s['sidebar_open'])
            first.rpc('panel_tab', tab='queue')
            first.resize(1280)
            first.until(lambda s: s['sidebar_open'] and s['details'] and s['sidebar_width'] >= 230
                        and len(s['track_titles']) == 6 and all(not row['ellipsized'] for row in s['track_titles']))
            captures.append(first.screenshot('queue-wide'))
            checks.append('wide_window_shows_both_panels')
            first.resize(800)
            first.until(lambda s: not s['sidebar_open'] and s['sidebar_width'] <= 1 and s['details'])
            checks.append('resize_back_to_narrow_keeps_requested_queue')
            first.rpc('motion', mode=0)
            first.rpc('close_panel')
            first.until(lambda s: s['sidebar_open'] and not s['details'] and s['panel_width'] <= 1)
            first.rpc('panel_tab', tab='queue')
            first.until(lambda s: not s['sidebar_open'] and s['sidebar_width'] <= 1 and s['details'])
            checks.append('panel_switching_with_motion_off')
            first.rpc('motion', mode=1)
            for tab in ['history', 'now', 'queue']:
                first.rpc('panel_tab', tab=tab)
                first.until(lambda s: s['panel_tab'] == tab)
            checks.append('panel_tabs')
            first.rpc('next')
            first.until(lambda s: s['index'] == 1 and s['canonical_ref'] == expected[1] and s['playing'])
            first.rpc('pause')
            first.until(lambda s: s['paused'])
            checks.append('next_uses_reordered_queue')
            first.rpc('seek', position=10)
            first.until(lambda s: abs(s['position']-10) < 1)
            checks.append('fixture_seek')
            listens = [x['query']['ref'][0] for x in requests if x['path'] == '/api/listen']
            assert listens[-2:] == [TRACKS[0]['ref'], expected[1]], listens
            checks.append('backend_resolves_expected_queue_identity')
            first.resize(1440)
            first.until(lambda state: state['sidebar_open'] and state['details'] and state['sidebar_width'] == 256 and state['panel_width'] == 296)
            display.drag(first.rpc(), 'left', 64)
            widened = first.until(lambda state: state['chrome']['sidebar_preferred'] == 304 and state['sidebar_width'] >= 300)
            display.drag(first.rpc(), 'right', -56)
            first.until(lambda state: state['chrome']['right_preferred'] == 336 and state['panel_width'] >= 332)
            saved = json.loads((first.root/'settings.json').read_text())
            assert saved['sidebar_width'] == 304 and saved['right_panel_width'] == 336, saved
            checks.append('physical_pointer_drags_resize_both_sides_and_save_widths')
            first.rpc('resize_panel', side='left', dx=-10000)
            first.until(lambda state: state['chrome']['sidebar_preferred'] == 200)
            first.rpc('resize_panel', side='right', dx=10000)
            first.until(lambda state: state['chrome']['right_preferred'] == 240)
            checks.append('resize_minimums_enforced')
            first.rpc('resize_panel', side='left', dx=40)
            first.rpc('resize_panel', side='right', dx=-40)
            first.until(lambda state: state['chrome']['sidebar_preferred'] == 240 and state['chrome']['right_preferred'] == 280)
            for tab, title in [('now', 'Сейчас играет'), ('queue', 'Очередь'), ('history', 'История')]:
                first.rpc('panel_tab', tab=tab)
                first.until(lambda state: state['chrome']['panel_button_active'] and title in state['chrome']['panel_button_tip'])
                first.rpc('panel_toggle')
                first.until(lambda state: not state['details'] and not state['chrome']['panel_button_active'])
                first.rpc('panel_toggle')
                first.until(lambda state: state['details'] and state['panel_tab'] == tab and state['chrome']['panel_button_active'])
            first.until(lambda state: state['panel_width'] >= 280)
            display.click_panel(first.rpc())
            first.until(lambda state: not state['details'] and not state['chrome']['panel_button_active'])
            display.click_panel(first.rpc())
            first.until(lambda state: state['details'] and state['panel_tab'] == 'history')
            checks.append('physical_header_click_still_activates_outside_resize_edges')
            checks.append('single_panel_button_tracks_tab_and_toggles_last_section')
            first.until(lambda state: state['chrome']['panel_opacity'] >= .99)
            compact = first.rpc()['chrome']
            assert compact['top'] <= 64 and 90 <= compact['bottom'] <= 106 and compact['panel_button_height'] <= 40, compact
            report['chrome_pixels'] = compact
            checks.append('compact_top_and_bottom_bars')
            first.resize(1920,1080)
            first.rpc('navigate', page='home')
            hd = first.until(lambda s: s['width'] == 1920 and s['height'] == 1080)
            cover,text=hd['player_alignment']
            assert abs(cover[1]+cover[3]/2-text[1]-text[3]/2) < 1.5, hd['player_alignment']
            for name in ('player-progress', 'timeline_rect', 'play_button_rect'):
                x, _, width, _ = hd[name]
                assert abs(x + width / 2 - hd['width'] / 2) <= 1, (name, hd[name])
            lx, ly, _, lh = hd['player-like']
            assert 0 <= lx - text[0] - text[2] <= 12
            assert abs(ly + lh / 2 - text[1] - text[3] / 2) <= 1
            display.pointer(hd, hd['settings-button'], 0)
            settings = first.until(lambda s: s['settings_visible'] and s['settings_button_tonal'])
            display.pointer(settings, settings['settings-button'], 0)
            first.until(lambda s: s['page'] == 'home' and not s['settings_button_tonal'])
            first.rpc('fixture_click_settings', widget='history-forward')
            first.until(lambda s: s['page'] == 'settings' and s['settings_button_tonal'])
            first.rpc('history_back')
            hd = first.until(lambda s: s['page'] == 'home' and not s['settings_button_tonal'])
            checks.append('physical_settings_click_tonal_until_navigation_and_centered_transport')
            captures.append(first.screenshot('full-hd-home'))
            first.rpc('navigate', page='likes')
            first.until(lambda s: s['items'] == 6)
            captures.append(first.screenshot('full-hd-library'))
            first.rpc('panel_tab',tab='now')
            captures.append(first.screenshot('full-hd-now'))
            report['full_hd'] = {'client': [hd['width'],hd['height']], 'scale':1,
                                 'backend':'X11 / Cairo' if isinstance(display, NativeDisplay) else 'Broadway'}
            smaps = Path(f'/proc/{first.app.pid}/smaps_rollup').read_text()
            report['client_memory_kib'] = {line.split(':')[0]:int(line.split()[1]) for line in smaps.splitlines() if line.startswith(('Rss:','Pss:'))}
            report['client_memory_kib']['pid'] = first.app.pid
            report['client_memory_kib']['scenario'] = report['build_profile']+' client after navigation/playback; backend/browser excluded'
            report['full_hd_under_200mb'] = report['client_memory_kib']['Rss'] * 1024 < 200_000_000
            stat = lambda: sum(int(v) for v in Path(f'/proc/{first.app.pid}/stat').read_text().split()[13:15])
            cpu_start, wall_start = stat(), time.monotonic()
            time.sleep(3)
            report['client_idle_cpu_percent'] = round((stat()-cpu_start)/os.sysconf('SC_CLK_TCK')/(time.monotonic()-wall_start)*100,2)
            checks.append('full_hd_actual_geometry_and_client_memory')
            for mode in [2,0,1]:
                first.rpc('motion',mode=mode)
                for tab in ['queue','now','history','queue','now']:
                    first.rpc('panel_tab',tab=tab)
                first.until(lambda s:s['panel_tab']=='now' and s['chrome']['panel_opacity'] >= .99)
                captures.append(first.screenshot(f'full-hd-rapid-motion-{mode}'))
            checks.append('rapid_panel_switches_standard_expressive_reduced_motion')


            captures.append(first.screenshot('resizable-panels'))
            first.resize(800)
            first.until(lambda state: not state['sidebar_open'] and state['sidebar_width'] <= 1)
            first.rpc('resize_panel', side='right', dx=-10000)
            narrow = first.until(lambda state: state['chrome']['right_preferred'] <= 312 and state['content_width'] >= 432 and all(not row['ellipsized'] for row in state['track_titles']))
            report['narrow_resize_pixels'] = {key: narrow[key] for key in ['width', 'content_width', 'panel_width', 'sidebar_width']}
            checks.append('resize_maximum_preserves_narrow_content')
            captures.append(first.screenshot('compact-narrow'))
            # A second independent instance must start while the first remains controllable.
            second = Instance(output, 2, base)
            instances.append(second)
            second.until(lambda s: s['title'] == 'Главная' and s['status'] == '')
            assert first.app.pid != second.app.pid
            assert second.rpc()['queue'] == 0
            assert first.rpc()['queue_refs'] == expected
            assert first.socket.stat().st_ino != second.socket.stat().st_ino
            checks.append('two_instances_have_independent_ipc_and_queue')
            second.resize(1920,1080)
            second.rpc('fixture_focus', widget='catalog-search')
            second.rpc('search',query='all')
            second.until(lambda s: any(r['path']=='/api/search' and r['query'].get('q')==['all']
                                       and 'local_only' not in r['query'] for r in requests))
            second.until(lambda s: second.rpc(probe_widget='search-suggestions')['widget_rect'])
            state = second.rpc()
            assert state['page'] == 'home'
            down = 'Down' if isinstance(display, NativeDisplay) else 'ArrowDown'
            display.pointer(state, [2, 2, 4, 4], 0, key_only=down)
            display.pointer(state, [2, 2, 4, 4], 0, key_only='Escape')
            second.until(lambda s: not second.rpc(probe_widget='search-suggestions')['widget_rect'])
            state = second.rpc()
            assert state['page'] == 'home' and state['search_query'] == 'all' and not state['search_focused']
            second.rpc('fixture_focus', widget='catalog-search')
            display.pointer(state, [2, 2, 4, 4], 0, key_only='Return')
            second.until(lambda s:s['page']=='search:all' and s['items']==8 and s['status']=='')
            checks.append('keyboard_search_suggestions_dismiss_and_submit')
            second.until(lambda s:any(r['path']=='/fixture/cover.png' and r['query'].get('id')==['9000'] for r in requests))
            assert second.rpc()['search_sections']
            captures.append(second.screenshot('full-hd-sectioned-search'))
            second.rpc('fixture_focus', widget='catalog-search')
            for _ in range(80):
                search_state = second.rpc()
                if any(control['focused'] and control['text'] == 'Fixture Track 1'
                       and 'media-link' in control['classes']
                       and control['rect'] and control['rect'][1] < search_state['height'] - search_state['chrome']['bottom']
                       for control in search_state['ux']['controls']):
                    break
                display.pointer(search_state, [2, 2, 4, 4], 0, key_only='Tab')
            else:
                raise AssertionError('Tab never reached the search result track link')
            display.pointer(search_state, [2, 2, 4, 4], 0, key_only='Return')
            second.until(lambda s: s['page'] == '/api/nd/albums/fixture-album' and s['items'] == 6)
            checks.append('keyboard_search_track_link_opens_exact_album')
            second.rpc('navigate', page='search:all')
            second.until(lambda s: s['items'] == 8 and s['status'] == '')
            second.rpc('search_options',scope=0,kind=4)
            second.until(lambda s:s['items']==1 and s['status']=='')
            second.rpc('search_options',scope=1,kind=0)
            second.until(lambda s:s['items']==2 and s['status']=='')
            assert any(r['path']=='/api/search/providers' and r['query'].get('group')==['sources'] for r in requests)
            second.rpc('search_options',scope=2,kind=0)
            second.until(lambda s:s['items']==2 and s['status']=='')
            assert any(r['path']=='/api/search/providers' and r['query'].get('group')==['reuploads'] for r in requests)
            checks.append('search_catalog_types_library_provider_and_reupload_scopes')
            second.rpc('search_options',scope=0,kind=0)
            second.rpc('navigate',page='/api/playlists/large')
            second.until(lambda s:s['items']==300 and s.get('list_scroll') and s['list_scroll'][1]>10000)
            second.rpc('scroll_list',fraction=.5)
            second.until(lambda s:s['list_scroll'][0]>5000 and s['covers_pending']==0 and any(r['path']=='/fixture/cover.png' and 130<int(r['query'].get('id',['0'])[0])<180 for r in requests))
            captures.append(second.screenshot('full-hd-artwork-middle'))
            start=second.rpc()
            display.pointer(start,start['main_list_rect'],0,dy=140,hold_ms=700,button='middle',escape_after=True,release_before_move=True)
            after=second.rpc()
            assert after['list_scroll'][0] > start['list_scroll'][0]+10, (start['list_scroll'],after['list_scroll'])
            time.sleep(.25)
            assert abs(second.rpc()['list_scroll'][0]-after['list_scroll'][0])<2
            checks.append('middle_click_autoscroll_release_motion_and_escape')
            start = second.rpc()
            display.pointer(start, start['main_list_rect'], 0, dy=145, hold_ms=400, button='middle')
            released = second.rpc()
            assert released['list_scroll'][0] > start['list_scroll'][0] + 10
            time.sleep(.25)
            assert abs(second.rpc()['list_scroll'][0] - released['list_scroll'][0]) < 2
            assert not any(c['name'] == 'autoscroll-marker' for c in released['ux']['controls'])
            checks.append('middle_hold_motion_stops_on_release')
            for edge in [0, 1]:
                second.rpc('scroll_list', fraction=edge)
                time.sleep(.4)
                start = second.rpc()
                display.pointer(start, start['main_list_rect'], 0, dy=140 if edge else -140,
                                hold_ms=350, button='middle')
                end = second.rpc()
                offset, total, page = end['list_scroll']
                assert abs(offset - edge * (total - page)) < 2
                assert not any(c['name'] == 'autoscroll-marker' for c in end['ux']['controls'])
            checks.append('middle_hold_stops_at_both_list_edges')
            for fraction in [.95,.1,.7,.3,.99]:
                second.rpc('scroll_list',fraction=fraction)
                target=int(fraction*286)
                second.until(lambda s:s['covers_pending']==0 and any(r['path']=='/fixture/cover.png' and abs(int(r['query'].get('id',['0'])[0])-target)<20 for r in requests))
            assert second.rpc()['cover_cache_count'] <= 80
            assert any(r['path']=='/fixture/cover.png' and int(r['query'].get('id',['0'])[0])>100 for r in requests)
            smaps=Path(f'/proc/{second.app.pid}/smaps_rollup').read_text()
            report['large_list_client_memory_kib']={line.split(':')[0]:int(line.split()[1]) for line in smaps.splitlines() if line.startswith(('Rss:','Pss:'))}
            report['large_list_under_200mb'] = report['large_list_client_memory_kib']['Rss'] * 1024 < 200_000_000
            saved_scroll = second.rpc()['list_scroll'][0]
            second.rpc('navigate', page='home')
            second.until(lambda s: s['page'] == 'home' and s['status'] == '')
            second.rpc('history_back')
            second.until(lambda s: s['page'] == '/api/playlists/large' and s['items'] == 300
                         and abs(s['list_scroll'][0] - saved_scroll) < 60)
            checks.append('large_list_direct_middle_artwork_cache_and_restore_anchor')
            second.rpc('download_index',index=0)
            second.until(lambda s: second.rpc(probe_widget='download-confirm')['widget_rect'])
            second.rpc('fixture_click_settings', widget='download-confirm')
            second.until(lambda s:'часть дополнительных данных' in s['status'])
            folders=list((second.root/'downloads').iterdir())
            assert len(folders)==1 and (folders[0]/'track.json').exists() and (folders[0]/'cover.img').exists()
            second.rpc('preferences')
            second.rpc('fixture_select_settings', widget='settings-sections', index=7)
            second.until(lambda s: s.get('settings-sections') == 7)
            sample = second.until(lambda s: (s.get('lyrics_preview') or {}).get('loaded'))['lyrics_preview']
            assert not sample['live']
            second.rpc('fixture_select_settings', widget='pref-lyrics_camera', index=0)
            second.rpc('fixture_select_settings', widget='pref-lyrics_camera', index=2)
            second.rpc('fixture_select_settings', widget='pref-lyrics_camera', index=1)
            second.until(lambda s: (s.get('lyrics_preview') or {}).get('scroll', 0.) > sample['scroll'] + 35.)
            checks.append('lyrics_settings_scroll_the_full_sample_and_switch_camera_modes')
            second.rpc('fixture_select_settings', widget='pref-lyrics_alignment', index=0)
            second.rpc('fixture_select_settings', widget='pref-lyrics_alignment', index=1)
            second.rpc('fixture_value_setting', widget='pref-lyrics_size_px', value=32.)
            second.rpc('fixture_value_setting', widget='pref-lyrics_spacing_ratio', value=1.1)
            second.rpc('fixture_toggle_setting', widget='pref-lyrics_follow', enabled=False)
            second.rpc('fixture_select_settings', widget='pref-lyrics_animation', index=1)
            second.rpc('fixture_select_settings', widget='pref-lyrics_animation', index=0)
            second.rpc('fixture_select_settings', widget='pref-lyrics_word_animation', index=1)
            check_lyrics_provider_order(second)
            second.rpc('fixture_toggle_setting', widget='pref-lyrics_in_player', enabled=False)
            second.rpc('fixture_toggle_setting', widget='pref-lyrics_live_in_player', enabled=True)
            second.rpc('fixture_toggle_setting', widget='pref-lyrics_soft_focus', enabled=True)
            second.until(lambda s: not s['player_lyrics_visible'])
            prefs = json.loads((second.root/'settings.json').read_text())
            assert (prefs['lyrics_animation'], prefs['lyrics_provider_first']) == (2, 1)
            assert prefs['lyrics_word_animation'] == 1
            assert (prefs['lyrics_alignment'], prefs['lyrics_size_px'], prefs['lyrics_spacing_ratio'], prefs['lyrics_follow']) == (1, 32, 1.1, False)
            captures.append(second.screenshot('settings-lyrics-center-large'))
            second.rpc('history_back')
            second.until(lambda s: s['page'] == '/api/playlists/large' and s['items'] == 300)
            (folders[0]/'lyrics.lrc').write_text(
                '[00:00.00]Lyrics by: Fixture Credits\n'
                '[00:00.00]<00:00.00>Saved <00:01.00>fixture <00:02.00>lyrics<00:03.00>\n'
                '[00:13.00]Second offline line\n[00:15.00]Third line\n'
                '[00:19.00]Fourth line\n[00:22.00]Fifth line\n'
                '[00:24.00]Sixth line\n[00:27.00]Seventh line\n'
                '[00:31.00]Eighth line\n[00:36.00]Ninth line\n')
            second.rpc('play', index=0)
            second.until(lambda s: s['playing'] and s['duration'] >= 4
                         and s['player_live_lyrics_visible'])
            second.rpc('pause')
            second.rpc('seek', position=3.5)
            second.until(lambda s: s['paused'] and abs(s['position'] - 3.5) < .15)
            assert second.rpc()['player_live_lyrics_visible'], 'preview disappeared between phrases'
            assert second.rpc()['now_lyrics']['state'] == 'line'
            second.rpc('seek', position=6.)
            gap = second.until(lambda s: s['now_lyrics']['state'] == 'gap')
            assert not gap['now_lyrics']['animation_running'], gap['now_lyrics']
            second.rpc('seek', position=.55)
            second.until(lambda s: s['paused'] and abs(s['position'] - .55) < .15)
            (folders[0]/'lyrics.lrc').unlink()
            second.rpc('details_index',index=0)
            second.until(lambda s:s['reader_inline'] and s.get('lyrics') and s['lyrics']['synced']
                         and s['lyrics']['line_count'] == 9 and s['lyrics'].get('label_alignment') == .5)
            second.until(lambda s: s['lyrics'].get('active_index') == 0
                         and s['lyrics'].get('max_blur', 0) > 1 and s['player_live_lyrics_visible']
                         and 0 < s['lyrics'].get('highlight_glyph', 0) < len('Saved '))
            assert second.rpc()['lyrics']['sync_visible']
            second.rpc('fixture_click_settings', widget='lyrics-sync')
            following = second.until(lambda s: s['lyrics']['follow'] and not s['lyrics']['sync_visible'])
            if isinstance(display, NativeDisplay):
                display.pointer(following, following['lyrics']['viewport_rect'], 0,
                                dy=95, hold_ms=450, button='middle')
                nested = second.until(lambda s: not s['lyrics']['follow'] and s['lyrics']['sync_visible']
                                      and s['lyrics']['scroll'] > following['lyrics']['scroll'])
                assert abs(nested['list_scroll'][0] - following['list_scroll'][0]) < 2
                assert not any(c['name'] == 'autoscroll-marker' for c in nested['ux']['controls'])
                checks.append('middle_hold_scrolls_only_nested_lyrics_and_stops_follow')
                second.rpc('fixture_click_settings', widget='lyrics-sync')
                following = second.until(lambda s: s['lyrics']['follow'] and not s['lyrics']['sync_visible'])
                display.wheel(following, following['lyrics']['viewport_rect'], down=True)
                second.until(lambda s: not s['lyrics']['follow'] and s['lyrics']['sync_visible'] and s['lyrics']['scroll'] > 0)
                checks.append('real_wheel_smooths_lyrics_and_restores_follow_icon')
                scrollbar = second.rpc()['lyrics']['scrollbar_rect']
                if scrollbar and scrollbar[2] > 0 and scrollbar[3] > 48:
                    x, y, w, h = scrollbar
                    display.start_hold(following, x+w/2, y+h*.45)
                    try:
                        second.until(lambda s: s['lyrics']['scrollbar_dragging'])
                        captures.append(second.screenshot('lyrics-scrollbar-drag'))
                    finally:
                        display.end_hold()
                    checks.append('lyrics_scrollbar_enters_drag_state_with_real_pointer')
            second.rpc('fixture_click_settings', widget='reader-expand')
            expanded_lyrics = second.until(lambda s: s['reader']['expanded']
                                           and s['lyrics']['lyric_column_width'] <= 780
                                           and s['lyrics']['viewport_width'] > s['lyrics']['lyric_column_width'])
            assert not expanded_lyrics['reader']['fullscreen']
            vx, _, vw, _ = expanded_lyrics['lyrics']['viewport_rect']
            sx, _, sw, _ = expanded_lyrics['lyrics']['scrollbar_rect']
            assert sw > 0 and abs((sx + sw) - (vx + vw)) <= 2
            assert second.rpc(probe_widget='reader-lyrics-toolbar')['widget_rect']
            assert second.rpc(probe_widget='reader-lyrics-retry')['widget_rect'] is None
            captures.append(second.screenshot('expanded-lyrics'))
            second.rpc('seek', position=1.65)
            second.until(lambda s: s['lyrics'].get('highlight_glyph', 0) > len('Saved '))
            second.rpc('close_dialogs')
            checks.append('settings_lyrics_font_spacing_and_alignment_reach_the_lyrics_view')
            checks.append('now_playing_lyrics_preload_and_stay_visible_during_a_gap')
            checks.append('word_timed_karaoke_tracks_audio_after_seek_and_first_provider_persists')
            (folders[0]/'lyrics.txt').write_text('Saved plain lyrics\nSecond plain line\n')
            second.rpc('details_index',index=0)
            second.until(lambda s:s.get('lyrics') and not s['lyrics']['synced'] and s['lyrics']['line_count']==2)
            second.rpc('fixture_click_settings', widget='reader-lyrics-edit')
            second.until(lambda _: second.rpc(probe_widget='reader-lyrics-editor-text')['widget_rect'])
            manual = '[00:00.00]First edited line\n[00:02.00]Second edited line'
            second.rpc('fixture_text_setting', widget='reader-lyrics-editor-text', text=manual)
            second.rpc('fixture_click_settings', widget='reader-lyrics-save')
            second.until(lambda s: s.get('lyrics') and s['lyrics']['synced'] and s['lyrics']['active_index'] == 0)
            prefs = json.loads((second.root/'settings.json').read_text())
            playing_ref = second.rpc()['canonical_ref']
            assert prefs['track_custom_lyrics'][playing_ref] == manual
            second.rpc('close_dialogs')
            second.until(lambda s: not s['reader_inline'])
            second.rpc('details_index', index=0)
            second.until(lambda s: s.get('lyrics') and s['lyrics']['synced'] and s['lyrics']['active_index'] == 0)
            second.rpc('fixture_click_settings', widget='reader-lyrics-edit')
            second.until(lambda _: second.rpc(probe_widget='reader-lyrics-remove')['widget_rect'])
            second.rpc('fixture_click_settings', widget='reader-lyrics-remove')
            second.until(lambda s: s.get('lyrics') and not s['lyrics']['synced'] and s['lyrics']['line_count'] == 2)
            second.rpc('close_dialogs')
            second.until(lambda s: not s['reader_inline'])
            second.rpc('preferences')
            second.rpc('fixture_select_settings', widget='settings-sections', index=7)
            second.until(lambda s: s.get('settings-sections') == 7)
            second.rpc('fixture_toggle_setting', widget='pref-lyrics_in_player', enabled=True)
            second.until(lambda s: s['player_lyrics_visible'])
            second.rpc('history_back')
            second.until(lambda s: s['page'] == '/api/playlists/large')
            second.rpc('fixture_click_settings', widget='player-lyrics')
            reader = second.until(lambda s: s.get('reader') and s['reader']['presence'] == 1.
                                  and s.get('lyrics', {}).get('tab') == 'lyrics'
                                  and s['lyrics'].get('line_count') == 2)
            x, _, w, _ = reader['reader']['bounds']
            assert w > 500 and abs(x + w / 2 - reader['width'] / 2) <= 2, reader['reader']
            assert second.rpc(probe_widget='reader-lyrics-search')['widget_rect'] is None
            assert second.rpc(probe_widget='reader-lyrics-offset')['widget_rect'] is None
            pencil = second.rpc(probe_widget='reader-lyrics-edit')['widget_rect']
            assert pencil and pencil[2] <= 40, pencil
            second.rpc('fixture_click_settings', widget='reader-lyrics-actions')
            second.until(lambda _: second.rpc(probe_widget='reader-lyrics-copy')['widget_rect'])
            second.rpc('fixture_click_settings', widget='reader-lyrics-copy')
            second.until(lambda _: second.rpc(probe_widget='reader-lyrics-copy')['widget_rect'] is None)
            second.rpc('fixture_click_settings', widget='reader-lyrics-edit')
            second.until(lambda _: second.rpc(probe_widget='reader-lyrics-editor-text')['widget_rect'])
            second.rpc('fixture_click_settings', widget='reader-lyrics-edit')
            second.until(lambda _: second.rpc(probe_widget='reader-lyrics-editor-text')['widget_rect'] is None)
            second.rpc('fixture_click_settings', widget='reader-lyrics-edit')
            second.until(lambda _: second.rpc(probe_widget='reader-lyrics-editor-text')['widget_rect'])
            timed = ('<tt xmlns:ttm="http://www.w3.org/ns/ttml#metadata"><body><div>'
                     '<p begin="0s" end="3s"><span begin="0s" end="3s">Lead voice</span>'
                     '<span ttm:role="x-bg" begin="0.5s" end="1.75s">'
                     '<span begin="0.5s" end="1.75s">Backing voice</span></span></p>'
                     '<p begin="12s" end="16s">The next line is long enough to wrap across the reader '
                     'so the line height and the gap between two cues can be checked separately.</p></div></body></tt>')
            second.rpc('fixture_text_setting', widget='reader-lyrics-editor-text', text=timed)
            second.rpc('fixture_click_settings', widget='reader-lyrics-save')
            second.until(lambda s: s['lyrics']['synced'])
            second.rpc('seek', position=1.0)
            second.until(lambda s: s['lyrics'].get('backing_active') and s['lyrics'].get('backing_highlight'))
            second.rpc('seek', position=2.2)
            second.until(lambda s: s['lyrics'].get('backing_active') is False
                         and s['lyrics'].get('backing_highlight') is False)
            second.until(lambda s: s['lyrics']['sync_visible'])
            second.rpc('fixture_click_settings', widget='lyrics-sync')
            second.rpc('seek', position=5.0)
            second.until(lambda s: s['lyrics'].get('gap_painted') and s['lyrics'].get('active_index') is None
                         and abs(s['lyrics']['focus_screen_y'] - s['lyrics']['viewport_anchor']) < 2.)
            captures.append(second.screenshot('lyrics-instrumental-gap'))
            second.rpc('seek', position=12.5)
            second.until(lambda s: s['lyrics'].get('active_index') == 1
                         and abs(s['lyrics']['focus_screen_y'] - s['lyrics']['viewport_anchor']) < 2.
                         and s['lyrics'].get('focus_wrapped')
                         and abs((s['lyrics'].get('neighbor_gap') or 0.) - 16.) < 1.)
            captures.append(second.screenshot('track-reader-lyrics'))
            second.rpc('close_dialogs')
            second.until(lambda s: not s['reader_inline'])
            checks.append('explicit_download_companions_partial_failure_and_saved_synced_and_plain_lyrics_offline')
            checks.append('main_lyrics_reader_editor_backing_vocals_and_animated_gap')

            second.rpc('clear_fixture_playback')
            second.rpc('navigate',page='likes')
            second.until(lambda s:s['items']==6)
            second.rpc('preferences')
            second.rpc('fixture_select_settings', widget='settings-sections', index=0)
            second.rpc('fixture_select_settings', widget='pref-progress_status', index=0)
            second.rpc('history_back')
            second.until(lambda s: s['page'] == 'likes' and s['items'] == 6)
            fixture.delays['/api/wave/start'] = .6
            second.rpc('toggle_play')
            loading = second.until(lambda s: s['page'] == 'likes' and s['wave_tuning_pending'])
            assert loading['items'] == 6 and loading['progress-status'] is None, loading
            checks.append('empty_play_keeps_current_collection_and_reports_wave_pending')
            wave = second.until(lambda s: s['wave_id'] and s['queue'] - s['index'] - 1 >= 15
                                and s['playing'])
            fixture.delays.pop('/api/wave/start', None)
            assert len(wave['queue_refs']) == len(set(wave['queue_refs'])), wave
            second.rpc('pause')
            second.rpc('seek',position=12)
            second.until(lambda s:s['paused'] and abs(s['position']-12)<.5)
            second.rpc('save_playback')
            wave = second.rpc()
            checks.append('empty_play_starts_wave_progressive_15_ahead_no_duplicates')
            second.close()
            third = Instance(output,3,base,second.root/'settings.json')
            instances.append(third)
            restored = third.until(lambda s:s['paused'] and s['wave_id']==wave['wave_id'] and abs(s['position']-12)<.5)
            assert restored['queue_refs'] == wave['queue_refs'], restored
            checks.append('fresh_process_restores_track_position_source_paused')
            third.rpc('preferences')
            third.rpc('fixture_select_settings', widget='settings-sections', index=1)
            third.rpc('fixture_toggle_setting', widget='pref-restore_track_position', enabled=False)
            third.rpc('fixture_select_settings', widget='settings-sections', index=6)
            third.rpc('fixture_select_settings', widget='pref-startup_page', index=1)
            third.close()
            fourth = Instance(output, 4, base, third.root/'settings.json')
            instances.append(fourth)
            started = fourth.until(lambda s: s['page'] == 'library' and s['track'] and s['paused'] and s['duration'] > 1)
            assert started['queue_refs'] == restored['queue_refs'] and started['position'] < .5, started
            checks.append('settings_startup_page_and_disable_position_restore_independently')
            fourth.rpc('preferences')
            fourth.rpc('fixture_select_settings', widget='settings-sections', index=0)
            fourth.rpc('fixture_select_settings', widget='pref-progress_status', index=2)
            fourth.rpc('fixture_select_settings', widget='settings-sections', index=1)
            fourth.rpc('fixture_select_settings', widget='pref-wave_language', index=1)
            captures.append(fourth.screenshot('settings-wave-language'))
            fourth.rpc('quick', kind='wave')
            strict = fourth.until(lambda s: s['canonical_ref'] == 'dz:fixture-vocal' and s['playing'])
            assert strict['queue_refs'] == ['dz:fixture-vocal'], strict
            assert fixture.wave_languages[strict['wave_id']] == {'mode': 'strict', 'languages': ['ru']}
            assert any(r['path'] == '/api/listen' and r['query'].get('ref') == ['nd:wave-0']
                       and r['status'] == 200 for r in requests)
            checks.append('strict_wave_uses_vocal_playback_ref_and_keeps_canonical_queue_identity')
            check_wave_redesign(fourth, display, fixture, captures, checks, report, strict)
            fourth.close()
            assert first.app.poll() is None and first.rpc()['queue_refs'] == expected
            checks.append('closing_owned_instance_preserves_other')
            first.resize(1920, 1080)
            if isinstance(display, NativeDisplay):
                front = first.rpc(probe_widget='settings-button')
                display.pointer(front, front['widget_rect'], 0, hover_only=True)
            first.rpc('preferences')
            settings = first.until(lambda s: s.get('settings-sections') == 0)
            assert settings['preview_player']['playing']
            original_primary = settings['primary']
            first.rpc('fixture_select_settings', widget='pref-motion_mode', index=2)
            moving = first.rpc('fixture_click_settings', widget='motion-preview-replay')
            assert moving['preview_motion'][0] < .8 and moving['preview_motion'][1] > 16, moving['preview_motion']
            assert moving['preview_container']['origin'], moving['preview_container']
            first.until(lambda s: s['preview_motion'] == [1., 0.])
            moving = first.rpc('fixture_select_settings', widget='settings-sections', index=1)
            assert moving['settings_container']['lateral'], moving['settings_container']
            completed = first.until(lambda s: s['settings_container']['progress'] is None)['settings_container']
            assert completed['frame_gaps_us'], completed
            first.rpc('fixture_select_settings', widget='settings-sections', index=0)
            first.rpc('fixture_select_settings', widget='pref-motion_mode', index=0)
            stationary = first.rpc('fixture_click_settings', widget='motion-preview-replay')
            assert stationary['preview_motion'] == [1., 0.]
            assert stationary['preview_container']['progress'] is None
            first.rpc('fixture_select_settings', widget='pref-motion_mode', index=1)
            standard = first.rpc('fixture_click_settings', widget='motion-preview-replay')
            assert 0 < standard['preview_motion'][1] <= 12, standard['preview_motion']
            assert standard['preview_container']['origin'] is None
            checks.append('motion_presets_preview_control_states_and_distinct_container_motion')
            real = first.rpc()
            assert real['preview_player']['playing']
            first.rpc('fixture_value_setting', widget='preview-player-seek', value=.42)
            next_preview = first.rpc('fixture_click_settings', widget='preview-player-next')
            assert next_preview['preview_player']['track'] == 'Трек 3 из 3'
            assert next_preview['preview_player']['position'] == 0.
            preview = first.until(lambda s: s['preview_player']['playing'] and s['preview_player']['position'] > 0.)
            assert preview['preview_player']['play_face'][2] == 48
            assert all(preview[key] == real[key] for key in ('index', 'paused', 'queue_refs', 'volume'))
            for mode, width, expected in (
                (1, 64, 'transport-expressive'), (2, 48, None), (3, 48, 'transport-no-icon-motion'), (0, 48, None),
            ):
                first.rpc('fixture_select_settings', widget='pref-transport_motion', index=mode)
                picked = first.until(lambda s: s['preview_player']['play_face'][2] == width)
                assert {'transport-expressive', 'transport-no-icon-motion'} & set(picked['window_css_classes']) == (
                    {expected} if expected else set())
            first.rpc('fixture_click_settings', widget='preview-player-play')
            preview = first.until(lambda s: not s['preview_player']['playing'])
            captures.append(first.screenshot('player-preview'))
            checks.append('player_preview_autoplays_and_changes_tracks_locally_and_uses_transport_preference')
            if isinstance(display, NativeDisplay):
                for widget in ('preview-player-play', 'preview-player-seek'):
                    focused = first.rpc('fixture_focus_setting', widget=widget)
                    display.pointer(focused, focused['timeline_rect'], 0, key_only='space')
                    toggled = first.until(lambda s: s['paused'] != focused['paused'])
                    assert not toggled['preview_player']['playing']
                    display.pointer(toggled, toggled['timeline_rect'], 0, key_only='space')
                    first.until(lambda s: s['paused'] == focused['paused'])
                checks.append('space_controls_main_playback_with_preview_focused')
            first.rpc('fixture_select_settings', widget='pref-theme_mode', index=1)
            first.until(lambda s: s.get('pref-theme_mode') == 1 and s['primary'] != original_primary)
            captures.append(first.screenshot('settings-appearance-light'))
            first.rpc('fixture_click_settings', widget='settings-reset')
            first.until(lambda s: s.get('pref-theme_mode') == 0 and s['primary'] == original_primary)
            first.rpc('fixture_select_settings', widget='pref-palette_source', index=1)
            custom = first.until(lambda s: s['primary'] != original_primary)
            first.rpc('fixture_text_setting', widget='palette-hex', text='#167D70')
            changed = first.until(lambda s: s['primary'] != custom['primary'])
            first.rpc('fixture_select_settings', widget='pref-palette_variant', index=3)
            first.until(lambda s: s['primary'] != changed['primary'])
            first.rpc('fixture_select_settings', widget='pref-progress_style', index=2)
            first.rpc('fixture_select_settings', widget='pref-interface_font', index=1)
            first.until(lambda s: s['interface_font'].startswith('Roboto'))
            first.rpc('fixture_select_settings', widget='pref-interface_font', index=0)
            first.until(lambda s: s['interface_font'].startswith('Google Sans'))
            checks.append('bundled_google_fonts_switch_live')
            first.rpc('fixture_select_settings', widget='pref-cover_style', index=1)
            first.until(lambda s: {'progress-wave', 'rounded-artwork'} <= set(s.get('window_css_classes', [])))
            prefs = json.loads((first.root/'settings.json').read_text())
            assert (prefs['theme_seed'], prefs['palette_variant'], prefs['progress_style'], prefs['cover_style']) == ('#167D70', 3, 2, 1)
            captures.append(first.screenshot('settings-seeded-palette-and-wave'))
            player_geometry = first.rpc()['timeline_rect']
            for variant in (0, 1, 2, 3):
                first.rpc('fixture_select_settings', widget='pref-progress_style', index=variant)
                first.rpc('fixture_select_settings', widget='pref-player_tone', index=variant % 3)
                first.rpc('fixture_select_settings', widget='pref-player_button_shape', index=variant % 3)
                state = first.rpc()
                if variant:
                    assert ('progress-line', 'progress-wave', 'md-slider')[variant - 1] in state['window_css_classes']
                assert state['timeline_rect'] == player_geometry
                captures.append(first.screenshot(f'player-style-{variant}'))
            first.rpc('fixture_toggle_setting', widget='pref-player_cover_fit', enabled=False)
            first.until(lambda s: not s['player_cover_fit'])
            tab = first.rpc(probe_setting='settings-section-0')
            display.pointer(tab, tab['setting_rect'], 0, hover_only=True)
            last = (tab.get('ripple') or {}).get('serial', 0)
            x, y, w, h = tab['setting_rect']
            display.pointer(tab, [x + 7, y, 4, h], 0, frames=True)
            ripple = first.rpc()['ripple']
            assert ripple and ripple['serial'] > last and ripple['painted'], ripple
            assert ripple['target'] == 'settings-section-0' and ripple['x'] < w / 3, ripple
            report['ripple_paint_intervals_us'] = ripple['frame_gaps_us']
            assert len(ripple['frame_gaps_us']) >= 3, ripple
            checks.append('actual_pointer_press_draws_off_center_ripple_on_settings_tab')
            checks.append('all_player_seek_shapes_preserve_live_geometry_and_cover_fit_applies')
            first.rpc('fixture_select_settings', widget='pref-progress_style', index=2)
            first.rpc('fixture_select_settings', widget='pref-volume_style', index=2)
            first.rpc('fixture_select_settings', widget='pref-wave_height', index=2)
            first.rpc('fixture_select_settings', widget='pref-wave_length', index=0)
            first.rpc('fixture_select_settings', widget='pref-wave_speed', index=2)
            for speed, expected in ((2, 1.7), (0, 0.65), (1, 1.0)):
                chosen = first.rpc('fixture_select_settings', widget='pref-wave_transition_speed', index=speed)
                assert chosen['bars']['wave_transition_speed'] == expected
            both = first.until(lambda s: s['bars']['progress'] == s['bars']['volume'] == 2)
            was_paused = both['paused']
            if was_paused:
                first.rpc('toggle_play')
            first.until(lambda s: abs(s['bars']['phase'] - both['bars']['phase']) > .05)
            paused = first.rpc('pause')
            first.until(lambda s: s['bars']['wave_level'] == 0.)
            assert first.rpc()['bars']['phase'] == paused['bars']['phase']
            first.rpc('toggle_play')
            resumed = first.until(lambda s: s['bars']['wave_level'] == 1.)
            if isinstance(display, NativeDisplay):
                check_wavy_pointer_seek(first, display, resumed)
                checks.append('wave_keeps_moving_during_forward_backward_and_repeated_pointer_seeks')
                check_timeline_input(first, display)
                first.rpc('toggle_play')
                first.until(lambda s: s['bars']['wave_level'] == 1.)
                checks.append('timeline_ignores_wheel_keeps_click_drag_and_keyboard')
            first.rpc('fixture_select_settings', widget='pref-wave_speed', index=0)
            frozen = first.rpc()['bars']['phase']
            time.sleep(.12)
            assert first.rpc()['bars']['phase'] == frozen
            if was_paused:
                first.rpc('pause')
                first.until(lambda s: s['bars']['wave_level'] == 0.)
            checks.append('both_wave_bars_use_live_custom_shape_and_configurable_motion')
            first.rpc('fixture_select_settings', widget='pref-palette_source', index=2)
            art_theme = first.until(lambda s: s['primary'] != original_primary and s['primary'] != changed['primary'])
            assert art_theme['player_cover_fit'] is False
            first.rpc('fixture_select_settings', widget='pref-palette_source', index=0)
            first.until(lambda s: s['primary'] == original_primary)
            first.rpc('fixture_click_settings', widget='settings-reset')
            first.until(lambda s: not {'progress-wave', 'rounded-artwork'} & set(s.get('window_css_classes', [])))
            checks.append('settings_seed_color_palette_variants_and_live_progress_artwork_styles')
            for section, name in enumerate(('appearance', 'playback', 'library', 'downloads', 'keyboard', 'connection', 'navigation', 'lyrics')):
                first.rpc('fixture_select_settings', widget='settings-sections', index=section)
                first.until(lambda s: s.get('settings-sections') == section)
                captures.append(first.screenshot('settings-' + name))
            checks.append('settings_sections_live_theme_and_scoped_reset')
            first.rpc('fixture_search_settings', query='ГРОМКОСТЬ')
            first.until(lambda _: first.rpc(probe_setting='pref-volume_limit')['setting_visible'])
            assert not first.rpc(probe_setting='pref-theme_mode')['setting_visible']
            first.rpc('fixture_value_setting', widget='pref-volume', value=100)
            first.until(lambda s: s['volume'] == 100)
            first.rpc('fixture_select_settings', widget='pref-volume_limit', index=3)
            capped = first.until(lambda s: s['volume'] == 50)
            display.pointer(capped, capped['volume_rect'], 0)
            first.until(lambda s: abs(s['volume'] - 25) < 2)
            first.rpc('fixture_select_settings', widget='settings-sections', index=1)
            first.rpc('fixture_click_settings', widget='settings-reset')
            first.until(lambda s: s['volume'] == 20)
            checks.append('settings_search_across_sections_applies_and_resets_live_volume_cap')
            first.rpc('fixture_select_settings', widget='settings-sections', index=5)
            fixture.fail('/api/auth/login', True)
            first.rpc('fixture_click_settings', widget='connection-retry')
            first.until(lambda s: s.get('connection-status', '').startswith('Не удалось подключиться'))
            fixture.fail('/api/auth/login', False)
            first.rpc('fixture_click_settings', widget='connection-retry')
            first.until(lambda s: s.get('connection-status', '').startswith('Сервер доступен'))
            checks.append('settings_connection_failure_and_retry_in_place')

            first.rpc('fixture_select_settings', widget='settings-sections', index=6)
            first.rpc('navigate', page='home')
            first.until(lambda s: s.get('home_mix_count') == 7)
            first.rpc('preferences')
            first.rpc('fixture_select_settings', widget='settings-sections', index=6)
            first.rpc('fixture_toggle_setting', widget='pref-home_show_mixes', enabled=False)
            first.rpc('navigate', page='home')
            first.until(lambda s: s['page'] == 'home' and not s.get('home_mix_count') )
            checks.append('home_mix_visibility_setting_applies_on_navigation')

            first.rpc('navigate', page='downloads')
            downloads = first.until(lambda s: s['items'] == 2 and s['collection_actions']['play'])
            assert downloads['collection_actions'] == dict(play=True, shuffle=True, playlist=False, album=False, jobs=True)
            captures.append(first.screenshot('downloaded-playlist'))
            downloads = first.rpc()
            display.pointer(downloads, downloads['collection_play_rect'], 0)
            saved = first.until(lambda s: s['playing'] and s['canonical_ref'] == 'dz:saved')
            assert saved['playback_ref'] == 'nd:fixture-1' and saved['queue'] == 2
            first.rpc('next')
            next_track = first.until(lambda s: s['playing'] and s['index'] == 1 and s['duration'] > 0)
            assert next_track['timeline_rect'] == saved['timeline_rect'], (saved['timeline_rect'], next_track['timeline_rect'])
            checks.append('downloaded_tracks_play_from_local_library_and_timeline_geometry_stays_fixed')
            volume = next_track['volume']
            assert volume > 0
            display.pointer(next_track, next_track['volume_mute_rect'], 0)
            muted = first.until(lambda s: s['volume'] == 0)
            display.pointer(muted, muted['volume_mute_rect'], 0)
            first.until(lambda s: abs(s['volume'] - volume) < 0.01)
            checks.append('native_volume_icon_mutes_and_restores')
            settled = first.rpc()
            ripple_serial = (settled.get('ripple') or {}).get('serial', 0)
            x, y, w, h = settled['volume_rect']
            display.pointer(settled, [x + 12 + (w - 24) * .75 - 2, y, 4, h], 0)
            position = first.until(lambda s: abs(s['volume'] - 75) < 2.0)
            assert (position.get('ripple') or {}).get('serial', 0) == ripple_serial
            if isinstance(display, NativeDisplay):
                display.wheel(position, position['volume_rect'], down=False)
                first.until(lambda s: abs(s['volume'] - position['volume'] - 5) < 0.1)
                first.rpc('preferences')
                first.rpc('fixture_select_settings', widget='settings-sections', index=1)
                first.rpc('fixture_value_setting', widget='pref-volume_wheel_step', value=8)
                first.rpc('history_back')
                wheel_before = first.until(lambda s: s['page'] == 'downloads')
                display.wheel(wheel_before, wheel_before['volume_rect'], down=True)
                position = first.until(lambda s: abs(s['volume'] - wheel_before['volume'] + 8) < 0.1)
                ripple_serial = (position.get('ripple') or {}).get('serial', 0)
                checks.append('real_volume_wheel_uses_default_and_saved_steps')
            display.pointer(position, position['timeline_rect'], 0)
            assert (first.rpc().get('ripple') or {}).get('serial', 0) == ripple_serial
            checks.append('volume_pointer_matches_visual_scale_and_audio_bars_suppress_ripple')
            display.pointer(next_track, next_track['download_jobs_rect'], 0)
            first.until(lambda s: s['page'] == 'download_jobs' and s['items'] == 1)
            first.rpc('play', index=0)
            first.until(lambda s: s.get('download-status', '').startswith('Ошибка'))
            first.rpc('fixture_click_settings', widget='download-retry')
            first.until(lambda s: s.get('download-status') == 'В очереди')
            assert len([r for r in requests if r['path'] == '/api/downloads/items/707/retry']) == 1
            assert first.rpc()['items'] == 1
            first.rpc('close_dialogs')
            checks.append('download_status_and_retry_same_job')
            first.until(lambda s: 'download-status' not in s)
            check_audio_source_picker(first, display, fixture, captures)
            checks.append('audio_sources_progressive_quality_and_row_reuse')
            check_release_confirmation(first, display, fixture, captures)
            checks.append('album_and_artist_download_select_preview_and_confirm')
            timings = {}
            for route, condition in (
                ('likes', lambda state: state['items'] == 6),
                ('downloads', lambda state: state['items'] == 2),
                ('/api/nd/albums/fixture-album', lambda state: state['items'] == 6),
                ('/api/nd/artists/fixture-artist', lambda state: state['artist_visible']),
            ):
                first.rpc('navigate', page=route)
                first.until(lambda s: s['page'] == route and condition(s) and s['status'] == '')
                first.rpc('navigate', page='playlists', cached=True)
                first.until(lambda s: s['page'] == 'playlists' and s['items'] > 0)
                start = time.monotonic()
                first.rpc('navigate', page=route, cached=True)
                first.until(lambda s: s['page'] == route and condition(s) and s['status'] == '')
                timings[route] = round((time.monotonic() - start) * 1000)
                assert timings[route] < 1000, timings
            report['cached_navigation_ms'] = timings
            checks.append('cached_liked_download_album_artist_pages_open_in_under_one_second')
            first.resize(1920, 1080)
            first.rpc('motion', mode=2)
            route = '/api/nd/artists/fixture-artist'
            first.until(lambda s: s['width'] == 1920 and s['height'] == 1080
                        and s['subtitle'] == '13 альбомов · 2 сингла / EP'
                        and s['navigation_motion']['progress'] is None)
            captures.append(first.screenshot('full-hd-artist-discography'))
            report['navigation_frame_gaps_us'] = {}
            for destination in ('/api/nd/albums/fixture-album', route, 'playlists'):
                start = time.monotonic()
                underway = first.rpc('navigate', page=destination, cached=True)
                assert underway['navigation_motion']['progress'] is not None, destination
                settled = first.until(lambda s: s['page'] == destination
                                      and s['status'] == '' and s['navigation_motion']['progress'] is None)
                gaps = settled['navigation_motion']['frame_gaps_us']
                assert len(gaps) >= 2 and len(gaps) < 90, gaps
                report['navigation_frame_gaps_us'][destination] = {
                    'max': max(gaps), 'samples': len(gaps),
                    'settled_ms': round((time.monotonic() - start) * 1000),
                }
            first.rpc('motion', mode=0)
            stationary = first.rpc('navigate', page=route, cached=True)
            assert stationary['navigation_motion']['progress'] is None, stationary['navigation_motion']
            checks.append('full_hd_navigation_frames_section_detail_and_reduced_motion')
            first.rpc('motion', mode=2)
            report['dismissal_frame_budget'] = check_dismissal_frames(first)
            checks.append('home_and_settings_dismissal_keep_drawing_with_a_300_track_list')
            first.rpc('preferences')
            first.rpc('fixture_select_settings', widget='settings-sections', index=0)
            first.rpc('fixture_select_settings', widget='pref-queue_layout', index=1)
            first.rpc('navigate', page='/api/playlists/fixture-playlist', cached=True)
            first.until(lambda s: s['items'] == 6 and s['status'] == '')
            first.rpc('play', index=0)
            first.rpc('enqueue', index=4)
            first.rpc('panel_tab', tab='queue')
            groups = first.until(lambda s: s.get('queue_grouped') and s.get('queue_clear_rect')
                                 and len(s['queue_rows']) == 7 and s['panel_motion']['progress'] is None)
            assert [row['section'] for row in groups['queue_rows'] if row['section']] == [
                'Сейчас играет', 'Далее в очереди', 'Далее из «Fixture Playlist»',
            ], groups['queue_rows']
            captures.append(first.screenshot('full-hd-grouped-queue'))
            display.pointer(groups, groups['queue_clear_rect'], 0)
            first.until(lambda s: s['queue'] == 6 and s['user_queue_end'] == 0)
            checks.append('grouped_queue_separates_source_and_clears_manual_via_pointer')
            moving = first.rpc('panel_tab', tab='now')
            assert moving['panel_motion']['lateral'], moving['panel_motion']
            panel = first.until(lambda s: s['panel_motion']['progress'] is None)['panel_motion']
            assert panel['frame_gaps_us'], panel
            first.rpc('play_track', track={**TRACKS[0], 'album_title': None})
            first.until(lambda s: s['now_album'] == {'text': 'Fixture Album', 'visible': True})
            first.rpc('play_track', track={**TRACKS[0], 'album_title': TRACKS[0]['title']})
            assert first.rpc()['now_album'] == {'text': TRACKS[0]['title'], 'visible': True}
            checks.append('right_panel_lateral_and_equal_album_track_title')
            if os.environ.get('HOMEMUSIC_VERIFY_SHARED_ART'):
                first.rpc('play_track', track={**TRACKS[0], 'cover_url': '/fixture/cover.png?id=9001'})
                first.rpc('navigate', page='playlists', cached=True)
                ready = first.until(lambda s: s['page'] == 'playlists' and s['navigation_motion']['progress'] is None
                                    and s['now_has_cover'] and s['now_title_rect'] and s['now_title_rect'][2] > 0)
                display.pointer(ready, ready['now_title_rect'], 0, click_only=True)
                check_container_frames(first, captures, 'right-panel-transition-frame', shared_artwork=True)
                first.until(lambda s: s['shared_artwork_progress'] is None and s['page'] == '/api/nd/albums/fixture-album')
                first.rpc('history_back')
                check_container_frames(first, captures, None)
                checks.append('now_title_transfers_shared_album_artwork')
                checks.append('right_panel_transition_and_artwork_stay_inside_center_pane')
            first.rpc('preferences')
            first.rpc('fixture_select_settings', widget='settings-sections', index=1)
            first.rpc('fixture_value_setting', widget='pref-queue_display_limit', value=2)
            for layout in (0, 1):
                first.rpc('fixture_select_settings', widget='settings-sections', index=0)
                first.rpc('fixture_select_settings', widget='pref-queue_layout', index=layout)
                first.rpc('navigate', page='/api/playlists/fixture-playlist', cached=True)
                first.until(lambda s: s['items'] == 6 and not s['status'])
                first.rpc('play', index=0)
                first.rpc('panel_tab', tab='queue')
                limited = first.until(lambda s: s.get('queue_rendered') == 2 and s.get('queue_load_more_rect')
                                      and s['panel_motion']['progress'] is None)
                refs = limited['queue_refs']
                assert len(refs) == 6 and limited['queue_has_more']
                display.pointer(limited, limited['queue_load_more_rect'], 0)
                expanded = first.until(lambda s: s.get('queue_rendered') == 4 and s.get('queue_load_more_rect'))
                assert expanded['queue_refs'] == refs
                display.pointer(expanded, expanded['queue_load_more_rect'], 0)
                full = first.until(lambda s: s.get('queue_rendered') == 6 and not s.get('queue_has_more'))
                assert full['queue_refs'] == refs
                first.rpc('preferences')
            checks.append('queue_pages_both_layouts_without_changing_playback_order')
            first.close()
            snapshots = list((first.root/'collections').glob('*.json'))
            assert len(snapshots) == 2 and all(path.stat().st_mode & 0o077 == 0 for path in snapshots)
            with fixture.lock:
                fixture.delays.update({'/api/nd/liked': 2.5, '/api/downloads': 2.5})
            restarted = Instance(output, 5, base, first.root/'settings.json')
            instances.append(restarted)
            restarted.until(lambda s: s['page'] == 'home' and s['status'] == '')
            restart_timings = {}
            for route, count in (('likes', 6), ('downloads', 2)):
                start = time.monotonic()
                restarted.rpc('navigate', page=route, cached=True)
                restarted.until(lambda s: s['page'] == route and s['items'] == count)
                restart_timings[route] = round((time.monotonic() - start) * 1000)
                assert restart_timings[route] < 1000, restart_timings
            restarted.close()
            report['disk_cached_navigation_ms'] = restart_timings
            checks.append('cached_liked_download_pages_survive_restart_with_slow_backend')
            assert not [x for x in requests if x['status'] in (404, 405)], requests
            assert not [x for x in requests if x['path'] == '/api/plays/events'], requests
            checks.append('no_unknown_routes_or_listening_history_writes')
            report['status'] = 'passed'
            if report['build_profile'] == 'release' and not all(
                report[key] for key in ('full_hd_under_200mb', 'large_list_under_200mb')
            ):
                report['status'] = 'failed'
                report['error'] = 'The release fixture exceeded 200 MB RSS in at least one measured scene'
    except Exception:
        report['error'] = traceback.format_exc()
    finally:
        for instance in reversed(instances):
            instance.close()
        display.close()
        report['display'] = ('private X11 display with XTEST pointer input' if isinstance(display, NativeDisplay)
                             else 'private GTK Broadway with headless Chromium viewer')
        report.update(checks=checks, screenshots=captures, requests=requests)
        report['production_state_unchanged'] = protected_state() == before
        if not report['production_state_unchanged']:
            report['status'] = 'failed'
        (output/'desktop.json').write_text(json.dumps(report, ensure_ascii=False, indent=2)+'\n')
    print(json.dumps(report, ensure_ascii=False))
    return int(report['status'] != 'passed')


def run_navigation(output):
    from navigation_case import exercise

    output.mkdir(mode=0o700)
    display = NativeDisplay(output)
    events = []
    try:
        display.start()
        with backend() as (fixture, base):
            app = Instance(output, 1, base)
            try:
                exercise(app, fixture, events)
            finally:
                app.close()
    finally:
        display.close()
        print(json.dumps(events, ensure_ascii=False))
    return 0


if __name__ == '__main__':
    parser = argparse.ArgumentParser(__doc__)
    parser.add_argument('--output-dir', type=Path, required=True)
    parser.add_argument('--focus', choices=['redesign', 'navigation'])
    args = parser.parse_args()
    runner = {'redesign': run_redesign, 'navigation': run_navigation}.get(args.focus, run)
    raise SystemExit(runner(args.output_dir.resolve()))
