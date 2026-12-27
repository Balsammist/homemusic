"""In-memory backend for owned desktop checks. Never imports production code/config."""
from contextlib import contextmanager
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import io
import json
import threading
import time
from urllib.parse import urlsplit, parse_qs, quote, unquote
import wave
import struct
import zlib

TRACKS = [dict(ref=f'nd:fixture-{i}', title=f'Fixture Track {i}', artist='Fixture Artist',
               album_title='Fixture Album', duration_s=45.0, nd_song_id=f'fixture-{i}',
               nd_album_id='fixture-album', nd_artist_id='fixture-artist', owned=True)
          for i in range(1, 7)]
WAVE_TRACKS = [{**TRACKS[0], 'ref': f'nd:wave-{i}', 'title': f'Wave Track {i}', 'nd_song_id': f'wave-{i}',
                'cover_small_url': f'/fixture/cover.png?id={100 + i}'} for i in range(40)]

PERSONAL_GROUPS = [
    {'id': f'fixture-daily-{i}', 'kind': 'supermix' if i == 0 else 'daily', 'series_number': i,
     'title': f'Микс дня №{i}' if i else 'Супермикс', 'description': style,
     'tracks': WAVE_TRACKS[2 * i:2 * i + 2]}
    for i, style in enumerate(('Знакомое и новое', 'Трип-хоп · Portishead', 'Альтернативный рок · Radiohead',
                               'Электроника · Daft Punk', 'Русский рок · Кино', 'Дрим-поп · Mazzy Star',
                               'Нойз-рок · Sonic Youth'))
] + [
    {'id': f'fixture-mood-{i}', 'kind': 'mood', 'title': title, 'description': description,
     'tracks': WAVE_TRACKS[20 + 2 * i:22 + 2 * i]}
    for i, (title, description) in enumerate((
        ('Релакс', 'Спокойное и мягкое'), ('Заряд', 'Музыка с быстрым пульсом'),
        ('В тишине', 'Инструментальные треки'),
    ))
]
LARGE_TRACKS = [
    {**TRACKS[i % 6], 'ref': f'nd:large-{i}', 'title': f'Artwork {i}',
     'cover_small_url': f'/fixture/cover.png?id={i}'}
    for i in range(300)
]
PLAYABLE_REFS = {track['ref'] for track in TRACKS + WAVE_TRACKS + LARGE_TRACKS}
PREVIEW_TRACK = dict(ref='dz:fixture-preview', title='Fixture Preview', artist='Fixture Artist')
UNAVAILABLE_TRACK = dict(ref='dz:fixture-missing', title='Fixture Missing', artist='Fixture Artist')

ALBUM = dict(id='fixture-album', title='Fixture Album', artist='Fixture Artist', artist_id='fixture-artist',
             cover_url='/fixture/cover.png?id=9001')
DISCOGRAPHY = [ALBUM] + [
    {**ALBUM, 'id': f'fixture-release-{index}', 'title': f'Fixture studio album and bonus tracks {index}',
     'cover_url': f'/fixture/cover.png?id={9010 + index}', 'year': 2027 - index}
    for index in range(1, 13)
]
PLAYLIST = dict(id='fixture-playlist', name='Fixture Playlist', song_count=6)


