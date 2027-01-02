import { useEffect, useState } from 'react';
import { api } from '../api/client';
import type { WaveLanguagePolicy, WaveOptions, WaveOut, WavePreset, WaveTuning } from '../api/types';
import { STANDALONE } from '../lib/embedded';
import { useListen } from '../lib/listen';
import { useRoute } from '../lib/router';
import { canWave, deficitMessage, startWave, trackSeed, useWave } from '../lib/wave';
import { toastError } from '../lib/ui';
import { Icon } from './Icon';
import { Spinner } from './ui';

type LanguageChoice = 'any' | 'ru' | 'en';

function languageChoice(policy: WaveLanguagePolicy | null): LanguageChoice {
  const [language] = policy?.mode === 'strict' ? policy.languages ?? [] : [];
  return language === 'ru' || language === 'en' ? language : 'any';
}

export function useWaveLanguage(activePolicy: WaveLanguagePolicy | null) {
  const [language, setLanguage] = useState<LanguageChoice | null>(null);
  const active = languageChoice(activePolicy);
  const selected = language ?? active;
  const policy: WaveLanguagePolicy | null = selected === 'any' ? null : { mode: 'strict', languages: [selected] };
  return { selected, setLanguage, policy, changed: selected !== active };
}

export function WaveLanguageControls({ language, disabled, exhausted }: {
  language: ReturnType<typeof useWaveLanguage>;
  disabled: boolean;
  exhausted: WaveOut['deficit'];
}) {
  return <>
    <label className="flex flex-wrap items-center justify-between gap-2 text-sm text-muted">
      Язык новой волны
      <select className="input w-auto" value={language.selected} disabled={disabled}
        onChange={(e) => language.setLanguage(e.target.value as LanguageChoice)}>
        <option value="any">Любой язык</option>
        <option value="ru">Только русский</option>
        <option value="en">Только английский</option>
      </select>
    </label>
    {exhausted && <p role="status" className="mt-2 text-sm text-muted">
      {deficitMessage(exhausted)}
    </p>}
  </>;
}

