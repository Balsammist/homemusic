import { useState } from 'react';
import type { WaveLanguagePolicy } from '../api/types';
import { STANDALONE } from '../lib/embedded';
import { useListen } from '../lib/listen';
import { useRoute } from '../lib/router';
import { canWave, startWave, useWave } from '../lib/wave';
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
  exhausted: boolean;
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
      Подходящие треки заканчиваются. Можно запустить волну с другим языком.
    </p>}
  </>;
}

/** «Моя волна» in the catalog, next to «Микс дня»: a tap starts the user's own endless stream. */
export function WaveCard() {
  const { title, starting, languagePolicy, deficit } = useWave();
  const playing = useListen((s) => !!s.track && s.context.startsWith('wave:'));
  const { path } = useRoute();
  const on = playing && title === 'Моя волна';
  const language = useWaveLanguage(on ? languagePolicy : null);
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
      <WaveLanguageControls language={language} disabled={starting !== null} exhausted={on && !!deficit} />
    </div>}
  </div>;
}
