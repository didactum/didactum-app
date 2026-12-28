// "Remix style" in the lesson actions menu: five shapes the open lesson can be made again in.
import { useState } from 'preact/hooks';
import { t } from '../i18n';
import type { ExplainerKind } from '../types';
import { Icon } from './Icons';

const STYLES = ['remix.lab', 'remix.story', 'remix.challenge', 'remix.proof', 'remix.contrast'] as const;

/** The kinds whose shape can vary; a deck of cards or a test has only one. */
export const canRemix = (kind: ExplainerKind) =>
  kind === 'lesson' || kind === 'explainer' || kind === 'notebook' || kind === 'slideshow';

export function RemixStyle(props: { onRemix: (prompt: string) => void }) {
  const [open, setOpen] = useState(false);
  return (
    <>
      <button
        type="button"
        class="lesson-menu-item lesson-remix"
        aria-expanded={open}
        aria-controls={open ? 'lesson-remix-styles' : undefined}
        onClick={() => setOpen(!open)}
      >
        <Icon name="spark" size={14} />
        <span>{t('remix.action')}</span>
        <Icon name={open ? 'down' : 'chevron'} size={14} />
      </button>
      {open && (
        <div id="lesson-remix-styles" class="lesson-menu-sub" role="group" aria-label={t('remix.action')}>
          {STYLES.map((style) => (
            <button
              key={style}
              type="button"
              class="lesson-menu-item"
              // English is the only wording with an article to agree.
              onClick={() => props.onRemix(t('remix.prompt', { style: t(style) }).replace(' a I', ' an I'))}
            >
              {t(style)}
            </button>
          ))}
        </div>
      )}
    </>
  );
}