export function WavePresetControls({ language, disabled, exhausted, origin }: {
  language: ReturnType<typeof useWaveLanguage>;
  disabled: boolean;
  exhausted: WaveOut['deficit'];
  origin: 'home_card' | 'catalog_card';
}) {
  const [presets, setPresets] = useState<WavePreset[]>([]);
  const [selectedId, setSelectedId] = useState('');
  const [name, setName] = useState('');
  const [mood, setMood] = useState<WaveOptions['mood']>(null);
  const [anchor, setAnchor] = useState(false);
  const [values, setValues] = useState<WaveTuning>({});
  const [genres, setGenres] = useState('');
  const [languages, setLanguages] = useState('');
  const [languageFlags, setLanguageFlags] = useState({ allow_mixed: false, allow_instrumental: false });
  const [busy, setBusy] = useState(false);
  const current = useListen((s) => s.track);
  const selected = presets.find((p) => p.id === selectedId);
  const seed = anchor && current ? trackSeed(current) : null;

  useEffect(() => {
    let active = true;
    if (STANDALONE) void api.wavePresets()
      .then((items) => { if (active && Array.isArray(items)) setPresets(items); }).catch(() => undefined);
    return () => { active = false; };
  }, []);

  function draft(): WaveOptions {
    const codes = splitTags(languages);
    const tags = splitTags(genres);
    const policy = codes.length ? { mode: 'strict' as const, languages: codes, ...languageFlags }
      : language.policy ? { ...language.policy, ...languageFlags } : null;
    return {
      ...selected?.options,
      language_policy: policy, mood, tuning: { ...values, genres: tags, strict_genre: !!tags.length && !!values.strict_genre },
      ...(seed ? { seed, seed_as_anchor: true } : {}),
    };
  }

  async function save(update: boolean) {
    if (!name.trim() || busy) return;
    setBusy(true);
    const options = draft();
    try {
      const saved = update && selected
        ? await api.wavePresetUpdate(selected, { name, options })
        : await api.wavePresetCreate({ name, options });
      setPresets((previous) => [...previous.filter((p) => p.id !== saved.id), saved]);
      setSelectedId(saved.id);
    } catch (e) {
      toastError(e);
    } finally {
      setBusy(false);
    }
  }

  async function remove() {
    if (!selected || selected.builtin || busy) return;
    setBusy(true);
    try {
      await api.wavePresetDelete(selected);
      setPresets((previous) => previous.filter((p) => p.id !== selected.id));
      setSelectedId('');
      setName('');
    } catch (e) {
      toastError(e);
    } finally {
      setBusy(false);
    }
  }

  return <>
    <WaveLanguageControls language={language} disabled={disabled} exhausted={exhausted} />
    {STANDALONE && <details className="mt-2 text-sm text-muted">
      <summary className="cursor-pointer">Настроение и пресеты волны</summary>
      <div className="mt-2 grid gap-2">
        <div className="flex flex-wrap gap-2">
          <select className="input w-auto" aria-label="Пресет волны" value={selectedId} disabled={busy || disabled}
            onChange={(e) => {
              const next = presets.find((p) => p.id === e.target.value);
              setSelectedId(e.target.value);
              setName(next?.name ?? '');
              const savedMood = next?.options.mood;
              setMood(savedMood === 'calm_sad' ? 'sad' : savedMood ?? null);
              setAnchor(false);
              setValues(next?.options.tuning ?? {});
              setGenres(next?.options.tuning?.genres?.join(', ') ?? '');
              const policy = next?.options.language_policy;
              setLanguages(policy?.mode === 'strict' ? policy.languages?.join(', ') ?? '' : '');
              setLanguageFlags({ allow_mixed: !!policy?.allow_mixed, allow_instrumental: !!policy?.allow_instrumental });
              language.setLanguage(languageChoice(next?.options.language_policy ?? null));
            }}>
            <option value="">Выбрать пресет</option>
            {presets.map((p) => <option key={p.id} value={p.id}>{p.name}</option>)}
          </select>
          <button type="button" className="rounded-lg bg-accent px-3 text-on-accent"
            disabled={busy || disabled || !selected} onClick={() => selected && void startWave(null, origin, null, selected)}>
            Применить
          </button>
        </div>
        <details>
          <summary className="cursor-pointer">Фильтры и ранжирование</summary>
          <div className="mt-2 grid gap-2 sm:grid-cols-2">
            {([
              ['novelty', 'Доля новых треков', 1, .6, .05],
              ['new_artists', 'Доля новых исполнителей', 1, .3, .05],
              ['audio_weight', 'Звуковое сходство', 2, 1, .1],
              ['session_weight', 'Влияние текущей сессии', 2, 1, .1],
              ['artist_gap', 'Интервал между треками артиста', 16, 8, 1],
            ] as const).map(([field, caption, max, fallback, step]) => (
              <label key={field} className="grid gap-1">
                <span>{caption} · {values[field] == null ? 'По умолчанию'
                  : max === 1 ? `${Math.round(values[field]! * 100)} %` : values[field]}</span>
                <input type="range" min={field === 'artist_gap' ? 2 : 0} max={max} step={step} value={values[field] ?? fallback}
                  onChange={(e) => setValues((old) => ({ ...old, [field]: Number(e.target.value) }))} />
              </label>
            ))}
            <label className="flex gap-2">
              <input type="checkbox" checked={values.repeat_days == null}
                onChange={(e) => setValues({ ...values, repeat_days: e.target.checked ? null : 3 })} />
              Не повторять последние 30 прослушанных треков
            </label>
            {values.repeat_days != null && (
              <label className="grid gap-1">Дней до повтора · {values.repeat_days}
                <input type="range" min={0} max={30} value={values.repeat_days}
                  onChange={(e) => setValues({ ...values, repeat_days: Number(e.target.value) })} />
              </label>
            )}
            <label className="grid gap-1">Жанры через запятую
              <input className="input" value={genres} onChange={(e) => setGenres(e.target.value)} />
            </label>
            <label><input type="checkbox" checked={!!values.strict_genre}
              onChange={(e) => setValues((old) => ({ ...old, strict_genre: e.target.checked }))} /> Только эти жанры</label>
            <label className="grid gap-1">Коды языков вокала
              <input className="input" placeholder="ru, en" value={languages} onChange={(e) => setLanguages(e.target.value)} />
            </label>
            {([['allow_mixed', 'Смешанный вокал'], ['allow_instrumental', 'Инструментальные']] as const).map(([field, caption]) =>
              <label key={field}><input type="checkbox" checked={languageFlags[field]}
                onChange={(e) => setLanguageFlags((old) => ({ ...old, [field]: e.target.checked }))} /> {caption}</label>)}
          </div>
        </details>
        <div className="flex flex-wrap items-center gap-2">
          <input className="input w-32" aria-label="Название пресета" placeholder="Название" maxLength={80}
            value={name} onChange={(e) => setName(e.target.value)} />
          <select className="input w-auto" aria-label="Настроение" value={mood ?? ''}
            onChange={(e) => setMood((e.target.value || null) as WaveOptions['mood'])}>
            <option value="">Без фильтра по настроению</option>
            <option value="sad">Грустное</option><option value="calm">Спокойное</option>
            <option value="happy">Весёлое</option><option value="energetic">Бодрое</option>
          </select>
          <button type="button" disabled={busy} onClick={() => void startWave(null, origin, null, undefined, draft())}>
            Запустить с этими настройками
          </button>
          <label><input type="checkbox" checked={anchor} disabled={!current || !trackSeed(current)}
            onChange={(e) => setAnchor(e.target.checked)} /> По текущему треку</label>
        </div>
        <div className="flex flex-wrap gap-3">
          <button type="button" disabled={busy || !name.trim()} onClick={() => void save(false)}>Сохранить новый</button>
          {selected && !selected.builtin && <>
            <button type="button" disabled={busy || !name.trim()} onClick={() => void save(true)}>Обновить</button>
            <button type="button" disabled={busy} onClick={() => void remove()}>Удалить</button>
          </>}
        </div>
      </div>
    </details>}
  </>;
}

