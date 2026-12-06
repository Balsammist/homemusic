import { useState } from 'react';
import { createPortal } from 'react-dom';
import { api, errorMessage } from '../api/client';
import type { VocalLabel, VocalObservation } from '../api/types';
import { setDisliked, useDisliked, type DislikeTarget } from '../lib/dislikes';
import { STANDALONE } from '../lib/embedded';
import { useAsync } from '../lib/hooks';
import { addToQueue, getListenState, next, playNext, stopListening, useListen, type ListenTrack } from '../lib/listen';
import { canPlayAll } from '../lib/player';
import { enc, navigate } from '../lib/router';
import { attempt, toast } from '../lib/ui';
import { artistSeed, canWave, refreshWaveLanguage, startWave, trackSeed } from '../lib/wave';
import { Icon, type IconName } from './Icon';
import { PlaylistPicker, type PlaylistPick } from './pickers';
import { Button, IconButton, Notice, Sheet, Spinner, cx } from './ui';

export interface MenuTrack {
  title: string;
  artist: string;
  ref?: string | null;
  nd_song_id?: string | null;
  artist_ref?: string | null;
  album_ref?: string | null;
  /** the song's Navidrome album and artist (the library pages of a browser) */
  nd_album_id?: string | null;
  nd_artist_id?: string | null;
  /** the track for the page player's queue («Играть следующим», «В очередь»); none — not offered */
  listen?: ListenTrack;
}

/** An action a screen adds to the menu (a playlist's «Убрать из плейлиста»). */
export interface MenuExtra {
  icon: IconName;
  label: string;
  hint?: string;
  onClick: () => void;
}

/** ⋯ of a track row (catalog or library): «Играть следующим» / «В очередь» where the page's own player plays (a
 * browser; inside the app its player has them), «В плейлист», «К альбому» / «К исполнителю», «Волна по треку» /
 * «по исполнителю» (MIXES.md 7) where the wave can play, and «Не нравится» for the track and for its artist
 * (MIXES.md 3.2) — it keeps them out of mixes and «Моя волна»; set again, it is taken off. A track disliked while
 * the page's player plays it is skipped. */
export function TrackMenuButton({ track, extra, className, inPlayer }: { track: MenuTrack; extra?: MenuExtra[]; className?: string; inPlayer?: boolean }) {
  const [open, setOpen] = useState(false);
  return (
    <>
      <IconButton icon="more" label={`Ещё: «${track.title}»`} onClick={() => setOpen(true)} className={cx('text-muted hover:text-fg', className)} />
      {open && createPortal(<TrackMenu track={track} extra={extra} inPlayer={inPlayer} onClose={() => setOpen(false)} />, document.body)}
    </>
  );
}

/** Library songs go into the playlist at once; a catalog track is downloaded into it (it appears once imported). */
async function addToPlaylist(track: MenuTrack, pick: PlaylistPick): Promise<boolean> {
  const name = pick.kind === 'existing' ? pick.playlist.name : pick.name;
  if (track.nd_song_id) {
    const r = await attempt(async () => {
      const id = pick.kind === 'existing' ? pick.playlist.id : (await api.createPlaylist(pick.name)).id;
      return api.addToPlaylist(id, { song_ids: [track.nd_song_id as string] });
    }, `Добавлено в «${name}»`);
    return !!r;
  }
  if (!track.ref) return false;
  const r = await attempt(
    () =>
      api.download({
        track_refs: [track.ref as string],
        playlist_id: pick.kind === 'existing' ? pick.playlist.id : null,
        new_playlist_name: pick.kind === 'new' ? pick.name : null,
      }),
    `Скачиваем — трек появится в «${name}»`,
  );
  return !!r;
}