class Fixture:
    def __init__(self):
        self.requests = []
        self.failures = set()
        self.delays = {}
        self.extra_audio = {}
        self.listen_stream = False
        self.lock = threading.Lock()
        buffer = io.BytesIO()
        with wave.open(buffer, 'wb') as audio:
            audio.setnchannels(1)
            audio.setsampwidth(2)
            audio.setframerate(16000)
            audio.writeframes(b'\0\0' * (16000 * 45))
        self.audio = buffer.getvalue()
        self.wave_number = 0
        self.wave_languages = {}
        self.wave_start_bodies = {}
        self.wave_presets = {}
        self.wave_preset_counter = 0
        self.wave_strict_pending = False
        self.download_item = {'id': 707, 'artist': 'Fixture Artist', 'title': 'Failed Download',
                              'status': 'failed', 'error': 'Fixture source unavailable', 'progress': 0}
        self.rutracker_reads = 0
        self.auto_reads = 0
        self.auto_success = False
        self.seed_paused = False
        self.plans = {}
        self.confirmed_batch = []
        self.torrent_settings = dict(manage_account=True, configured=True, enabled=True, flac=True, mp3=True, fallback=True, reuse=True, seeding=False)
        self.torrent_source = dict(source='https://rutracker.org/forum/viewtopic.php?t=12',
                                   release='Fixture discography', size_bytes=8720001, reported_seeds=14,
                                   format='FLAC', cue_image=False, declared_bits=24, declared_sample_rate_hz=96000,
                                   torrent_path='CD2/01.flac')
        self.audio_picker_fallback = threading.Event()
        self.audio_picker_fallback.set()
        def chunk(kind,data):
            return struct.pack('>I',len(data))+kind+data+struct.pack('>I',zlib.crc32(kind+data))
        self.cover = b'\x89PNG\r\n\x1a\n'+chunk(b'IHDR',struct.pack('>IIBBBBB',32,32,8,2,0,0,0))+chunk(b'IDAT',zlib.compress((b'\0'+bytes([120,80,190])*32)*32))+chunk(b'IEND',b'')

    def fail(self, path, enabled):
        with self.lock:
            if enabled:
                self.failures.add(path)
            else:
                self.failures.discard(path)

    def response(self, method, path, body, query):
        if method == 'POST' and path == '/api/auth/login':
            return (200, {'ok': True}) if body == {'username': 'fixture', 'password': 'fixture'} else (401, {})
        if method == 'POST' and path == '/api/downloads':
            return 200, {'id':'fixture-download'}
        if method == 'POST' and path == '/api/downloads/rutracker/catalog':
            return 200, [{'label': 'Noctilucent — Возвращение', 'selection': 'fixture-recording'}]
        if method == 'POST' and path == '/api/downloads/rutracker/releases':
            return 200, [{'label': 'Ночной маршрут · CD2/01.flac', 'selection': 'fixture-flac', 'auto': True}]
        if method == 'POST' and path == '/api/downloads/rutracker':
            return 200, {'item_id': 710}
        if path == '/api/downloads/rutracker/account':
            if method == 'GET':
                return 200, dict(status='connected', username='fixture', confirmation='fixture-confirmation')
            if body == {'action': 'check'}:
                return 200, dict(status='connected', username='fixture', confirmation='fixture-confirmation',
                                 available=False, message='Маршрут BitTorrent недоступен.')
            return 400, {'detail': 'Unexpected account mutation'}
        if path == '/api/downloads/rutracker/settings':
            with self.lock:
                if method == 'POST':
                    self.torrent_settings.update(body)
                return 200, dict(self.torrent_settings)
        if path == '/api/downloads/rutracker/status':
            ready = self.torrent_settings['configured'] and self.torrent_settings['enabled']
            return 200, {'enabled': ready and self.torrent_settings['flac'], 'mp3': ready and self.torrent_settings['mp3'],
                         'can_queue_flac': ready and self.torrent_settings['flac'], 'access': 'ready' if ready else 'disabled'}
        if path == '/api/downloads/rutracker/seeding':
            enabled = self.torrent_settings['seeding']
            return 200, {'enabled': enabled, 'size_bytes': 9850000, 'limit_bytes': 4*1024**3, 'torrents': [
                {'id': 'a'*40, 'release': 'Fixture discography', 'peers': 2, 'upload_rate': 10240,
                 'uploaded_bytes': 400000, 'size_bytes': 9850000, 'paused': self.seed_paused,
                 'ready': True}] if enabled else []}
        if path == '/api/downloads/rutracker/seeding/' + 'a'*40 and method == 'POST':
            self.seed_paused = body['action'] == 'pause'
            return 200, {'ok': True}
        if path == '/api/downloads/rutracker/seeding/restore' and method == 'POST':
            return 200, {'results': [{'title': 'Fixture CUE', 'retained': False, 'error': 'Трек из CUE'}]}
        if path == '/api/search/download-providers':
            return 200, ['hitmoz', 'hitmos_fm']
        if method == 'POST' and path == '/api/search/provider-details':
            return 200, {'candidates': [
                {'provider': 'hitmoz', 'provider_id': 'fast', 'title': 'Fixture Track',
                 'duration_s': 45, 'bitrate_kbps': 320, 'extra': {'audio_ext': 'mp3', 'size_mb': 1.8}}
                for ref in body['refs'] if ref == 'file:hitmoz:fast'], 'errors': []}
        if method == 'POST' and path == '/api/downloads/rutracker/release-batches/44/retry':
            failed = [item for item in self.confirmed_batch if item['status'] == 'failed']
            for item in failed:
                item.update(status='queued', error=None)
            return 200, {'queued': len(failed)}
        if method == 'POST' and path == '/api/downloads/rutracker/plan':
            tracks = body['tracks']
            token = f'fixture-plan-{len(self.plans)}'
            self.plans[token] = tracks
            groups = {}
            for track in tracks:
                key = track.get('group') or track.get('album')
                group = groups.setdefault(key, {'album': track.get('album'), 'release': 'Fixture discography',
                                               'size_bytes': 8720001, 'tracks': [], 'missing': []})
                group['tracks'].append({'title': track['title'], 'source': self.torrent_source})
            return 200, {'groups': list(groups.values()), 'selection': token}
        if method == 'POST' and path == '/api/downloads/rutracker/confirm':
            items = self.plans.get(body.get('selection'))
            if not items:
                return 409, {'detail': 'Expected preview token'}
            self.auto_reads = 0
            ids = [711] if len(items) == 1 else list(range(720, 720 + len(items)))
            if len(items) > 1:
                self.confirmed_batch = [
                    {'id': id, 'batch_id': 44, 'batch_title': 'Fixture release', 'status': 'queued',
                     'progress': 0, 'artist': track['artist'], 'title': track['title'], 'provider': 'rutracker'}
                    for id, track in zip(ids, items)]
                self.confirmed_batch[0].update(status='failed', error='Fixture peer disconnected')
            return 200, {'item_id': ids[0], 'item_ids': ids}
        if method == 'POST' and path == '/api/downloads/rutracker/preview':
            return 200, self.torrent_source
        if method == 'POST' and path == '/api/downloads/rutracker/auto/batch':
            return 200, {'item_ids': list(range(720, 720 + len(body['tracks'])))}
        if method == 'POST' and path == '/api/downloads/rutracker/auto':
            if not body.get('artist') or not body.get('title'):
                return 422, {'detail': 'Expected recording metadata'}
            self.auto_reads = 0
            return 200, {'item_id': 711}
        if method == 'GET' and path == '/api/downloads/711':
            self.auto_reads += 1
            base = {'id': 711, 'provider': 'rutracker', 'status': 'downloading', 'progress': 0,
                    'torrent': {'phase': 'transfer', 'received_bytes': 0, 'peers': 0, 'seeds': 0,
                                'download_rate': 0, 'candidate': self.torrent_source}}
            if self.auto_reads == 2:
                base['torrent'].update(received_bytes=3488000, peers=4, seeds=2, download_rate=128*1024)
                base['progress'] = .4
            if self.auto_reads >= 3:
                if self.auto_success:
                    base.update(status='done', progress=1, nd_song_id='fixture-flac')
                else:
                    base.update(status='needs_review', error='Пиры перестали отдавать данные.')
            return 200, base
        if method == 'GET' and path == '/api/downloads/710':
            self.rutracker_reads += 1
            if self.rutracker_reads == 1:
                return 200, {'status': 'downloading', 'progress': 0.6}
            return 200, {'status': 'done', 'warnings': ['RuTracker · Совпадение подтверждено']}
        if path in ('/api/downloads/707', '/api/downloads/items/707/retry'):
            with self.lock:
                if method == 'POST':
                    if self.download_item['status'] != 'failed':
                        return 409, {'detail': 'Duplicate retry'}
                    self.download_item.update(status='queued', error=None)
                return 200, dict(self.download_item)
        if method == 'POST' and path == '/api/listen/prefetch':
            return 200, {'ok': True}
        if method == 'POST' and path.startswith('/api/mixes/personal/') and path.endswith('/refresh'):
            series = path.split('/')[-2]
            groups = getattr(self, 'personal_groups', PERSONAL_GROUPS)
            if all(group['id'] != series for group in groups):
                return 404, {'detail': 'personal_mix_not_found'}
            self.personal_groups = [{**group, 'tracks': group['tracks'][::-1]}
                                    if group['id'] == series else group for group in groups]
            return 200, {'queued': True}
        if path == '/api/wave/presets' and method == 'GET':
            presets = [
                ('for_me', 'Для меня', {'mode': 'normal'}),
                ('favorites', 'Знакомое', {'mode': 'favorites', 'tuning': {'novelty': .15, 'new_artists': .10}}),
                ('discover', 'Открытия', {'mode': 'discover', 'tuning': {'novelty': .80, 'new_artists': .65}}),
                ('calm', 'Спокойное', {'mood': 'calm'}),
                ('energetic', 'Энергичное', {'mood': 'energetic'}),
                ('instrumental', 'Без вокала', {'language_policy': {
                    'mode': 'strict', 'languages': [], 'allow_instrumental': True,
                }}),
            ]
            return 200, [{'id': id_, 'name': name, 'revision': 2, 'builtin': True, 'options': options}
                         for id_, name, options in presets] + list(self.wave_presets.values())
        if path == '/api/wave/presets' and method == 'POST':
            self.wave_preset_counter += 1
            preset = {**body, 'id': f'custom_{self.wave_preset_counter}', 'revision': 1, 'builtin': False}
            self.wave_presets[preset['id']] = preset
            return 201, preset
        if method in ('PUT', 'DELETE') and path.startswith('/api/wave/presets/'):
            id_ = path.rsplit('/', 1)[1]
            stored = self.wave_presets.get(id_)
            if stored is None:
                return 404, {'detail': 'wave_preset_not_found'}
            if query.get('revision') != [str(stored['revision'])]:
                return 409, {'detail': 'wave_preset_changed'}
            if method == 'DELETE':
                del self.wave_presets[id_]
                return 204, {}
            stored = {**stored, **body, 'revision': stored['revision'] + 1}
            self.wave_presets[id_] = stored
            return 200, stored
        if method == 'POST' and path == '/api/wave/start':
            self.wave_number += 1
            sid = f'fixture-wave-{self.wave_number}'
            self.wave_start_bodies[sid] = body or {}
            if (body or {}).get('origin') == 'artist_mix':
                related = [{**track, 'artist': 'Related Artist', 'nd_artist_id': 'related-artist'}
                           for track in WAVE_TRACKS[30:34]]
                return 200, {'session_id': sid, 'tracks': related, 'pending': False}
            if preset := (body or {}).get('preset_id'):
                data = self.wave_presets.get(preset) or {'revision': 2, 'options': {'mode': 'discover'}}
                return 200, {'session_id': sid, 'tracks': WAVE_TRACKS[8:13], 'pending': False,
                             'preset_id': preset, 'preset_revision': data['revision'], 'buffer_revision': 1}
            if policy := (body or {}).get('language_policy'):
                self.wave_languages[sid] = policy
                if policy['mode'] != 'strict':
                    return 200, {'session_id': sid, 'tracks': WAVE_TRACKS[1:6], 'pending': False,
                                 'language_policy': policy}
                if self.wave_strict_pending:
                    return 200, {'session_id': sid, 'tracks': [], 'pending': True,
                                 'language_policy': policy}
                track = {**WAVE_TRACKS[0], 'ref': 'dz:fixture-vocal', 'vocal_language_ref': WAVE_TRACKS[0]['ref']}
                return 200, {'session_id': sid, 'tracks': [track], 'pending': False,
                             'language_policy': policy, 'deficit': 'language_candidates_exhausted'}
            return 200, {'session_id': sid, 'tracks':WAVE_TRACKS[:5], 'pending':True}
        if method == 'POST' and path.startswith('/api/wave/') and path.endswith('/next'):
            sid = path.split('/')[3]
            policy = self.wave_languages.get(sid)
            if policy and policy['mode'] == 'strict':
                return 200, {'session_id': sid, 'tracks': [], 'pending': False,
                             'language_policy': policy, 'deficit': 'language_candidates_exhausted'}
            excluded = set((body or {}).get('queued', []))
            return 200, {'session_id':sid, 'tracks':[t for t in WAVE_TRACKS if t['ref'] not in excluded][:5],
                         'pending':False, 'language_policy': policy}
        if method == 'POST' and path.startswith('/api/wave/') and path.endswith('/retire'):
            return 200, {}
        if method != 'GET':
            return 405, {'detail': 'Unexpected fixture mutation'}
        if path == '/api/search/providers' and query.get('picker') == ['true']:
            if query.get('provider') == ['hitmoz']:
                rows = [('hitmoz', 'fast', 320)]
            elif query.get('without_hitmoz') == ['true']:
                self.audio_picker_fallback.wait(8)
                rows = [('ytdlp', 'low', 96), ('hitmos_fm', 'strong', 256)]
            else:
                rows = [('hitmoz', 'fast', 320), ('hitmos_fm', 'strong', 256)]
            return 200, {'candidates': [
                {'provider': name, 'provider_id': key, 'title': 'Fixture Track',
                 'duration_s': 45, 'bitrate_kbps': rate, 'extra': {'audio_ext': 'mp3'}}
                for name, key, rate in rows], 'errors': []}
        if path.startswith('/api/nd/albums/fixture-release-') or path in ('/api/nd/albums/fixture-single', '/api/nd/albums/fixture-ep'):
            suffix = path.rsplit('/',1)[1]
            return 200, {**ALBUM, 'id': suffix, 'title': suffix,
                         'tracks': [{**TRACKS[0], 'ref': 'nd:' + suffix, 'album_title': suffix}]}
        if path in ('/api/listen', '/api/listen/source-info'):
            refs = query.get('ref', [])
            if len(refs) != 1 or refs[0] not in PLAYABLE_REFS | {"file:fixture:0", "file:fixture:1", "file:hitmoz:fast", "file:hitmos_fm:strong", "nd:fixture-flac"}:
                return 422, {'detail': 'Unknown fixture track reference'}
            return 200, {
                'stream_url': f'/api/listen/stream?ref={quote(refs[0], safe="")}' if self.listen_stream or query.get('compare') == ['1'] else '/fixture/audio.wav',
                'kind': 'full' if refs[0].startswith('file:') else 'library',
                'source_ref': refs[0], 'provider': 'Fixture',
                'codec': 'flac' if refs[0] == 'nd:fixture-flac' else 'pcm_s16le',
                'format': 'flac' if refs[0] == 'nd:fixture-flac' else 'wav',
                'bitrate_kbps': 850 if refs[0] == 'nd:fixture-flac' else 256, 'size_bytes': len(self.audio),
                'duration_s': 45.0, 'downloaded': refs[0].startswith('nd:'),
            }
        if path == '/api/search' and query.get('q') == ['all']:
            return 200, {'tracks':TRACKS,'library':[{'id':401,'nd_song_id':'fixture-1','title':'Fixture Track 1','artist':'Fixture Artist','album':'Fixture Album','duration_s':45}],'albums':[{'ref':'dz:fixture-album','title':'Search Album','artist':'Fixture Artist','year':2001}], 'artists':[{'ref':'dz:fixture-artist','name':'Search Artist','picture_url':'/fixture/cover.png?id=9000'}]}
        if path == '/api/search' and self.listen_stream:
            title = query.get('q', [''])[0].casefold()
            return 200, {'tracks': [track for track in [*TRACKS, PREVIEW_TRACK, UNAVAILABLE_TRACK]
                                    if title == track['title'].casefold()]}
        if path == '/api/catalog/youtube-views':
            if query.get('title') == ['Fixture Track 1']:
                return 200, {'view_count': 12345, 'url': 'https://www.youtube.com/watch?v=fixture_001'}
            return 200, {}
        if method == 'GET' and path.startswith('/api/catalog/track/'):
            reference = unquote(path.rsplit('/', 1)[-1])
            track = next((t for t in [*TRACKS, PREVIEW_TRACK, UNAVAILABLE_TRACK] if t['ref'] == reference), TRACKS[0])
            return 200, {**track, 'ref': reference, 'cover_url': '/fixture/cover.png?id=0'}
        routes = {
            '/api/mixes/personal': {'groups': getattr(self, 'personal_groups', PERSONAL_GROUPS)},
            '/api/starred': {'refs': [x['ref'] for x in TRACKS], 'song_ids': [], 'subjects': []},
            '/api/nd/home': {'recent': [ALBUM], 'frequent': [], 'starred': []},
            '/api/nd/liked': {'songs': TRACKS},
            '/api/mixes/today': {'onboarding': False, 'mix': {'title': 'Fixture Mix', 'tracks': TRACKS}},
            '/api/plays/recent': {'tracks': []},
            '/api/nd/albums': [ALBUM],
            '/api/nd/albums/fixture-album': {**ALBUM, 'tracks': TRACKS},
            '/api/nd/artists': [{'id':'fixture-artist','name':'Fixture Artist','album_count':1}],
            '/api/catalog/artist-album-counts': {
                key: value for key, value in (('Fixture Artist', 8), ('dz:fixture-artist', 4))
                if key in query.get('name', []) + query.get('ref', [])
            },
            '/api/nd/artists/fixture-artist': {'artist': {'id': 'fixture-artist', 'name': 'Fixture Artist'},
                                              'top_tracks': TRACKS, 'albums': DISCOGRAPHY, 'singles': [
                                                  {**ALBUM, 'id': 'fixture-single', 'title': 'Fixture Single'},
                                                  {**ALBUM, 'id': 'fixture-ep', 'title': 'Fixture EP'}]},
            '/api/playlists/links': {'name':'Metadata links','tracks':[{**TRACKS[0], 'nd_artist_id':None, 'artist_ref':None}, {**TRACKS[1], 'ref':'', 'nd_song_id':None,'nd_artist_id':None,'artist_ref':None,'artist':'Absent Artist','nd_album_id':None,'album_ref':None}]},
            '/api/playlists/large': {'name':'Large artwork fixture','tracks':LARGE_TRACKS},
            '/api/playlists': [PLAYLIST],
            '/api/playlists/fixture-playlist': {**PLAYLIST, 'tracks': TRACKS},
            '/api/search/providers': {'candidates':[{'provider':'fixture','provider_id':str(i),'title':f'Provider Track {i}','artist':'Provider Artist','duration_s':45-i*10,
                'bitrate_kbps': 256, 'extra':{'size_mb': 1.4, 'audio_ext':'wav'}} for i in range(2)],'errors':[]},
            '/api/search': {'tracks': TRACKS, 'albums': [], 'artists': []},
            '/api/downloads': [
                {'id': 709, 'status': 'done', 'track_ref': 'dz:saved', 'nd_song_id': 'fixture-1',
                 'title': 'Saved', 'artist': '', 'album': None, 'star': True},
                {'id': 708, 'status': 'done', 'nd_song_id': 'fixture-2',
                 'title': 'A very long downloaded fixture track with enough text to change the player width',
                 'artist': 'Fixture Artist and a very long credit', 'album': 'A very long album title'},
            ] if query.get('status') == ['done'] else [*self.confirmed_batch, dict(self.download_item)],
        }
        return (200, routes[path]) if path in routes else (404, {'detail': 'Unexpected fixture route'})


