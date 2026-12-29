import { useEffect, useMemo, useRef, useState, type ReactNode } from 'react';
import { api, errorMessage, isAbort, peekCache, withQuery } from '../api/client';
import type { Candidate, LibTrackOut, ProviderSearchOut, SearchOut, SearchTracksOut, TrackOut } from '../api/types';
import { ArtistBubble, ReleaseCard, TrackRow } from '../components/catalog';
import { TrackMenuButton } from '../components/TrackMenu';
import { CandidateRow, fileRef } from '../components/candidate';
import { Icon } from '../components/Icon';
import { LikeButton } from '../components/LikeButton';
import { WaveCard } from '../components/Wave';
import { Button, Empty, ErrorState, IconButton, Notice, SectionTitle, Segmented, SkeletonRows, Spinner, cx } from '../components/ui';
import { startDownload } from '../lib/actions';
import { useHubEvent } from '../lib/events';
import { fmtDuration } from '../lib/format';
import { useAsync, useDebounced, useRememberScrollX, type AsyncState } from '../lib/hooks';
import { markQueued, useListen } from '../lib/listen';
import { playSearchTrack } from '../lib/wave';
import { Link, navigate } from '../lib/router';
import { MixCard } from './Mix';

export type SearchTab = 'catalog' | 'files' | 'reuploads';

export const searchTab = (v: string | null): SearchTab => (v === 'files' || v === 'reuploads' ? v : 'catalog');

