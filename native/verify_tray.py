"""Run with python native/verify_tray.py with Xvfb. Uses a private display and session bus."""
import os
import json
import sys
import shutil
import subprocess
import tempfile
import threading
import time
from pathlib import Path

from gi.repository import Gio, GLib
from verify_desktop import Instance, NativeDisplay, backend

WATCHER = 'org.kde.StatusNotifierWatcher'
XML = f'''<node><interface name="{WATCHER}">
<method name="RegisterStatusNotifierItem"><arg type="s" direction="in"/></method>
<property name="IsStatusNotifierHostRegistered" type="b" access="read"/>
</interface></node>'''


def verify(output, base, fixture):
    bus = Gio.bus_get_sync(Gio.BusType.SESSION)
    registered = threading.Event()
    owner = None

    def register(conn, sender, path, interface, method, args, invocation):
        nonlocal owner
        owner = sender
        invocation.return_value(None)
        registered.set()

    def call(method, signature, *args):
        menu = method in ('GetLayout', 'Event')
        return bus.call_sync(owner, '/Menu' if menu else '/StatusNotifierItem',
                             'com.canonical.dbusmenu' if menu else 'org.kde.StatusNotifierItem',
                             method, GLib.Variant(signature, args), None, Gio.DBusCallFlags.NONE, 3000)

    def click(item):
        call('Event', '(isvu)', item, 'clicked', GLib.Variant('i', 0), 0)

    broken = {'100', '101', '102', '103', '120'}
    requested = []
    def image(query):
        key = query['id'][0]
        requested.append(key)
        return b'corrupt' if key in broken else fixture.cover

    fixture.image = image
    app = Instance(output, 1, base, args=['--background'])
    try:
        app.until(lambda s: s['window_visible'] and s['width'] > 0)
        try:
            app.rpc('close_window')
        except (ConnectionResetError, json.JSONDecodeError, RuntimeError):
            # Shutdown may close the test socket before the status reply finishes.
            pass
        assert app.app.wait(timeout=5) == 0
    finally:
        app.close()
    print('background without tray restores window')
    node = Gio.DBusNodeInfo.new_for_xml(XML)
    bus.register_object('/StatusNotifierWatcher', node.interfaces[0], register,
                        lambda *_: GLib.Variant('b', True), None)
    name = Gio.bus_own_name_on_connection(bus, WATCHER, Gio.BusNameOwnerFlags.NONE, None, None)
    app = Instance(output, 2, base, args=['--background'])
    try:
        assert registered.wait(8)
        app.until(lambda s: s['page'] == 'home' and not s['window_visible'])
        assert len(call('GetLayout', '(iias)', 0, -1, []).unpack()[1][2]) == 6
        call('Activate', '(ii)', 0, 0)
        app.until(lambda s: s['window_visible'] and s['width'] > 0)
        display = NativeDisplay(output)
        def press(widget):
            state = app.rpc('fixture_focus', widget=widget, probe_widget=widget)
            display.pointer(state, state['widget_rect'], 0, key_only='Return')

        press('home-wave-play')
        app.until(lambda s: s['wave_id'] and s['playing'])
        # The mix must try the next song. Wave previews can only use the
        # current/next track's own alternatives, here the catalog artwork.
        app.until(lambda s: all(s['home_wave_motion']['loaded']) and '121' in requested)
        assert '120' in requested and '0' in requested
        card = app.rpc(probe_widget='home-mood-open')['widget_rect']
        play = app.rpc(probe_widget='home-mood-play')['widget_rect']
        right = card[0] + card[2] - play[0] - play[2]
        bottom = card[1] + card[3] - play[1] - play[3]
        assert 0 <= right < 24 and 0 <= bottom < 24, (card, play)
        print('mood play button bottom right', card, play, flush=True)
        requested.clear()
        broken.clear()
        app.until(lambda s: '120' in requested and '101' in requested
                  and all(s['home_wave_motion']['loaded']))
        print('mix and wave fallback, automatic retry after corrupt images', flush=True)
        app.rpc('next')
        app.until(lambda s: s['index'] == 1 and s['playing'])
        app.rpc('seek', position=3.)
        app.until(lambda s: s['position'] >= 3.)
        press('home-wave-play')
        saved = app.until(lambda s: s['paused'])
        app.rpc('navigate', page='/api/playlists/large')
        app.until(lambda s: s['items'] == 300)
        app.rpc('play', index=2)
        app.until(lambda s: not s['wave_id'] and s['playing'])
        app.rpc('navigate', page='home')
        app.until(lambda s: s['page'] == 'home' and s['navigation_motion']['progress'] is None)
        press('home-wave-play')
        resumed = app.until(lambda s: s['playing'] and s['wave_id'])
        assert resumed['wave_id'] == saved['wave_id'], (saved['wave_id'], resumed['wave_id'])
        assert resumed['canonical_ref'] == saved['canonical_ref'] and resumed['index'] == saved['index']
        assert resumed['queue_refs'][:saved['queue']] == saved['queue_refs']
        app.until(lambda s: saved['position'] - .3 <= s['position'] < saved['position'] + 2)
        print('wave resumes track, position, session and queue', flush=True)
        app.rpc('navigate', page='likes')
        app.until(lambda s: s['page'] == 'likes' and s['items'] == 6)
        manual = app.rpc('enqueue', index=2, next=True)
        app.rpc('navigate', page='search:fixture')
        app.until(lambda s: s['page'] == 'search:fixture' and s['items'] >= 6)
        app.rpc('play', index=1)
        search = app.until(lambda s: s['playing'] and s['wave_id'] and s['wave_id'] != saved['wave_id'])
        app.rpc('save_playback')
        app.rpc('restore_playback')
        app.until(lambda s: s['paused'] and s['wave_id'] == search['wave_id'])
        app.rpc('navigate', page='home')
        app.until(lambda s: s['page'] == 'home' and s['navigation_motion']['progress'] is None)
        expired = f"/api/wave/{saved['wave_id']}/next"
        original_response = fixture.response
        def expire_session(method, path, body, query):
            if path == expired:
                return 404, {'detail': 'Session expired'}
            return original_response(method, path, body, query)
        fixture.response = expire_session
        fixture.delays[expired] = .8
        press('home-wave-play')
        back = app.until(lambda s: s['playing'] and s['wave_id'] == saved['wave_id'])
        assert back['queue_refs'][:3] == manual['queue_refs'][:3]
        assert back['canonical_ref'] == saved['canonical_ref']
        print('wave survives search, persisted playback and manual enqueue', flush=True)
        while back['queue'] - back['index'] - 1 >= 15:
            index = back['index']
            app.rpc('next')
            back = app.until(lambda s: s['playing'] and s['index'] == index + 1)
        renewed = app.until(lambda s: s['playing'] and s['wave_id'] and s['wave_id'] != back['wave_id'])
        assert renewed['canonical_ref'] == back['canonical_ref']
        assert renewed['queue_refs'][:back['queue']] == back['queue_refs']
        body = fixture.wave_start_bodies[renewed['wave_id']]
        assert body['origin'] == 'home_card' and not body.get('seed')
        print('expired wave renews in background without replacing buffered playback', flush=True)
        for widget in ('window-minimize', 'window-close'):
            assert not app.rpc(probe_widget=widget)['widget_rect']
        app.rpc('close_window')
        app.until(lambda s: not s['window_visible'])
        app.rpc('navigate', page='search:fixture')
        app.until(lambda s: s['page'] == 'search:fixture' and s['items'] >= 6 and not s['window_visible'])
        click(1)
        app.until(lambda s: s['window_visible'] and s['page'] == 'search:fixture')
        app.rpc('navigate', page='/api/playlists/large')
        app.until(lambda s: s['items'] == 300)
        app.rpc('play', index=0)
        state = app.until(lambda s: s['playing'] and s['duration'] >= 4)
        app.rpc('close_window')
        app.until(lambda s: not s['window_visible'] and s['playing']
                  and s['position'] > state['position'] + 0.5 and s['queue_refs'] == state['queue_refs'])
        call('SecondaryActivate', '(ii)', 0, 0)
        app.until(lambda s: s['paused'] and not s['window_visible'])
        click(1)
        app.until(lambda s: s['window_visible'] and s['paused'])
        print('close preserves playback and queue, middle click pauses')
        app.rpc('download_index', index=0)
        app.until(lambda s: app.rpc(probe_widget='download-confirm')['widget_rect'])
        fixture.delays['/api/downloads'] = 0.4
        app.rpc('fixture_click_settings', widget='download-confirm')
        click(2)
        app.until(lambda s: not s['window_visible'] and s['status_link'])
        time.sleep(5.5)
        click(1)
        app.until(lambda s: s['window_visible'] and s['status_link'] and s['status'])
        print('background download submission and notification retention passed')
        if shutil.which('xdotool'):
            time.sleep(.3)
            status = app.rpc(probe_widget='progress-status')
            x, y, w, h = status['widget_rect']
            window = subprocess.check_output(
                ['xdotool', 'search', '--onlyvisible', '--pid', str(app.app.pid)],
                text=True, timeout=3).splitlines()[0]
            subprocess.run(['xdotool', 'windowfocus', window, 'mousemove', '--window', window,
                            str(round(x + w/2)), str(round(y + h/2)), 'click', '1'],
                           check=True, timeout=3)
            app.until(lambda s: s['page'] == 'download_jobs')
            print('click on status opens download jobs')
        click(2)
        app.until(lambda s: not s['window_visible'])
        Gio.bus_unown_name(name)
        app.until(lambda s: s['window_visible'])
        registered.clear()
        name = Gio.bus_own_name_on_connection(bus, WATCHER, Gio.BusNameOwnerFlags.NONE, None, None)
        assert registered.wait(5)
        time.sleep(.3)
        app.rpc('close_window')
        app.until(lambda s: not s['window_visible'])
        click(6)
        assert app.app.wait(timeout=5) == 0
        print('tray launch, menu, activation, close to tray, background search, watcher restart, hidden quit passed')
    finally:
        app.close()


