import { t, useLocale } from '../i18n';
import { toggleSpeech } from '../lib/speech';

/** Reads `text` in the learner's language with the system voice; a second press stops it. */
export function ReadAloud({ text, class: className = '' }: { text: string; class?: string }) {
  const locale = useLocale();
  return (
    <button
      type="button"
      class={className}
      aria-label={t('review.speak')}
      title={t('review.speak')}
      onClick={() => void toggleSpeech(text, locale)}
    >
      {t('review.speak')}
    </button>
  );
}
