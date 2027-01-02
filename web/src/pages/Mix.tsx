import { useEffect, useMemo, useState } from 'react';
import { ApiError, api } from '../api/client';
import type { CatalogArtist, MixMode, MixOut, MixSettingsOut, MixTodayOut, MixTrackOut, PersonalMixesOut } from '../api/types';
import { TrackRow, listenTrack } from '../components/catalog';
import { Icon } from '../components/Icon';
import { Button, Cover, ErrorState, IconButton, PageHeader, ProgressBar, Segmented, SkeletonRows, Spinner, cx } from '../components/ui';
import { fmtLength, plural } from '../lib/format';
import { useAsync, useDebounced, useInterval } from '../lib/hooks';
import { listen } from '../lib/listen';
import { canPlay, canPlayAll, playList, playTracks } from '../lib/player';
import { Link, goBack, navigate } from '../lib/router';
import { useSession } from '../lib/session';
import { attempt, toast } from '../lib/ui';

/** «Микс дня» (MIXES.md 6.4): the card at the top of the catalog, the mix's page and «Что вы слушаете?» for a user
 * without history. Everything comes from `GET /api/mixes/today`; songs that are not in the library yet download
 * quietly, so the page asks again while they do. */

const MODES: Array<{ value: MixMode; label: string; hint: string }> = [
  { value: 'normal', label: 'Обычный', hint: '40 % знакомого и 60 % нового' },
  { value: 'favorites', label: 'Любимое', hint: 'В основном то, что вы любите: 80 % знакомого' },
  { value: 'discover', label: 'Незнакомое', hint: 'Почти всё новое: 90 % песен, которых вы не слышали' },
];

const POLL_MS = 8000;
const BUILD_POLL_MS = 4000;
const PICK_MIN = 3;
const PICK_MAX = 5;

const songsWord = (n: number) => `${n} ${plural(n, ['песня', 'песни', 'песен'])}`;
const mixContext = (id: number) => `mix:${id}`;

/** Up to four different covers of the mix, 2×2; a single cover when there are fewer. Small covers (250 px) unless
 * `large`: the big single cover of the mix's own screen. */
export function MixCover({ tracks, className, large }: { tracks: readonly MixTrackOut[]; className?: string; large?: boolean }) {
  const covers = useMemo(() => {
    const small = [...new Set(tracks.map((t) => t.cover_small_url || t.cover_url).filter((c): c is string => !!c))];
    const big = large ? [...new Set(tracks.map((t) => t.cover_url).filter((c): c is string => !!c))] : [];
    return (small.length < 4 && big.length ? big : small).slice(0, 4);
  }, [tracks, large]);
  if (covers.length < 4)
    return covers.length ? (
      <Cover src={covers[0]} alt="" className={className} />
    ) : (
      <div className={cx('flex items-center justify-center rounded-md bg-gradient-to-br from-accent/60 to-accent/10 text-on-accent', className)}>
        <Icon name="sparkle" size={28} />
      </div>
    );
  return (
    <div className={cx('grid shrink-0 grid-cols-2 grid-rows-2 overflow-hidden rounded-md bg-raised', className)} aria-hidden>
      {covers.map((c) => (
        <img key={c} src={c} alt="" loading="lazy" decoding="async" referrerPolicy="no-referrer" className="h-full w-full object-cover" />
      ))}
    </div>
  );
}