export function SearchPage({ initialQuery, initialTab }: { initialQuery: string; initialTab: SearchTab }) {
  const [q, setQ] = useState(initialQuery);
  const [tab, setTab] = useState<SearchTab>(initialTab);
  const dq = useDebounced(q.trim(), 400);
  const catalogQ = useDebounced(q.trim(), 210);
  const localQ = useDebounced(q.trim(), 40);
  const [focused, setFocused] = useState(false);
  const suggest = focused && tab === 'catalog' && localQ.length >= 2 && localQ === q.trim();
  const local = useAsync((s) => api.searchLocal(localQ, s).then((out) => ({ q: localQ, out })), [localQ], suggest);
  const hints = suggest && local.data?.q === localQ ? local.data.out : undefined;
  const completions = [...new Set([
    ...(hints?.suggestions ?? []),
    ...(hints?.collections ?? []).map((collection) => collection.title),
    ...(hints?.library ?? []).map((t) => t.artist + ' ' + t.title),
  ])].filter((v) => v.toLowerCase() !== localQ.toLowerCase()).slice(0, 4);
  const inputRef = useRef<HTMLInputElement>(null);
  const [historyError, setHistoryError] = useState<string>();

  // Keep the query in the URL so "back" from an artist/album restores the results.
  useEffect(() => {
    const target = withQuery('/search', { q: dq, tab: tab === 'catalog' ? undefined : tab });
    if (window.location.hash !== '#' + target) navigate(target, { replace: true });
  }, [dq, tab]);

  // Record the query even if its search results are already cached. Tabs share one history.
  useEffect(() => {
    if (dq.length < 2) return;
    let active = true;
    api.rememberSearch(dq).then(
      () => { if (active) setHistoryError(undefined); },
      (e) => { if (active) setHistoryError(`Не удалось сохранить запрос в истории. ${errorMessage(e)}`); },
    );
    return () => { active = false; };
  }, [dq]);

  // External navigation to /search?q=… (links, tab bar) replaces the query.
  useEffect(() => {
    setQ((cur) => (cur.trim() === initialQuery ? cur : initialQuery));
  }, [initialQuery]);
  useEffect(() => setTab(initialTab), [initialTab]);

  useEffect(() => {
    if (!initialQuery) inputRef.current?.focus();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  return (
    <div>
      <header className="pt-safe sticky top-0 z-20 bg-bg/95 px-4 pb-3 backdrop-blur">
        <h1 className="pb-3 pt-4 text-2xl font-bold">Поиск</h1>
        <div className="relative" onBlur={(e) => {
          if (!e.currentTarget.contains(e.relatedTarget)) setFocused(false);
        }}>
          <div className="relative">
            <Icon name="search" size={20} className="pointer-events-none absolute left-3.5 top-1/2 -translate-y-1/2 text-dim" />
            <input
              ref={inputRef}
              type="search"
              maxLength={512}
              enterKeyHint="search"
              className="input h-14 rounded-full pl-11 pr-11"
              placeholder="Исполнитель, альбом или трек"
              aria-label="Поиск"
              value={q}
              onChange={(e) => setQ(e.target.value)}
              onFocus={() => setFocused(true)}
              onKeyDown={(e) => {
                if (e.nativeEvent.isComposing) return;
                if (e.key === 'Escape' && completions.length) {
                  e.preventDefault();
                  setFocused(false);
                }
                if (e.key === 'Enter') e.currentTarget.blur();
              }}
              onInput={() => setFocused(true)}
            />
            {q && (
              <IconButton
                icon="x"
                label="Очистить"
                className="absolute right-0.5 top-1/2 -translate-y-1/2 text-muted"
                onClick={() => {
                  setQ('');
                  inputRef.current?.focus();
                }}
              />
            )}
          </div>
          {completions.length > 0 && (
            <div className="no-scrollbar mt-2 flex gap-2 overflow-x-auto" aria-label="Подсказки" role="group" aria-live="polite">
              {completions.map((name) => (
                <button type="button" key={name}
                  className="min-h-11 max-w-full shrink-0 truncate rounded-full bg-accent/10 px-4 text-sm text-accent hover:bg-accent/20"
                  onClick={() => { setQ(name); setFocused(false); }}>
                  {name}
                </button>
              ))}
            </div>
          )}
        </div>
        <div className="mt-3">
          <Segmented<SearchTab>
            label="Где искать"
            value={tab}
            onChange={setTab}
            options={[
              { value: 'catalog', label: 'Каталог' },
              { value: 'files', label: 'Файлы' },
              { value: 'reuploads', label: 'Без цензуры' },
            ]}
          />
        </div>
      </header>

      {historyError && <div className="px-4 pb-3"><Notice>{historyError}</Notice></div>}

      {!(tab === 'catalog' ? catalogQ : dq) ? (
        <>
          <MixCard />
          <WaveCard />
          <RecentSearches onPick={setQ} />
        </>
      ) : tab === 'catalog' ? (
        <CatalogResults q={catalogQ} />
      ) : tab === 'files' ? (
        <ProviderResults q={dq} />
      ) : (
        <ReuploadResults q={dq} />
      )}
    </div>
  );
}

function RecentSearches({ onPick }: { onPick: (q: string) => void }) {
  const res = useAsync((s) => api.searchHistory(s), []);
  const [expanded, setExpanded] = useState(false);
  const [clearing, setClearing] = useState(false);
  const [clearError, setClearError] = useState<string>();
  useHubEvent('search_history', () => res.reload(true));
  useHubEvent('reconnect', () => res.reload(true));
  useEffect(() => {
    const wake = () => { if (document.visibilityState === 'visible') res.reload(true); };
    document.addEventListener('visibilitychange', wake);
    window.addEventListener('hm:resume', wake);
    window.addEventListener('focus', wake);
    window.addEventListener('online', wake);
    return () => {
      document.removeEventListener('visibilitychange', wake);
      window.removeEventListener('hm:resume', wake);
      window.removeEventListener('focus', wake);
      window.removeEventListener('online', wake);
    };
  }, [res.reload]);

  const clear = async () => {
    setClearing(true);
    setClearError(undefined);
    try {
      await api.clearSearchHistory();
      res.reload(true);
    } catch (e) {
      setClearError(`Не удалось очистить историю. ${errorMessage(e)}`);
    } finally {
      setClearing(false);
    }
  };

  const recent = res.data?.queries ?? [];
  if (!res.data && res.loading) return <SkeletonRows n={3} />;
  if (res.error && !recent.length) return <ErrorState text={res.error} onRetry={() => res.reload()} />;
  if (!recent.length) {
    return <Empty icon="search" title="Что будем слушать?" text="Ищите по каталогу Deezer и hitmoz, по своей библиотеке или по файлам в источниках." />;
  }
  return (
    <div>
      <SectionTitle
        right={
          <Button
            small
            variant="ghost"
            disabled={clearing}
            onClick={() => void clear()}
          >
            Очистить
          </Button>
        }
      >
        Недавние запросы
      </SectionTitle>
      {(clearError || res.error) && <div className="px-4 pb-3"><Notice>{clearError || res.error}</Notice></div>}
      <ul id="recent-searches-list">
        {(expanded ? recent : recent.slice(0, 8)).map((r) => (
          <li key={r}>
            <button type="button" className="flex min-h-12 w-full items-center gap-3 px-4 text-left hover:bg-fg/5" onClick={() => onPick(r)}>
              <Icon name="search" size={18} className="text-dim" />
              <span className="truncate">{r}</span>
            </button>
          </li>
        ))}
      </ul>
      {recent.length > 8 && (
        <div className="px-4 py-2">
          <Button variant="ghost" aria-expanded={expanded} aria-controls="recent-searches-list" onClick={() => setExpanded((v) => !v)}>
            {expanded ? 'Свернуть' : 'Показать ещё'}
          </Button>
        </div>
      )}
    </div>
  );
}

/** Tracks of the list from its end at which the next page starts loading. */
const MORE_AT = 10;

interface MoreTracks {
  q: string;
  first: SearchOut | undefined;
  pages: TrackOut[][];
  next: number | null;
  loading: boolean;
  failed: boolean;
}

/** Pages loaded earlier for this search are still in the request cache: "back" to the results gets them (and the
 * scroll position) again at once. */
function restoreMore(q: string, first: SearchOut | undefined): MoreTracks {
  const pages: TrackOut[][] = [];
  let next = first?.tracks_next ?? null;
  for (let p: SearchTracksOut | undefined; next !== null && (p = peekCache(withQuery('/api/search/tracks', { q, offset: next }))); ) {
    pages.push(p.tracks);
    next = p.next_offset ?? null;
  }
  return { q, first, pages, next, loading: false, failed: false };
}

/** The search's tracks, more of them as the list is scrolled (GET /api/search/tracks): the next page is asked for
 * when the row `MORE_AT` from the end comes into view, until the catalog has no more. */
function useMoreTracks(q: string, first: SearchOut | undefined) {
  const [st, setSt] = useState(() => restoreMore(q, first));
  const ctl = useRef<AbortController | null>(null);
  let cur = st;
  if (st.q !== q || st.first !== first) {
    cur = restoreMore(q, first);
    setSt(cur);
  }
  // a new search: the page being loaded for the old one is not needed
  useEffect(() => () => ctl.current?.abort(), [q, first]);

  const tracks = useMemo(() => {
    const seen = new Set<string>();
    return [...(cur.first?.tracks ?? []), ...cur.pages.flat()].filter((t) => !seen.has(t.ref) && !!seen.add(t.ref));
  }, [cur.first, cur.pages]);

  const loadMore = () => {
    if (cur.loading || cur.next === null) return;
    const { q: forQ, first: forFirst, next } = cur;
    const c = new AbortController();
    ctl.current?.abort();
    ctl.current = c;
    const same = (s: MoreTracks) => s.q === forQ && s.first === forFirst;
    setSt((s) => (same(s) ? { ...s, loading: true, failed: false } : s));
    api.searchTracks(forQ, next, c.signal).then(
      (p) => setSt((s) => (same(s) && !c.signal.aborted ? { ...s, pages: [...s.pages, p.tracks], next: p.next_offset ?? null, loading: false } : s)),
      (e) => {
        if (c.signal.aborted || isAbort(e)) return;
        setSt((s) => (same(s) ? { ...s, loading: false, failed: true } : s));
      },
    );
  };

  // the row MORE_AT from the end (the last one in a short list) is watched; when the list grows, the next one is
  const trigger = cur.next !== null && !cur.loading && !cur.failed ? Math.max(0, tracks.length - MORE_AT) : -1;
  const sentinel = useRef<HTMLDivElement>(null);
  const loadRef = useRef(loadMore);
  loadRef.current = loadMore;
  useEffect(() => {
    const el = sentinel.current;
    if (trigger < 0 || !el || typeof IntersectionObserver === 'undefined') return;
    // a row above the screen counts too: a fast fling may pass it between two frames
    const o = new IntersectionObserver((entries) => {
      if (entries.some((e) => e.isIntersecting || e.boundingClientRect.bottom < 0)) loadRef.current();
    });
    o.observe(el);
    return () => o.disconnect();
  }, [trigger, tracks]);

  return { tracks, trigger, sentinel, loading: cur.loading, failed: cur.failed, loadMore };
}

function CatalogResults({ q }: { q: string }) {
  const res = useAsync((s) => api.search(q, s).then((out) => ({ q, out })), [q]);
  const data = res.data?.q === q ? res.data.out : peekCache<SearchOut>(withQuery('/api/search', { q }));
  const more = useMoreTracks(q, data);
  const artistsRow = useRememberScrollX(`search:${q}:artists`);
  const albumsRow = useRememberScrollX(`search:${q}:albums`);
  if (res.loading && !data) return <SkeletonRows n={8} />;
  if (res.error) return <ErrorState text={res.error} onRetry={() => res.reload()} />;
  if (!data) return null;
  const owned = new Set(data.tracks.map((t) => t.library_track_id));
  const library = data.library.filter((t) => !owned.has(t.id));
  const order = data.track_order?.length ? data.track_order : data.tracks.map((t) => t.ref);
  const top = data.best_artist === false ? order.filter((ref) =>
    data.tracks.some((t) => t.ref === ref) || library.some((t) => t.nd_song_id && ref === 'nd:' + t.nd_song_id),
  ).slice(0, 3) : [];
  const lead = data.tracks.filter((t) => top.includes(t.ref)).length;
  const otherLocal = library.filter((t) => !top.includes('nd:' + t.nd_song_id));
  const localRow = (t: LibTrackOut) => (
    <LibraryTrackRow key={'local-' + t.id} t={t} onPlay={t.nd_song_id ? () => void playSearchTrack({
      ref: 'nd:' + t.nd_song_id, nd_song_id: t.nd_song_id, title: t.title, artist: t.artist,
      album: t.album ?? undefined, duration_s: t.duration_s,
    }) : undefined} />
  );
  const trackRow = (t: TrackOut, i: number) => (
    <div key={t.ref}>
      {i === more.trigger && <div ref={more.sentinel} aria-hidden />}
      <TrackRow track={t} showAlbum fromSearch />
    </div>
  );
  const collections = data.collections ?? [];
  const topTrack = data.tracks.find((t) => t.ref === top[0]);
  const topLocal = library.find((t) => top[0] === 'nd:' + t.nd_song_id);
  const topArtist = data.best_artist ? data.artists[0] : undefined;
  const hero = topTrack ?? topLocal;
  const empty = !data.library.length && !data.artists.length && !data.albums.length && !data.tracks.length && !collections.length;
  return (
    <div className="pb-4">
      {data.errors.length > 0 && (
        <div className="px-4 pt-2">
          <Notice>{data.errors.join('. ')}</Notice>
        </div>
      )}
      {empty && <Empty icon="search" title="Ничего не найдено" text="Попробуйте другое написание или поищите среди файлов в источниках." />}

      {(hero || topArtist || top.length > 0) && (
        <div className="grid gap-3 px-2 md:grid-cols-[minmax(215px,1fr)_minmax(0,2fr)]">
          {(hero || topArtist) && (
            <section aria-label="Лучший результат" className="min-w-0">
              <SectionTitle>Лучший результат</SectionTitle>
              <div className="rounded-3xl bg-fg/5 p-4">
                {topArtist ? <ArtistBubble artist={topArtist} /> : hero && (
                  <button type="button" className="block w-full text-left" onClick={() => {
                    if (topTrack) void playSearchTrack({
                      ref: topTrack.ref, title: topTrack.title, artist: topTrack.artist, album: topTrack.album_title ?? undefined,
                      duration_s: topTrack.duration_s, nd_song_id: topTrack.nd_song_id,
                    });
                    else if (topLocal?.nd_song_id) void playSearchTrack({
                      ref: 'nd:' + topLocal.nd_song_id, title: topLocal.title, artist: topLocal.artist,
                      album: topLocal.album ?? undefined, nd_song_id: topLocal.nd_song_id, duration_s: topLocal.duration_s,
                    });
                  }}>
                    {topTrack?.cover_small_url && <img src={topTrack.cover_small_url} alt="" className="mb-3 size-24 rounded-2xl object-cover" />}
                    <span className="block truncate text-xl font-semibold">{hero.title}</span>
                    <span className="block truncate text-sm text-muted">Трек · {hero.artist}</span>
                  </button>
                )}
              </div>
            </section>
          )}
          {top.length > 0 && (
            <section aria-label="Лучшие совпадения" className="min-w-0">
              <SectionTitle>Треки</SectionTitle>
              <div className="rounded-3xl bg-fg/5">
                {top.map((ref) => {
                  const index = more.tracks.findIndex((t) => t.ref === ref);
                  if (index >= 0) return trackRow(more.tracks[index], index);
                  const item = library.find((t) => ref === 'nd:' + t.nd_song_id);
                  return item && localRow(item);
                })}
              </div>
            </section>
          )}
        </div>
      )}

      {collections.length > 0 && (
        <section aria-label="Плейлисты и миксы">
          <SectionTitle>Плейлисты и миксы</SectionTitle>
          <div className="no-scrollbar flex gap-3 overflow-x-auto px-4">
            {collections.map((item) => (
              <Link key={item.kind + ':' + item.id} to={`/${item.kind}/${encodeURIComponent(item.id)}`}
                className="w-36 shrink-0 rounded-2xl p-2 hover:bg-fg/5">
                {item.cover_url
                  ? <img src={item.cover_url} alt="" className="mb-2 aspect-square w-full rounded-xl object-cover" />
                  : <span className="mb-2 flex aspect-square items-center justify-center rounded-xl bg-accent/10 text-accent">
                    <Icon name="playlist" size={32} />
                  </span>}
                <span className="block truncate text-sm font-semibold">{item.title}</span>
                <span className="text-xs text-muted">{item.kind === 'mix' ? 'Микс' : 'Плейлист'}</span>
              </Link>
            ))}
          </div>
        </section>
      )}

      {data.artists.length > (topArtist ? 1 : 0) && (
        <section aria-label="Исполнители">
          <SectionTitle>Исполнители</SectionTitle>
          <div ref={artistsRow} className="no-scrollbar flex gap-3 overflow-x-auto px-4 pb-1">
            {data.artists.filter((a) => a.ref !== topArtist?.ref).map((a) => (
              <ArtistBubble key={a.ref} artist={a} />
            ))}
          </div>
        </section>
      )}

      {otherLocal.length > 0 && (
        <section aria-label="В библиотеке">
          <SectionTitle>В библиотеке</SectionTitle>
          {otherLocal.slice(0, 5).map(localRow)}
        </section>
      )}

      {data.albums.length > 0 && (
        <section aria-label="Альбомы">
          <SectionTitle>Альбомы</SectionTitle>
          <div ref={albumsRow} className="no-scrollbar flex gap-4 overflow-x-auto px-4 pb-1">
            {data.albums.map((a) => (
              <div key={a.ref} className="w-36 shrink-0">
                <ReleaseCard album={a} showArtist />
              </div>
            ))}
          </div>
        </section>
      )}

      {(more.tracks.length > lead || more.loading || more.failed) && (
        <section aria-label="Треки">
          {more.tracks.length > lead && <SectionTitle>Треки</SectionTitle>}
          {more.tracks.slice(lead).map((t, i) => trackRow(t, i + lead))}
          {more.loading && (
            <div className="flex justify-center py-4 text-muted" role="status" aria-label="Загружаю ещё">
              <Spinner size={20} />
            </div>
          )}
          {more.failed && (
            <div className="flex items-center justify-center gap-3 px-4 py-3 text-sm text-muted">
              Не удалось загрузить ещё
              <Button small variant="ghost" onClick={more.loadMore}>
                Повторить
              </Button>
            </div>
          )}
        </section>
      )}
    </div>
  );
}

function LibraryTrackRow({ t, onPlay }: { t: LibTrackOut; onPlay?: () => void }) {
  const inner = (
    <>
      <span className="flex h-12 w-12 shrink-0 items-center justify-center rounded-md bg-accent/10 text-accent">
        <Icon name="check" size={20} stroke={2.6} />
      </span>
      <div className="min-w-0 flex-1">
        <div className="truncate text-[15px]">{t.title}</div>
        <div className="truncate text-[13px] text-muted">{[t.artist, t.album].filter(Boolean).join(' · ')}</div>
      </div>
      <span className="shrink-0 text-xs tabular-nums text-dim">{fmtDuration(t.duration_s)}</span>
    </>
  );
  const row = t.album_id ? (
    <Link to={`/library/album/${t.album_id}`} className="flex min-h-16 min-w-0 flex-1 items-center gap-3 py-2 pl-4 hover:bg-fg/5">
      {inner}
    </Link>
  ) : (
    <div className="flex min-h-16 min-w-0 flex-1 items-center gap-3 py-2 pl-4">{inner}</div>
  );
  return (
    <div className="flex items-center pr-1">
      {row}
      {t.nd_song_id && <TrackMenuButton track={{ title: t.title, artist: t.artist, nd_song_id: t.nd_song_id }} />}
      <LikeButton songId={t.nd_song_id} title={t.title} className={cx('w-10', !onPlay && 'mr-1')} />
      {onPlay && <IconButton icon="play" label={`Слушать «${t.title}»`} onClick={onPlay} className="!text-accent" />}
    </div>
  );
}

/** Raw files from the regular sources. */
function ProviderResults({ q }: { q: string }) {
  const res = useAsync<ProviderSearchOut>((s) => api.searchProviders(q, s, 'sources'), [q]);
  return (
    <div className="pb-4">
      <p className="px-4 pt-1 text-xs text-muted">Сырые файлы из hitmoz, hitmos.fm и YouTube. Выберите конкретный файл, если автоматический выбор не подходит; ▷ — послушать его до скачивания.</p>
      <FileResults res={res} skeleton={6} empty={<Empty icon="search" title="Файлы не найдены" />} />
    </div>
  );
}

/** Re-uploads by small channels (slower: SoundCloud answers in ~7 s). */
function ReuploadResults({ q }: { q: string }) {
  const res = useAsync<ProviderSearchOut>((s) => api.searchProviders(q, s, 'reuploads'), [q]);
  return (
    <div className="pb-4">
      <p className="px-4 pt-1 text-xs text-muted">
        Копии с маленьких каналов YouTube и SoundCloud: там выкладывают треки, которые после закона 2026 года отредактировали в официальных версиях. Перед скачиванием их можно послушать.
      </p>
      <FileResults res={res} skeleton={4} empty={<Empty icon="search" title="Перезаливов не нашлось" />} />
    </div>
  );
}

function FileResults({ res, skeleton, empty }: { res: AsyncState<ProviderSearchOut>; skeleton: number; empty: ReactNode }) {
  const [queued, setQueued] = useState<Record<string, 'busy' | 'done'>>({});

  const download = async (c: Candidate) => {
    const key = `${c.provider}:${c.provider_id}`;
    setQueued((m) => ({ ...m, [key]: 'busy' }));
    const r = await startDownload({ items: [{ artist: c.artist, title: c.title, explicit: c.explicit ?? null, duration_s: c.duration_s ?? null, candidate: c }] });
    if (r) markQueued(fileRef(c)); // the player shows it too
    setQueued((m) => {
      const next = { ...m };
      if (r) next[key] = 'done';
      else delete next[key];
      return next;
    });
  };

  if (res.loading) return <SkeletonRows n={skeleton} />;
  if (res.error) return <ErrorState text={res.error} onRetry={() => res.reload()} />;
  const data = res.data;
  if (!data) return null;
  return (
    <>
      {data.errors.length > 0 && (
        <div className="px-4 pt-2">
          <Notice>{data.errors.join('. ')}</Notice>
        </div>
      )}
      {!data.candidates.length && empty}
      <ul className="divide-y divide-line/60">
        {data.candidates.map((c) => {
          const key = `${c.provider}:${c.provider_id}`;
          return (
            <li key={key}>
              <CandidateRow c={c} queue={data.candidates} fromSearch action={<FileAction c={c} st={queued[key]} onDownload={() => download(c)} />} />
            </li>
          );
        })}
      </ul>
    </>
  );
}

/** «Скачать этот файл», or «В очереди» once it is queued (here, or from the player while it played). */
function FileAction({ c, st, onDownload }: { c: Candidate; st?: 'busy' | 'done'; onDownload: () => void }) {
  const dl = useListen((s) => s.downloads.get(fileRef(c)));
  if (st === 'done' || dl)
    return (
      <span className="inline-flex items-center gap-1 text-sm text-accent">
        <Icon name="check" size={16} /> {dl === 'done' ? 'В библиотеке' : 'В очереди'}
      </span>
    );
  return (
    <Button small icon="download" busy={st === 'busy'} onClick={onDownload}>
      Скачать этот файл
    </Button>
  );
}