/** `inPlayer`: opened from a player (the mini player, `/player` and its queue): a wave started here is the player's. */
function TrackMenu({ track, extra, inPlayer, onClose }: { track: MenuTrack; extra?: MenuExtra[]; inPlayer?: boolean; onClose: () => void }) {
  const [picking, setPicking] = useState(false);
  const [busy, setBusy] = useState(false);
  const [languageTarget, setLanguageTarget] = useState<{ ref: string; title: string } | null>(null);
  const trackWave = trackSeed(track);
  const artistWave = artistSeed(track);
  const target: DislikeTarget = { ref: track.ref, nd_song_id: track.nd_song_id, artist: track.artist, title: track.title };
  const artist: DislikeTarget | null = track.artist_ref ? { artist_ref: track.artist_ref, artist: track.artist } : null;
  const disliked = useDisliked(target);
  const artistDisliked = useDisliked(artist ?? { artist_ref: '\u0000' });
  const playing = useListen((s) => !!track.ref && s.track?.ref === track.ref);
  const hasQueue = useListen((s) => !!s.track);
  // the page's own player plays here (a browser, an app without `playQueue`)
  const queueable = !!track.listen && !canPlayAll() && !playing;
  const albumTo = track.album_ref ? `/album/${enc(track.album_ref)}` : STANDALONE && track.nd_album_id ? `/lib/album/${enc(track.nd_album_id)}` : null;
  const artistTo = track.artist_ref ? `/artist/${enc(track.artist_ref)}` : STANDALONE && track.nd_artist_id ? `/lib/artist/${enc(track.nd_artist_id)}` : null;
  const languageRef = STANDALONE ? vocalLanguageRef(track, inPlayer) : undefined;
  const go = (to: string) => {
    onClose();
    navigate(to);
  };

  const toggle = (t: DislikeTarget, on: boolean) => {
    onClose();
    void setDisliked(t, !on).then((ok) => {
      if (ok && !on && playing && !next()) stopListening();
    });
  };

  if (languageTarget) return <VocalLanguageEditor target={languageTarget} onClose={onClose} />;

  if (picking)
    return (
      <PlaylistPicker
        open
        busy={busy}
        onClose={onClose}
        onPick={async (pick) => {
          setBusy(true);
          const ok = await addToPlaylist(track, pick);
          setBusy(false);
          if (ok) onClose();
        }}
      />
    );

  return (
    <Sheet open onClose={onClose} title={`${track.artist} — ${track.title}`}>
      <div className="-mx-4 -my-3 flex flex-col py-1">
        {queueable && (
          <>
            <MenuItem
              icon="queue"
              label="Играть следующим"
              onClick={() => {
                onClose();
                playNext([track.listen as ListenTrack]);
              }}
            />
            <MenuItem
              icon="plus"
              label="Добавить в очередь"
              hint={hasQueue ? undefined : 'Сейчас ничего не играет — начнёт играть'}
              onClick={() => {
                onClose();
                addToQueue([track.listen as ListenTrack]);
              }}
            />
          </>
        )}
        {(track.nd_song_id || track.ref) && (
          <MenuItem
            icon="playlist"
            label="Добавить в плейлист"
            hint={track.nd_song_id ? undefined : 'Трек скачается в библиотеку'}
            onClick={() => setPicking(true)}
          />
        )}
        {extra?.map((x) => (
          <MenuItem
            key={x.label}
            icon={x.icon}
            label={x.label}
            hint={x.hint}
            onClick={() => {
              onClose();
              x.onClick();
            }}
          />
        ))}
        {albumTo && <MenuItem icon="disc" label="Перейти к альбому" onClick={() => go(albumTo)} />}
        {artistTo && <MenuItem icon="user" label="Перейти к исполнителю" hint={track.artist} onClick={() => go(artistTo)} />}
        {canWave() && trackWave && (
          <MenuItem
            icon="wave"
            label="Волна по треку"
            hint="Бесконечный поток похожего, начиная с этого трека"
            onClick={() => {
              onClose();
              void startWave(trackWave, inPlayer ? 'player' : trackWave.ref?.startsWith('file:') ? 'search_file' : 'track_menu');
            }}
          />
        )}
        {canWave() && artistWave && (
          <MenuItem
            icon="wave"
            label="Волна по исполнителю"
            hint={track.artist}
            onClick={() => {
              onClose();
              void startWave(artistWave, inPlayer ? 'player' : 'artist_menu');
            }}
          />
        )}
        {languageRef && <MenuItem icon="note" label="Язык вокала…" onClick={() => {
          const ref = vocalLanguageRef(track, inPlayer);
          if (ref) setLanguageTarget({ ref, title: track.title });
        }} />}
        <MenuItem
          icon="ban"
          active={disliked}
          label={disliked ? 'Убрать «Не нравится»' : 'Не нравится'}
          hint={disliked ? 'Трек снова может попадать в миксы' : 'Трек не будет попадать в миксы и «Мою волну»'}
          onClick={() => toggle(target, disliked)}
        />
        {artist && (
          <MenuItem
            icon="user"
            active={artistDisliked}
            label={artistDisliked ? `Убрать «Не нравится» с исполнителя` : 'Не нравится исполнитель'}
            hint={track.artist}
            onClick={() => toggle(artist, artistDisliked)}
          />
        )}
      </div>
    </Sheet>
  );
}