/** Top of the catalog: today's mix, the build under way, or «Что вы слушаете?». */
export function MixCard() {
  const { me } = useSession();
  const res = useAsync((s) => api.mixToday(s), []);
  const personal = useAsync((s) => api.personalMixes(s), [me.id]);
  const [submitted, setSubmitted] = useState(false);
  const today = res.data;
  useInterval(() => { personal.reload(true); setSubmitted(false); }, submitted || personal.data?.building ? BUILD_POLL_MS : null);
  useInterval(() => res.reload(true), today && (today.building || (today.mix && today.mix.ready < today.mix.total)) ? POLL_MS : null);
  if (personal.data && Array.isArray(personal.data.groups)
      && (personal.data.groups.length > 0 || personal.data.building || submitted)) {
    return <PersonalMixShelf snapshot={personal.data} refreshing={submitted}
      onChanged={() => personal.reload(true)} onRefresh={() => setSubmitted(true)} />;
  }
  if (!today) return null;
  const { mix, building, onboarding, settings } = today;

  if (mix)
    return (
      <Link to={`/mix/${mix.id}`} className="mx-4 mt-3 flex items-center gap-3 rounded-xl bg-raised p-3 transition hover:bg-hover" aria-label={`Микс дня: ${mix.title}`}>
        <MixCover tracks={mix.tracks} className="h-20 w-20" />
        <div className="min-w-0 flex-1">
          <div className="text-xs font-semibold uppercase tracking-wide text-accent">Микс дня</div>
          <div className="line-clamp-2 font-bold leading-tight">{mix.title}</div>
          <div className="mt-0.5 line-clamp-2 text-[13px] leading-snug text-muted">{mix.description}</div>
          <div className="mt-1 text-xs text-dim">
            {songsWord(mix.total)}
            {mix.ready < mix.total && ` · качается ${mix.total - mix.ready}`}
          </div>
        </div>
        <Icon name="chevron" size={20} className="shrink-0 text-dim" />
      </Link>
    );

  if (building)
    return (
      <div className="mx-4 mt-3 flex items-center gap-3 rounded-xl bg-raised p-4" role="status">
        <Spinner className="text-accent" />
        <div className="min-w-0">
          <div className="font-bold">Собираем «Микс дня»</div>
          <div className="text-[13px] text-muted">Подбираем 50 песен по вашему вкусу — это займёт пару минут</div>
        </div>
      </div>
    );

  if (onboarding)
    return (
      <Link to="/taste" className="mx-4 mt-3 flex items-center gap-3 rounded-xl bg-accent/15 p-4 transition hover:bg-accent/20">
        <span className="flex h-12 w-12 shrink-0 items-center justify-center rounded-full bg-accent text-on-accent">
          <Icon name="sparkle" size={24} />
        </span>
        <div className="min-w-0 flex-1">
          <div className="font-bold">Что вы слушаете?</div>
          <div className="text-[13px] text-muted">Выберите 3–5 исполнителей — соберём для вас «Микс дня»</div>
        </div>
        <Icon name="chevron" size={20} className="shrink-0 text-dim" />
      </Link>
    );

  return (
    <div className="mx-4 mt-3 flex items-center gap-3 rounded-xl bg-raised p-4">
      <Icon name="sparkle" size={24} className="shrink-0 text-accent" />
      <div className="min-w-0 text-[13px] text-muted">
        <span className="font-semibold text-fg">«Микс дня»</span> появится в {settings.mix_hour}:00
      </div>
    </div>
  );
}

function PersonalMixShelf({ snapshot, refreshing, onChanged, onRefresh }: {
  snapshot: PersonalMixesOut;
  refreshing: boolean;
  onChanged: () => void;
  onRefresh: () => void;
}) {
  const [selection, select] = useState<string | null>(null);
  const [title, setTitle] = useState<string | null>(null);
  const group = snapshot.groups.find((group) => group.id === selection);
  const tracks = group?.tracks ?? [];
  const busy = refreshing || snapshot.building;
  async function refresh() {
    const result = await attempt(api.refreshPersonalMixes);
    if (result?.queued) onRefresh();
    else if (result) toast('Миксы уже собираются или недавно обновились', 'info');
  }
  async function rename(value: string | null) {
    if (!group || !await attempt(() => api.renamePersonalMix(group.id, value))) return;
    setTitle(null);
    onChanged();
  }
  function play() {
    if (!group || !tracks.length) return;
    const context = group.mix_id ? mixContext(group.mix_id) : 'personal_supermix';
    if (canPlayAll()) playTracks(tracks, undefined, context, 'mix_page');
    else if (canPlay()) playList(tracks.filter((track) => track.owned), (track) => track.nd_song_id);
    else listen(listenTrack(tracks[0]), tracks.map(listenTrack), context, 'mix_page');
  }
  return <section className="mx-4 mt-4">
    <div className="mb-2 flex items-center justify-between gap-2">
      <h2 className="text-lg font-bold">Мои миксы дня</h2>
      <Button icon="refresh" disabled={busy} onClick={() => void refresh()}>Обновить все</Button>
    </div>
    {busy && <p role="status" className="mb-2 text-sm text-muted">Собираем новые миксы…</p>}
    <div className="grid gap-2 sm:grid-cols-2 lg:grid-cols-3">
      {snapshot.groups.map((series) => <button key={series.id} type="button" aria-pressed={series.id === selection}
        className="flex items-center gap-3 rounded-xl bg-raised p-2 text-left hover:bg-hover"
        onClick={() => { select(series.id === selection ? null : series.id); setTitle(null); }}>
        <MixCover tracks={series.tracks} className="h-16 w-16" />
        <span className="min-w-0"><span className="block truncate font-semibold">{series.title}</span>
          <span className="text-sm text-muted">{songsWord(series.tracks.length)}</span></span>
      </button>)}
    </div>
    {group && <div className="mt-3 rounded-xl bg-raised py-2">
      <div className="flex flex-wrap items-center gap-2 px-2">
        <Button variant="primary" icon="play" disabled={!tracks.length} onClick={play}>Слушать</Button>
        {group.id !== 'supermix' && <Button onClick={() => setTitle(group.title)}>Переименовать</Button>}
        {title !== null && <form className="flex flex-wrap gap-2" onSubmit={(event) => {
          event.preventDefault();
          if (title.trim()) void rename(title);
        }}>
          <input className="input w-48" aria-label="Название микса" value={title} maxLength={256}
            onChange={(event) => setTitle(event.target.value)} />
          <Button type="submit" disabled={!title.trim()}>Сохранить</Button>
          <Button type="button" onClick={() => void rename(null)}>Сбросить имя</Button>
        </form>}
      </div>
      {tracks.map((track) => <TrackRow key={track.ref} track={track} link={false} queue={tracks} />)}
    </div>}
  </section>;
}