class ColdStartFixture(Fixture):
    def __init__(self, *, report_onboarding=True):
        super().__init__()
        self.report_onboarding = report_onboarding
        self.picked = []

    def response(self, method, path, body, query):
        if path == '/api/nd/home':
            return 404, {'detail': 'Не найдено в библиотеке'}
        if path == '/api/mixes/today' and not self.picked:
            return 200, {'onboarding': self.report_onboarding, 'mix': None}
        if path == '/api/wave/start' and not self.picked and not (body or {}).get('seed'):
            return 409, {'detail': 'Волне не от чего оттолкнуться'}
        if path == '/api/taste/onboarding':
            artists = [{'ref': f'dz:{i}', 'name': f'Artist {i}',
                        'picture_small_url': f'/fixture/cover.png?id={10000 + i}'} for i in range(1, 21)]
            q = query.get('q', [''])[0].casefold()
            return 200, {'needed': not self.picked, 'selected': [],
                         'suggestions': [a for a in artists if q in a['name'].casefold()]}
        if path == '/api/taste/artists' and method == 'POST':
            with self.lock:
                self.picked = body['artist_refs']
            return 200, {'artists': self.picked}
        return super().response(method, path, body, query)


@contextmanager
def backend(fixture=None):
    fixture = fixture or Fixture()

    class Handler(BaseHTTPRequestHandler):
        protocol_version = 'HTTP/1.1'

        def log_message(self, *_):
            pass

        def do_GET(self):
            self.handle_request()

        def do_POST(self):
            self.handle_request()

        def do_HEAD(self):
            self.handle_request()

        def do_PUT(self):
            self.handle_request()

        def do_DELETE(self):
            self.handle_request()

        def handle_request(self):
            parsed = urlsplit(self.path)
            path, query = parsed.path, parse_qs(parsed.query)
            body = None
            if self.command in ('POST', 'PUT'):
                try:
                    body = json.loads(self.rfile.read(int(self.headers.get('Content-Length', 0))))
                except (ValueError, TypeError):
                    self.send_error(400)
                    return
            with fixture.lock:
                failed = path in fixture.failures
                delay = fixture.delays.get(path, 0)
            if delay:
                time.sleep(delay)
            headers = {}
            if path == '/fixture/cover.png' and not failed:
                data, status = (fixture.image(query) if hasattr(fixture,"image") else fixture.cover), 200
                headers = {'Content-Type':'image/png'}
            elif path == '/api/listen/stream' and query.get('ref') in ([PREVIEW_TRACK['ref']], [UNAVAILABLE_TRACK['ref']]):
                preview = query['ref'] == [PREVIEW_TRACK['ref']]
                status = 503 if preview else 404
                detail = 'Полная версия пока недоступна. Осталось превью.' if preview else 'Трек не нашёлся ни в одном источнике'
                data = json.dumps({'detail': detail}).encode()
                headers = {'Content-Type': 'application/json'}
            elif (path.startswith('/fixture/audio') or (path == '/api/listen/stream' and (fixture.listen_stream or query.get('compare') == ['1']))) and self.command in ('GET', 'HEAD') and not failed:
                if path == '/api/listen/stream':
                    media = getattr(fixture, 'stream_audio', {}).get(query.get('ref', [''])[0],
                                                                        (fixture.audio, 'audio/wav'))
                else:
                    media = (fixture.audio, 'audio/wav') if path == '/fixture/audio.wav' else fixture.extra_audio.get(path)
                data, content_type = media or (b'', 'application/octet-stream')
                status = 200 if data else 404
                headers = {'Content-Type': content_type, 'Accept-Ranges': 'bytes'}
                if path == '/api/listen/stream':
                    headers['X-HomeMusic-Listen-Kind'] = 'library'
                requested_range = self.headers.get('Range')
                if requested_range:
                    try:
                        first, last = requested_range.removeprefix('bytes=').split('-', 1)
                        start = int(first)
                        end = min(int(last) if last else len(data)-1, len(data)-1)
                        if not (0 <= start <= end):
                            raise ValueError()
                        headers['Content-Range'] = f'bytes {start}-{end}/{len(data)}'
                        data, status = data[start:end+1], 206
                    except ValueError:
                        data, status = b'', 416
            else:
                status, value = (503, {'detail': 'Controlled fixture failure'}) if failed else fixture.response(self.command, path, body, query)
                data = json.dumps(value).encode()
                headers['Content-Type'] = 'application/json'
                if path == '/api/auth/login' and status == 200:
                    headers['Set-Cookie'] = 'hm_session=fixture; Path=/'
            with fixture.lock:
                recorded = {'method': self.command, 'path': path, 'query': query, 'status': status}
                if path.startswith('/api/downloads/rutracker') or self.command == 'POST' and path == '/api/downloads':
                    recorded['body'] = body
                fixture.requests.append(recorded)
            self.send_response(status)
            for name, value in headers.items():
                self.send_header(name, value)
            self.send_header('Content-Length', str(len(data)))
            self.end_headers()
            if self.command != 'HEAD':
                try:
                    self.wfile.write(data)
                except (BrokenPipeError, ConnectionResetError):
                    pass

    server = ThreadingHTTPServer(('127.0.0.1', 0), Handler)
    server.daemon_threads = True
    thread = threading.Thread(target=server.serve_forever, kwargs={'poll_interval': .1}, daemon=True)
    thread.start()
    try:
        yield fixture, f'http://127.0.0.1:{server.server_port}'
    finally:
        server.shutdown()
        server.server_close()
        thread.join(timeout=2)