function vocalLanguageRef(track: MenuTrack, inPlayer?: boolean) {
  const player = getListenState();
  const current = inPlayer && !!track.ref && track.ref === player.track?.ref;
  const songRef = track.nd_song_id ? `nd:${track.nd_song_id}` : undefined;
  const resolvedLibrary = player.info?.source_ref?.startsWith('nd:') ? player.info.source_ref :
    player.info?.nd_song_id ? `nd:${player.info.nd_song_id}` : undefined;
  // An opted-in wave has already selected the recording key used for its language policy.
  const refs = current ? [player.track?.playback_ref, resolvedLibrary, track.ref, songRef] : [track.ref, songRef];
  return refs.find((ref) => !!ref && ref.length <= 128 && /^(?:(?:dz|nd|mb|hm):[^\s:]+|file:[^\s:]+:[^\s]+)$/.test(ref));
}

const vocalChoices: { title: string; label: VocalLabel }[] = [
  { title: 'Русский', label: { status: 'vocal', vocal_languages: ['ru'] } },
  { title: 'Английский', label: { status: 'vocal', vocal_languages: ['en'] } },
  { title: 'Русский и английский', label: { status: 'vocal', vocal_languages: ['en', 'ru'] } },
  { title: 'Инструментальный', label: { status: 'instrumental', vocal_languages: [] } },
  { title: 'Неизвестный язык', label: { status: 'unknown', vocal_languages: [] } },
];

function vocalLabelText(observation: VocalObservation) {
  const codes = [...observation.vocal_languages].sort().join(',');
  return vocalChoices.find(({ label }) => label.status === observation.status && label.vocal_languages.join(',') === codes)?.title
    ?? observation.vocal_languages.join(', ');
}

function VocalLanguageEditor({ target, onClose }: { target: { ref: string; title: string }; onClose: () => void }) {
  const observation = useAsync((signal) => api.vocalLanguage(target.ref, signal), [target.ref]);
  const [selected, setSelected] = useState('');
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string>();
  const current = observation.data;
  const manual = current?.language_source === 'manual';
  const choice = selected === '' ? undefined : vocalChoices[Number(selected)];

  async function save(label?: VocalLabel) {
    setSaving(true);
    setError(undefined);
    try {
      if (label) await api.setVocalLanguage(target.ref, label);
      else await api.resetVocalLanguage(target.ref);
      refreshWaveLanguage();
      toast(label ? 'Язык вокала сохранён' : 'Ваша метка языка вокала сброшена', 'success');
      onClose();
    } catch (e) {
      setError(errorMessage(e));
    } finally {
      setSaving(false);
    }
  }

  return <Sheet open onClose={() => { if (!saving) onClose(); }} title="Язык вокала">
    <p className="mb-3 text-sm text-muted">{target.title}</p>
    {observation.loading && <div role="status" aria-label="Загружаем метку"><Spinner size={20} /></div>}
    {(observation.error || error) && <div role="alert" className="mb-3"><Notice kind="error">{error ?? observation.error}</Notice></div>}
    {observation.error && <Button variant="ghost" onClick={() => observation.reload()}>Повторить</Button>}
    {current && <form aria-busy={saving} onSubmit={(event) => {
      event.preventDefault();
      if (choice && !saving) void save(choice.label);
    }}>
      <p className="mb-3 text-sm text-muted">
        {current.language_source === 'none' ? 'Язык вокала пока не определён.' :
          `${manual ? 'Ваша метка' : current.language_source === 'local_tag' ? 'Теги файла' : 'Метка сервера'}: ${vocalLabelText(current)}`}
      </p>
      <label className="label">
        Новая метка
        <select className="input mt-1" value={selected} onChange={(event) => setSelected(event.target.value)} disabled={saving} autoFocus>
          <option value="" disabled>Выберите значение</option>
          {vocalChoices.map(({ title }, index) => <option key={title} value={index}>{title}</option>)}
        </select>
      </label>
      <div className="mt-3 flex flex-wrap justify-end gap-2">
        {manual && <Button variant="ghost" onClick={() => void save()} disabled={saving}>Сбросить мою метку</Button>}
        <Button type="submit" variant="primary" disabled={saving || !choice}>Сохранить</Button>
      </div>
    </form>}
  </Sheet>;
}

function MenuItem({ icon, label, hint, active, onClick }: { icon: IconName; label: string; hint?: string; active?: boolean; onClick: () => void }) {
  return (
    <button type="button" onClick={onClick} className="flex min-h-14 items-center gap-4 px-4 py-2 text-left transition hover:bg-fg/5 active:bg-fg/10">
      <Icon name={icon} size={22} className={cx('shrink-0', active ? 'text-accent' : 'text-muted')} />
      <span className="min-w-0 flex-1">
        <span className="block text-[15px]">{label}</span>
        {hint && <span className="block text-[13px] text-muted">{hint}</span>}
      </span>
    </button>
  );
}