export function MixPage({ id }: { id: number }) {
  const { me } = useSession();
  // an unknown mix (an old link) is null: the page goes to today's
  const res = useAsync((s) => Promise.all([api.mix(id, s).catch((e) => (e instanceof ApiError && e.status === 404 ? null : Promise.reject(e))), api.mixToday(s)]), [id]);
  const [rebuilding, setRebuilding] = useState(false);
  const [modeBusy, setModeBusy] = useState(false);
  const mix: MixOut | null | undefined = res.data?.[0];
  const today: MixTodayOut | undefined = res.data?.[1];
  const settings = today?.settings;
  const building = rebuilding || !!today?.building;
  const current = !!today?.mix && today.mix.id === id;

  useInterval(() => res.reload(true), mix && (building || mix.ready < mix.total) ? (building ? BUILD_POLL_MS : POLL_MS) : null);
  useEffect(() => {
    if (res.data && !res.data[0] && today?.mix) navigate(`/mix/${today.mix.id}`, { replace: true });
  }, [res.data, today]);
  // a new mix replaced this one: go there
  useEffect(() => {
    if (!rebuilding || !today?.mix || today.mix.id === id) return;
    setRebuilding(false);
    toast('Новый микс готов', 'success');
    navigate(`/mix/${today.mix.id}`, { replace: true });
  }, [rebuilding, today, id]);

  if (res.loading && !res.data) return <SkeletonRows n={8} />;
  if (res.error && !res.data) return <ErrorState text={res.error} onRetry={() => res.reload()} />;
  if (res.data && !mix && !today?.mix) return <ErrorState text="Микс не найден" />;
  if (!mix || !settings) return null;

  const tracks = mix.tracks;
  const length = tracks.reduce((s, t) => s + (t.duration_s ?? 0), 0);
  const context = mixContext(mix.id);
  // Older apps: the library songs of the mix play in the app's player, in mix order.
  const oldApp = canPlay() && !canPlayAll();
  const playOld = (from?: MixTrackOut) =>
    playList(
      tracks.filter((t) => t.owned),
      (t) => t.nd_song_id,
      from,
    );
  const playAll =
    tracks.length === 0
      ? null
      : canPlayAll()
        ? () => playTracks(tracks, undefined, context, 'mix_page')
        : oldApp
          ? tracks.some((t) => t.owned && t.nd_song_id)
            ? () => playOld()
            : null
          : () => listen(listenTrack(tracks[0]), tracks.map(listenTrack), context, 'mix_page');

  const setMode = async (mode: MixMode) => {
    if (mode === settings.mode) return;
    setModeBusy(true);
    const st = await attempt(() => api.mixSettings({ mode }));
    setModeBusy(false);
    if (!st) return;
    res.setData((prev) => (prev ? [prev[0], { ...prev[1], settings: st }] : prev));
    toast(me.is_admin ? 'Режим сменится в следующем миксе — или соберите заново сейчас' : `Режим сменится в следующем миксе, в ${st.mix_hour}:00`, 'success');
  };

  const rebuild = async () => {
    const r = await attempt(() => api.rebuildMix());
    if (!r) return;
    setRebuilding(true);
    toast(r.queued ? 'Собираем новый микс — пара минут' : 'Микс уже собирается', 'info');
    res.reload(true);
  };

  return (
    <div>
      <div className="relative">
        <div className="absolute inset-0 overflow-hidden" aria-hidden>
          <MixCover tracks={tracks} className="h-full w-full scale-125 rounded-none opacity-40 blur-3xl" />
          <div className="absolute inset-0 bg-gradient-to-b from-transparent via-bg/50 to-bg" />
        </div>
        <div className="pt-safe relative flex h-14 items-center px-2">
          <IconButton icon="back" label="Назад" onClick={() => goBack('/search')} className="bg-black/30 !text-white" />
        </div>
        <div className="relative flex flex-col items-center px-6 pb-4 text-center">
          <MixCover tracks={tracks} large className="aspect-square w-[min(56vw,220px)] shadow-2xl" />
          <div className="mt-4 text-xs font-semibold uppercase tracking-wide text-accent">Микс дня · {mix.mode_title}</div>
          <h1 className="mt-1 text-2xl font-extrabold leading-tight">{mix.title}</h1>
          <p className="mt-2 text-sm text-muted">{mix.description}</p>
          <div className="mt-2 text-sm text-dim">{[songsWord(mix.total), length ? fmtLength(length) : null].filter(Boolean).join(' · ')}</div>
          {mix.ready < mix.total && (
            <div className="mt-3 w-full max-w-xs" role="status">
              <div className="mb-1 flex items-center justify-center gap-1.5 text-xs text-info">
                <Spinner size={12} />
                Скачано {mix.ready} из {mix.total}, остальные качаются
              </div>
              <ProgressBar value={mix.total ? mix.ready / mix.total : 0} />
            </div>
          )}
          {!current && <div className="mt-2 text-xs text-dim">Это прежний микс: сегодня уже собран новый</div>}
        </div>
      </div>

      <div className="px-4 pb-2">{playAll && <Button variant="primary" icon="play" block onClick={playAll}>Слушать всё</Button>}</div>

      {current && <MixModes settings={settings} busy={modeBusy} building={building} isAdmin={me.is_admin} onMode={setMode} onRebuild={rebuild} />}

      <section aria-label="Песни микса" className="pt-2">
        {tracks.map((t) => (
          <TrackRow key={`${t.position}:${t.ref}`} track={t} link={false} onPlay={oldApp ? () => playOld(t) : undefined} queue={tracks} />
        ))}
        {!tracks.length && <p className="px-4 py-6 text-center text-muted">В миксе пока нет песен</p>}
      </section>
    </div>
  );
}

