import { useSyncExternalStore } from 'react';
import { ApiError, api } from '../api/client';
import type { PlayEventIn, WaveLanguagePolicy, WaveOptions, WaveOrigin, WaveOut, WavePreset, WaveSeedIn, WaveTrackOut } from '../api/types';
import { EMBEDDED } from './embedded';
import { getListenState, listen, listenAll, replaceUpcoming, type ListenTrack } from './listen';
import { canPlayAll, canPlayWave, NATIVE_PLAYING_EVENT, playHubItems, playWave } from './player';
import { newEventId, onPlayEvent } from './plays';
import { toast, toastError } from './ui';

/** «Моя волна» (MIXES.md 7): an endless stream the Hub picks for the user, 5 tracks at a time
 * (`POST /api/wave/start`, then `POST /api/wave/{id}/next`).
 *
 * In a browser (and app versions whose player doesn't play catalog tracks) the page's own mini player plays it
 * (`lib/listen.ts`, context `wave:<id>`): each time a wave track starts, and after a ♥ of one, the events since the
 * last call go to the Hub with the refs still ahead, and the answer replaces them (`replaceUpcoming`) — so the
 * stream is picked again after every action. The same events go to /api/plays/events as always (the Hub stores an
 * event_id once).
 *
 * Inside the app (1.2.0+) one player plays, the native one: the wave is handed to it whole through the bridge
 * `playWave(waveJson)` (app 1.6.0+, `lib/player.ts`): the answer of /start; the app plays it and asks `next`
 * itself (`HubWave.kt`), with the same events. An app with `playQueue` but without `playWave` gets no wave
 * buttons (5 tracks without a continuation would be worse). Another list started in the page player ends the wave. */

/** The wave can play here: the page's own player, or the app's player that knows waves. */
export function canWave(): boolean {
  return !canPlayAll() || canPlayWave();
}

const RETRY_MS = 4000;
const LANGUAGE_UNSUPPORTED = 'Сервер не подтвердил выбор языка. Выберите «Любой язык» или попробуйте ещё раз.';
const LANGUAGE_EMPTY = 'Не нашлось треков с выбранным языком. Можно выбрать другой язык или снять ограничение.';

export function deficitMessage(deficit: WaveOut['deficit']) {
  if (deficit === 'mood_candidates_exhausted') return 'Пока мало треков с подтверждённым настроением. Попробуйте изменить фильтры.';
  if (deficit === 'genre_candidates_exhausted') return 'Мало треков выбранного жанра. Измените жанр или снимите ограничение.';
  return LANGUAGE_EMPTY;
}

interface Session {
  mood?: WaveOptions['mood'];
  id: string;
  title: string;
  context: string;
  refs: Set<string>;
  songs: Set<string>;
  languagePolicy: WaveLanguagePolicy | null;
  bufferRevision?: number;
  requestId?: string;
  deficit: WaveOut['deficit'];
  /** events of the wave's tracks not yet handed to the Hub */
  pending: PlayEventIn[];
  inFlight: PlayEventIn[];
  busy: boolean;
  again: boolean;
  retry?: number;
}

let session: Session | null = null;
let sessionAccount: number | null = null;
const SESSION_KEY = 'hm-wave-session:';
const PERSONAL_LANGUAGE_KEY = 'hm-wave-language:';
let personalLanguage: WaveLanguagePolicy | null = null;
let launchGeneration = 0;
window.addEventListener(NATIVE_PLAYING_EVENT, () => { launchGeneration++; starting = null; emit(); });
let starting: string | null = null; // the seed being started ('' — the user's own wave)
const subscribers = new Set<() => void>();
let snapshot: { title: string | null; starting: string | null; languagePolicy: WaveLanguagePolicy | null; personalLanguage: WaveLanguagePolicy | null; deficit: WaveOut['deficit'] } =
  { title: null, starting: null, languagePolicy: null, personalLanguage: null, deficit: null };

function emit(save = true) {
  if (save) persistWave();
  snapshot = { title: session?.title ?? null, starting, languagePolicy: session?.languagePolicy ?? null,
    personalLanguage, deficit: session?.deficit ?? null };
  for (const fn of subscribers) fn();
}

