// What a chat drew or made, beside the words: the board while it is drawn, then the saved page.

import { useEffect, useState } from 'preact/hooks';
import { call, errorText } from '../api';
import { t } from '../i18n';
import { storedSkin, storedTheme } from '../lib/prefs';
import { SANDBOX, StageSurface } from './ExplainerStage';
import { IconButton } from './ui';

export type Made = { page: string } | { ops: Record<string, unknown>[]; source: string };

export function MadePane({ made, onClose }: { made: Made; onClose: () => void }) {
  const page = 'page' in made ? made.page : null;
  const [shown, setShown] = useState<{ url: string; explainer: { title: string } } | null>(null);
  const [error, setError] = useState<string | null>(null);
  useEffect(() => {
    setShown(null);
    setError(null);
    if (!page) return;
    let off = false;
    call<{ url: string; explainer: { title: string } }>('open_explainer_showing', { idOrSlug: page, theme: storedTheme(), skin: storedSkin() }).then(
      (next) => !off && setShown(next),
      (reason) => !off && setError(errorText(reason)),
    );
    return () => {
      off = true;
    };
  }, [page]);
  const title = shown?.explainer.title ?? t('work.visuals');
  return (
    <aside class="made" aria-label={t('work.visuals')}>
      <header>
        <h2 class="ellipsis" dir="auto">
          {title}
        </h2>
        <IconButton icon="close" label={t('common.close')} onClick={onClose} />
      </header>
      {error && (
        <p class="work-error" role="alert">
          {error}
        </p>
      )}
      {'ops' in made ? (
        <div class="made-board">
          <StageSurface deltas={made.ops} sourceKey={made.source} />
        </div>
      ) : (
        shown && <iframe key={shown.url} title={title} src={shown.url} sandbox={SANDBOX} referrerpolicy="no-referrer" />
      )}
    </aside>
  );
}