function MixModes({
  settings,
  busy,
  building,
  isAdmin,
  onMode,
  onRebuild,
}: {
  settings: MixSettingsOut;
  busy: boolean;
  building: boolean;
  isAdmin: boolean;
  onMode: (m: MixMode) => void;
  onRebuild: () => void;
}) {
  const hint = MODES.find((m) => m.value === settings.mode)?.hint;
  return (
    <section aria-label="Режим микса" className="px-4 pb-2 pt-3">
      <div className="mb-2 flex items-center justify-between gap-2">
        <h2 className="font-bold">Режим микса</h2>
        {busy && <Spinner size={16} className="text-muted" />}
      </div>
      <Segmented<MixMode> label="Режим микса" value={settings.mode} onChange={onMode} options={MODES} />
      <p className="mt-2 text-[13px] text-muted">
        {hint}. Новый микс — каждый день в {settings.mix_hour}:00.
      </p>
      {isAdmin && (
        <Button small icon="refresh" className="mt-3" busy={building} onClick={onRebuild}>
          {building ? 'Собирается…' : 'Собрать заново'}
        </Button>
      )}
    </section>
  );
}

/** «Что вы слушаете?»: 3–5 artists for a user without history; the first pick builds the first mix at once. */
export function TastePage() {
  const [q, setQ] = useState('');
  const dq = useDebounced(q.trim(), 400);
  const res = useAsync((s) => api.tasteOnboarding(dq || undefined, s), [dq]);
  const [picked, setPicked] = useState<Map<string, string>>(new Map());
  const [busy, setBusy] = useState(false);
  const [seeded, setSeeded] = useState(false);

  // artists picked earlier come back checked
  useEffect(() => {
    if (seeded || !res.data) return;
    setSeeded(true);
    if (res.data.selected.length) setPicked(new Map(res.data.selected.map((a) => [a.ref, a.name])));
  }, [res.data, seeded]);

  const toggle = (a: CatalogArtist) =>
    setPicked((prev) => {
      const next = new Map(prev);
      if (next.has(a.ref)) next.delete(a.ref);
      else if (next.size >= PICK_MAX) toast(`Не больше ${PICK_MAX} исполнителей`, 'info');
      else next.set(a.ref, a.name);
      return next;
    });

  const submit = async () => {
    setBusy(true);
    const st = await attempt(() => api.pickArtists([...picked.keys()]));
    setBusy(false);
    if (!st) return;
    toast('Собираем ваш «Микс дня» — пара минут', 'success');
    navigate('/search', { replace: true });
  };

  const left = PICK_MIN - picked.size;
  return (
    <div>
      <PageHeader title="Что вы слушаете?" back="/search" />
      <p className="px-4 text-sm text-muted">
        Выберите {PICK_MIN}–{PICK_MAX} исполнителей — по ним соберём ваш первый «Микс дня». Дальше он будет учиться на том, что вы слушаете.
      </p>
      <div className="relative px-4 pt-3">
        <Icon name="search" size={20} className="pointer-events-none absolute left-7 top-1/2 mt-1.5 -translate-y-1/2 text-dim" />
        <input
          type="search"
          enterKeyHint="search"
          className="input h-12 rounded-full pl-11"
          placeholder="Найти исполнителя"
          aria-label="Найти исполнителя"
          value={q}
          onChange={(e) => setQ(e.target.value)}
          onKeyDown={(e) => e.key === 'Enter' && (e.target as HTMLInputElement).blur()}
        />
      </div>
      {picked.size > 0 && (
        <div className="no-scrollbar flex gap-2 overflow-x-auto px-4 pt-3">
          {[...picked].map(([ref, name]) => (
            <button
              key={ref}
              type="button"
              onClick={() => toggle({ ref, name, source: 'dz', id: ref.slice(3) })}
              className="inline-flex min-h-9 shrink-0 items-center gap-1.5 rounded-full bg-accent px-3.5 text-sm font-semibold text-on-accent"
              aria-label={`Убрать ${name}`}
            >
              {name}
              <Icon name="x" size={16} />
            </button>
          ))}
        </div>
      )}

      {res.loading && !res.data ? (
        <SkeletonRows n={6} />
      ) : res.error ? (
        <ErrorState text={res.error} onRetry={() => res.reload()} />
      ) : !res.data?.suggestions.length ? (
        <p className="px-4 py-8 text-center text-muted">Никого не нашли — попробуйте другое написание</p>
      ) : (
        <ul className="grid grid-cols-3 gap-x-2 gap-y-4 px-4 pb-4 pt-4">
          {res.data.suggestions.map((a) => {
            const on = picked.has(a.ref);
            return (
              <li key={a.ref}>
                <button type="button" onClick={() => toggle(a)} aria-pressed={on} className="flex w-full flex-col items-center gap-2 text-center">
                  <span className="relative">
                    <Cover src={a.picture_small_url || a.picture_url} size={88} round icon="user" alt={a.name} className={cx('transition', on && 'ring-4 ring-accent')} />
                    {on && (
                      <span className="absolute -bottom-1 -right-1 flex h-7 w-7 items-center justify-center rounded-full bg-accent text-on-accent ring-2 ring-bg">
                        <Icon name="check" size={16} stroke={3} />
                      </span>
                    )}
                  </span>
                  <span className={cx('line-clamp-2 text-sm leading-tight', on && 'font-semibold text-accent')}>{a.name}</span>
                </button>
              </li>
            );
          })}
        </ul>
      )}

      <div className="sticky bottom-[calc(var(--tabbar-h)+var(--player-h,0px)+env(safe-area-inset-bottom))] z-10 bg-gradient-to-t from-bg via-bg to-transparent px-4 pb-3 pt-6">
        <Button variant="primary" block busy={busy} disabled={left > 0} onClick={submit}>
          {left > 0 ? `Выберите ещё ${left}` : 'Собрать микс'}
        </Button>
      </div>
    </div>
  );
}