function persistWave() {
  if (sessionAccount === null) return;
  try {
    const key = SESSION_KEY + sessionAccount;
    if (!session) localStorage.removeItem(key);
    else localStorage.setItem(key, JSON.stringify({ id: session.id, title: session.title,
      languagePolicy: session.languagePolicy, mood: session.mood, deficit: session.deficit,
      bufferRevision: session.bufferRevision, requestId: session.requestId,
      refs: [...session.refs], songs: [...session.songs], pending: [...session.inFlight, ...session.pending] }));
  } catch { /* The current wave can still play without storage. */ }
}

/** Continue the same server session, including events that were still awaiting acknowledgement. */
export function restoreWave(account: number | null) {
  if (sessionAccount === account) return;
  session = null;
  sessionAccount = account;
  personalLanguage = null;
  let storedLanguage = false;
  if (account !== null) {
    try {
      const raw = localStorage.getItem(PERSONAL_LANGUAGE_KEY + account);
      if (raw !== null) {
        storedLanguage = true;
        personalLanguage = JSON.parse(raw);
      }
    } catch { /* use the selected session's language if available */ }
  }
  const st = getListenState();
  if (account !== null && !canPlayAll() && st.track && st.context.startsWith('wave:')) {
    const id = st.context.slice('wave:'.length);
    let saved: { id?: string; title?: string; refs?: string[]; songs?: string[]; pending?: PlayEventIn[];
      mood?: WaveOptions['mood']; languagePolicy?: WaveLanguagePolicy | null; deficit?: WaveOut['deficit'];
      bufferRevision?: number; requestId?: string } | null = null;
    try { saved = JSON.parse(localStorage.getItem(SESSION_KEY + account) ?? 'null'); } catch { /* rebuild from the queue */ }
    if (saved?.id !== id) saved = null;
    if (!saved?.languagePolicy && !saved?.mood && st.queue.some((t) => t.playback_ref)) {
      // The audio queue can survive its wave snapshot, for example after a second tab starts another wave.
      // Without a saved policy, the remaining pinned tracks can play out and the browser stops asking for more.
      emit(false);
      return;
    }
    session = { id, title: typeof saved?.title === 'string' ? saved.title : 'Моя волна', context: st.context,
      refs: new Set([...(Array.isArray(saved?.refs) ? saved.refs.filter((r) => typeof r === 'string') : []), ...st.queue.map((t) => t.ref)]),
      songs: new Set(Array.isArray(saved?.songs) ? saved.songs.filter((r) => typeof r === 'string') : []),
      languagePolicy: saved?.languagePolicy ?? null, mood: saved?.mood, deficit: saved?.deficit ?? null,
      bufferRevision: saved?.bufferRevision, requestId: saved?.requestId,
      pending: Array.isArray(saved?.pending) ? saved.pending.filter((e) => e && typeof e.event_id === 'string') : [],
      inFlight: [], busy: false, again: false };
    if (!storedLanguage && session.title === 'Моя волна') rememberPersonalLanguage(session.languagePolicy);
  }
  emit();
}

window.addEventListener('pagehide', persistWave);

function rememberPersonalLanguage(policy: WaveLanguagePolicy | null) {
  personalLanguage = policy;
  if (sessionAccount === null) return;
  try {
    localStorage.setItem(PERSONAL_LANGUAGE_KEY + sessionAccount, JSON.stringify(policy));
  } catch { /* Keep it for this application session. */ }
}

function subscribe(fn: () => void) {
  subscribers.add(fn);
  return () => {
    subscribers.delete(fn);
  };
}

/** The playing wave's title (null — none) and the seed being started. */
export function useWave() {
  return useSyncExternalStore(subscribe, () => snapshot);
}

export const seedKey = (seed?: WaveSeedIn | null) => (seed?.by_artist ? 'artist:' : '') + (seed?.ref ?? seed?.nd_song_id ?? seed?.artist_ref ?? seed?.nd_artist_id ?? '');