if __name__ == '__main__':
    if len(sys.argv) == 1:
        os.environ['XDG_CURRENT_DESKTOP'] = 'Xvfb'
        for key in ('DISPLAY', 'WAYLAND_DISPLAY', 'DBUS_SESSION_BUS_ADDRESS', 'HYPRLAND_INSTANCE_SIGNATURE'):
            os.environ.pop(key, None)
        os.environ.setdefault('HOMEMUSIC_VERIFY_XVFB', shutil.which('Xvfb') or 'Xvfb')
        with tempfile.TemporaryDirectory() as tmp:
            display = NativeDisplay(Path(tmp))
            try:
                display.start()
                print('Private Xvfb', os.environ['DISPLAY'], flush=True)
                raise SystemExit(subprocess.call(['dbus-run-session', '--', sys.executable,
                                                  __file__, '--private', os.environ['DISPLAY']]))
            finally:
                display.close()
    if sys.argv[1:] != ['--private', os.environ.get('DISPLAY')] or os.environ.get('GDK_BACKEND') != 'x11':
        raise SystemExit('Run without arguments to start an isolated display')
    os.environ.pop('HOMEMUSIC_TEST_AUDIO', None)
    os.environ['GTK_A11Y'] = 'none'
    os.environ['GIO_USE_PORTALS'] = '0'
    plugins = Path(__file__).resolve().parents[1] / 'cache/gstreamer/plugins'
    if plugins.is_dir():
        os.environ.setdefault('GST_PLUGIN_PATH_1_0', str(plugins))
    loop = GLib.MainLoop()
    threading.Thread(target=loop.run, daemon=True).start()
    with tempfile.TemporaryDirectory() as output, backend() as (fixture, base):
        verify(Path(output), base, fixture)
