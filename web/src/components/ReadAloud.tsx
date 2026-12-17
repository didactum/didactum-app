import { useEffect, useState } from 'preact/hooks';
import { t, useLocale } from '../i18n';
import { speakText, spokenText, stopSpeech, subscribeSpeech } from '../lib/speech';

/** Reads `text` in the learner's language with the system voice; a second press stops it. */
export function ReadAloud({ text, class: className = '' }: { text: string; class?: string }) {
  const locale = useLocale();
  const [active, setActive] = useState(false);

  useEffect(() => subscribeSpeech((on) => !on && setActive(false)), []);

  const clean = spokenText(text);
  const label = active ? t('source.stopReadAloud') : t('review.speak');

  return (
    <button
      type="button"
      class={className}
      aria-label={label}
      title={label}
      aria-pressed={active}
      disabled={!clean}
      onClick={() => {
        if (active) {
          setActive(false);
          void stopSpeech();
          return;
        }
        setActive(true);
        void speakText(text, {
          lang: locale,
          onEnd: () => setActive(false),
          onCancel: () => setActive(false),
        }).then((started) => !started && setActive(false));
      }}
    >
      {label}
    </button>
  );
}