type SeedTrack = { ref?: string | null; nd_song_id?: string | null; artist_ref?: string | null };
export function trackSeed(t: SeedTrack): WaveSeedIn | null {
  const ref = t.ref?.trim();
  if (ref && /^(dz|nd):.+/.test(ref)) return { ref };
  const id = t.nd_song_id?.trim();
  if (id) return { nd_song_id: id };
  return ref && /^file:[^:]+:.+/.test(ref) ? { ref } : null;
}
export function artistSeed(t: SeedTrack): WaveSeedIn | null {
  const ref = t.artist_ref?.trim();
  if (ref && /^dz:.+/.test(ref)) return { artist_ref: ref };
  const track = trackSeed(t);
  return track && !track.ref?.startsWith('file:') ? { ...track, by_artist: true } : null;
}

const listenTrack = (t: WaveTrackOut, policy: WaveLanguagePolicy | null): ListenTrack => ({
  ref: t.ref,
  offer: t.offer,
  playback_ref: t.wave_playback_ref ?? (policy ? t.vocal_language_ref ?? undefined : undefined),
  title: t.title,
  artist: t.artists?.length ? t.artists.join(', ') : t.artist,
  cover_url: t.cover_url,
  cover_small_url: t.cover_small_url,
  album_ref: t.album_ref,
  artist_ref: t.artist_ref,
  artists: (t.artists?.length ? t.artists : [t.artist]).map((name) =>
    ({ name, ...(t.artists?.length && name === t.artist && t.artist_ref ? { ref: t.artist_ref } : {}) })),
  album: t.album_title ?? undefined, isrc: t.isrc ?? undefined,
  year: t.release_date ? Number(t.release_date.slice(0, 4)) || undefined : undefined,
  duration_s: t.duration_s,
});

function remember(s: Session, w: WaveOut) {
  for (const t of w.tracks) {
    s.refs.add(t.ref);
    if (t.nd_song_id) s.songs.add(t.nd_song_id);
  }
}

function confirmsPolicy(w: WaveOut, requested: WaveLanguagePolicy): boolean {
  const confirmed = w.language_policy;
  const languages = (policy: WaveLanguagePolicy) => [...(policy.languages ?? [])].sort().join(',');
  return !!confirmed && confirmed.mode === requested.mode && languages(confirmed) === languages(requested)
    && Boolean(confirmed.allow_instrumental) === Boolean(requested.allow_instrumental)
    && Boolean(confirmed.allow_mixed) === Boolean(requested.allow_mixed)
    && Boolean(confirmed.allow_unknown) === Boolean(requested.allow_unknown)
    && w.tracks.every((track) => typeof track.vocal_language_ref === 'string' && !!track.vocal_language_ref.trim());
}

/** Starts the user's own wave, or one from a track or an artist («Волна по треку»). `origin` — where it was started
 * (INSIGHTS.md 6.3: analytics only, the Hub keeps it with the session). */