function splitTags(value: string) {
  return value.split(',').map((token) => token.trim()).filter(Boolean);
}

/** «Моя волна» in the catalog, next to «Микс дня»: a tap starts the user's own endless stream. */
export function WaveCard() {
  const { title, starting, languagePolicy, personalLanguage, deficit } = useWave();
  const playing = useListen((s) => !!s.track && s.context.startsWith('wave:'));
  const { path } = useRoute();
  const on = playing && title === 'Моя волна';
  const language = useWaveLanguage(on ? languagePolicy : personalLanguage);
  if (!canWave()) return null;
  const busy = starting === '';

  return <div className="mx-4 mt-3 overflow-hidden rounded-xl bg-raised">
    <button
      type="button"
      onClick={() => void startWave(null, path.startsWith('/home') ? 'home_card' : 'catalog_card', STANDALONE ? language.policy : null)}
      disabled={starting !== null}
      aria-label="Моя волна: слушать"
      className="flex w-full items-center gap-3 p-3 text-left transition hover:bg-hover disabled:opacity-80"
    >
      <span className="flex h-14 w-14 shrink-0 items-center justify-center rounded-full bg-gradient-to-br from-accent to-accent/50 text-on-accent">
        {busy ? <Spinner size={24} /> : <Icon name="wave" size={30} />}
      </span>
      <span className="min-w-0 flex-1">
        <span className="block font-bold">Моя волна</span>
        <span className="block text-[13px] leading-snug text-muted">
          {busy ? 'Подбираем первые треки…' : on ? 'Играет — подстраивается под каждый пропуск и ♥' : 'Бесконечный поток под ваш вкус'}
        </span>
      </span>
      {!busy && <Icon name={on ? 'refresh' : 'play'} size={22} className="shrink-0 text-accent" />}
    </button>
    {STANDALONE && <div className="border-t border-line px-3 py-2">
      <WavePresetControls origin={path.startsWith('/home') ? 'home_card' : 'catalog_card'}
        language={language} disabled={starting !== null} exhausted={on ? deficit : null} />
    </div>}
  </div>;
}