export async function startWave(seed: WaveSeedIn | null | undefined, origin: WaveOrigin,
  languagePolicy: WaveLanguagePolicy | null = null, preset?: WavePreset, options?: WaveOptions): Promise<boolean> {
  const mood = preset?.options.mood ?? options?.mood;
  if (options) languagePolicy = options.language_policy?.mode === 'strict' ? options.language_policy : null;
  if (preset) languagePolicy = preset.options.language_policy?.mode === 'strict' ? preset.options.language_policy : null;
  if ((starting !== null && !options && !preset) || (languagePolicy && (EMBEDDED || canPlayWave()))) return false;
  const launch = ++launchGeneration;
  const account = sessionAccount;
  const previous = !seed && session?.title === 'Моя волна'
    && getListenState().context === session.context ? session : null;
  starting = seedKey(seed);
  emit();
  try {
    let w = await api.waveStart({ origin, client: EMBEDDED ? 'pwa-app' : 'pwa',
      ...(preset ? { preset_id: preset.id, preset_revision: preset.revision }
        : options ?? { seed: seed ?? null, ...(languagePolicy ? { language_policy: languagePolicy } : {}) }) });
    if (sessionAccount !== account || launch !== launchGeneration ||
        (preset && (w.preset_id !== preset.id || w.preset_revision !== preset.revision))) {
      void api.retireWave(w.session_id).catch(() => undefined);
      return false;
    }
    if (languagePolicy || mood || options?.tuning?.strict_genre || preset?.options.tuning?.strict_genre) {
      const id = w.session_id;
      const deadline = Date.now() + 20000;
      const confirmed = () => (!languagePolicy || confirmsPolicy(w, languagePolicy)) && (!mood || w.mood === mood);
      while (confirmed() && !w.tracks.length && w.pending && Date.now() < deadline) {
        await new Promise<void>((resolve) => setTimeout(resolve, RETRY_MS));
        if (sessionAccount !== account || launch !== launchGeneration) {
          void api.retireWave(id).catch(() => undefined);
          return false;
        }
        w = await api.waveNext(id, { played: [], queued: [], buffer_revision: w.buffer_revision });
      }
      if (w.session_id !== id || !confirmed()) {
        void api.retireWave(id).catch(() => undefined);
        toast(mood && w.mood !== mood ? 'Сервер не подтвердил выбранное настроение.' : LANGUAGE_UNSUPPORTED, 'error');
        return false;
      }
    }
    if (sessionAccount !== account || launch !== launchGeneration || (previous && session !== previous)) {
      void api.retireWave(w.session_id).catch(() => undefined);
      return false;
    }
    if (!w.tracks.length && (!previous || w.pending || mood)) {
      void api.retireWave(w.session_id).catch(() => undefined);
      toast(w.deficit ? deficitMessage(w.deficit) : 'Волна пока пустая: попробуйте чуть позже', 'error');
      return false;
    }
    if (canPlayWave()) {
      end(); // a wave the page's own player had is over: the app's player plays now
      playWave(w);
      return true;
    }
    const s: Session = { id: w.session_id, title: w.title, context: `wave:${w.session_id}`, refs: new Set(), songs: new Set(),
      languagePolicy, mood, bufferRevision: w.buffer_revision,
      deficit: w.deficit ?? null, pending: [], inFlight: [], busy: false, again: false };
    remember(s, w);
    const tracks = w.tracks.map((track) => listenTrack(track, languagePolicy));
    // A wave is a new list even when its seed is already playing; listen() would only toggle pause.
    session = s;
    if (w.title === 'Моя волна') rememberPersonalLanguage(languagePolicy);
    if (previous) {
      replaceUpcoming(tracks, s.context);
      if (w.buffer_revision !== undefined) void api.retireWave(previous.id).catch(() => undefined);
    } else listenAll(tracks, { shuffle: false, context: s.context });
    if (tracks.length < 5 && w.pending) retry(s);
    return true;
  } catch (e) {
    if (launch === launchGeneration) toastError(e);
    return false;
  } finally {
    if (launch === launchGeneration) {
      starting = null;
      emit();
    }
  }
}

/** Play the selected search result, then continue with recommendations anchored to that recording. */
export async function playSearchTrack(track: ListenTrack) {
  const seed = trackSeed(track);
  const account = sessionAccount;
  const native = canPlayAll();
  const before = session;
  if (!native) {
    const current = getListenState();
    listen(track, undefined, 'search');
    if (current.track?.ref === track.ref && current.phase !== 'error') return;
  }
  const launch = ++launchGeneration;
  starting = null;
  emit();
  if (native && (!seed || !canPlayWave())) {
    playHubItems([track], 0, 'search');
    return;
  }
  if (!seed) return;
  try {
    const w = await api.waveStart({ seed, seed_as_anchor: !native, origin: 'search',
      client: EMBEDDED ? 'pwa-app' : 'pwa' });
    const stillCurrent = account === sessionAccount && launch === launchGeneration
      && (native || (getListenState().context === 'search' && getListenState().track === track));
    if (!stillCurrent) {
      void api.retireWave(w.session_id).catch(() => undefined);
      return;
    }
    if (native) {
      if (w.tracks.length) playWave(w);
      else {
        void api.retireWave(w.session_id).catch(() => undefined);
        playHubItems([track], 0, 'search');
      }
      return;
    }
    const s: Session = { id: w.session_id, title: w.title, context: `wave:${w.session_id}`,
      refs: new Set(), songs: new Set(), languagePolicy: null, bufferRevision: w.buffer_revision,
      deficit: w.deficit ?? null, pending: [], inFlight: [], busy: false, again: false };
    remember(s, w);
    const ahead = w.tracks.map((t) => listenTrack(t, null));
    session = s;
    replaceUpcoming(ahead, s.context);
    if (before?.bufferRevision !== undefined) void api.retireWave(before.id).catch(() => undefined);
    emit();
    if (ahead.length < 5 && w.pending) retry(s);
  } catch (error) {
    if (account !== sessionAccount || launch !== launchGeneration) return;
    if (native) playHubItems([track], 0, 'search');
    else if (getListenState().context === 'search' && getListenState().track === track) toastError(error);
  }
}

function retry(s: Session, delay = RETRY_MS) {
  window.clearTimeout(s.retry);
  s.retry = window.setTimeout(() => {
    if (session === s && getListenState().context === s.context) void ask();
  }, delay);
}

/** The events since the last call and the refs still ahead go to the Hub; its picks replace them. */
async function ask() {
  const s = session;
  if (!s) return;
  if (s.busy) {
    s.again = true;
    return;
  }
  window.clearTimeout(s.retry);
  s.busy = true;
  const played = s.pending.splice(0);
  s.inFlight = played;
  if (s.bufferRevision !== undefined) s.requestId ??= newEventId();
  persistWave();
  const st = getListenState();
  const queued = st.queue.slice(st.index + 1).map((t) => t.ref);
  try {
    const w = await api.waveNext(s.id, { played, queued, buffer_revision: s.bufferRevision, request_id: s.requestId });
    if (session !== s || getListenState().context !== s.context) return;
    if (s.mood && (w.session_id !== s.id || w.mood !== s.mood)) {
      replaceUpcoming([], s.context);
      toast('Сервер не подтвердил выбранное настроение.', 'error');
      end();
      return;
    }
    if (s.languagePolicy && (w.session_id !== s.id || !confirmsPolicy(w, s.languagePolicy))) {
      replaceUpcoming([], s.context);
      toast(LANGUAGE_UNSUPPORTED, 'error');
      end();
      return;
    }
    remember(s, w);
    s.bufferRevision = w.buffer_revision;
    s.requestId = undefined;
    const retainMoodBuffer = !!s.mood && w.pending && !w.tracks.length
      && !played.some((event) => event.kind === 'dislike');
    if (!retainMoodBuffer && (w.tracks.length || s.languagePolicy || s.mood || w.deficit)) {
      replaceUpcoming(w.tracks.map((track) => listenTrack(track, s.languagePolicy)), s.context);
    }
    const deficit = w.deficit ?? null;
    if (s.deficit !== deficit) {
      s.deficit = deficit;
      emit();
    }
    if (w.tracks.length < 5 && w.pending) retry(s);
    else if (s.mood && !w.tracks.length && deficit === 'mood_candidates_exhausted') retry(s, 15000);
  } catch (e) {
    if (e instanceof ApiError && (e.status === 404 || e.status === 409)) {
      if (e.status === 409) toast('Сессия волны обновилась в другом окне. Запустите волну снова.', 'error');
      end(); // the session is over (a day without it): the queue plays out
    } else {
      s.pending.unshift(...played);
      if (session === s && getListenState().context === s.context && !queued.length) retry(s);
    }
  } finally {
    s.inFlight = [];
    persistWave();
    s.busy = false;
    if (s.again && session === s) {
      s.again = false;
      void ask();
    }
  }
}

export function refreshWaveLanguage() {
  if (session?.languagePolicy && getListenState().context === session.context) void ask();
}

function end() {
  session = null;
  emit();
}

onPlayEvent((e) => {
  if (!['start', 'finish', 'skip', 'like', 'unlike', 'dislike', 'undislike'].includes(e.kind)) return;
  if ((e.target_type && e.target_type !== 'track') || e.reverts_event_id) return;
  const s = session;
  if (!s) return;
  if (getListenState().context !== s.context) return end(); // another list plays now
  if (!(e.ref && s.refs.has(e.ref)) && !(e.nd_song_id && s.songs.has(e.nd_song_id))) return;
  s.pending.push(e);
  persistWave();
  if (e.kind === 'start' || e.kind === 'like' || e.kind === 'dislike') void ask();
});
