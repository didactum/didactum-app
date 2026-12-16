import { useEffect, useState } from 'preact/hooks';
import { call } from '../api';
import { t } from '../i18n';
import { learnerError } from '../lib/format';
import { readPref, writePref } from '../lib/prefs';
import { setSourceFocus, type SourcePage } from '../lib/stageFocus';
import type { SourceShowing } from '../types';
import { IconButton } from './ui';

/** A learner's own file on the Stage: its pages, working space beside them, and the tutor one click away. */
export function SourceWorkbench(props: {
  attachmentId: string;
  tutorName: string;
  onAsk: (prompt: string, page: SourcePage) => void;
  onClose: () => void;
}) {
  const { attachmentId } = props;
  const [shown, setShown] = useState<SourceShowing | null>(null);
  const [error, setError] = useState<string | null>(null);
  // Coming back to a file lands on the page the learner left.
  const [asked, setPage] = useState(() => Number(readPref(`scratchPage:${attachmentId}`)) || 1);
  const [imageFailed, setImageFailed] = useState(false);
  const [step, setStep] = useState('');
  const total = shown?.pages.length ?? 0;
  const page = total ? Math.min(asked, total) : asked;
  const scratchKey = `scratch:${attachmentId}:${page}`;
  useEffect(() => writePref(`scratchPage:${attachmentId}`, String(page)), [attachmentId, page]);

  useEffect(() => {
    let stale = false;
    call<SourceShowing>('open_attachment_showing', { attachmentId }).then(
      (next) => !stale && setShown(next),
      (reason) => !stale && setError(learnerError(reason instanceof Error ? reason.message : String(reason))),
    );
    return () => {
      stale = true;
    };
  }, [attachmentId]);

  useEffect(() => {
    setStep(readPref(scratchKey) ?? '');
    setImageFailed(false);
  }, [scratchKey]);

  // The neighbours load while this page is read, so a flip lands on a cached image.
  const imageBase = shown?.pageImageBase;
  useEffect(() => {
    if (!imageBase) return;
    for (const n of [page + 1, page - 1]) {
      if (n >= 1 && n <= total) new Image().src = `${imageBase}${n}`;
    }
  }, [imageBase, page, total]);

  const filename = shown?.attachment.filename;
  useEffect(() => {
    if (filename) setSourceFocus({ attachmentId, page, filename, pages: total });
    return () => setSourceFocus(null);
  }, [attachmentId, filename, page, total]);

  const ask = (prompt: string) => props.onAsk(prompt, { attachmentId, page });
  const text = shown?.pages[page - 1] ?? '';

  return (
    <section class="stage source" aria-label={t('source.label')}>
      <header class="stage-head" data-tauri-drag-region>
        <div class="crumbs">
          <h1 class="ellipsis" dir="auto">{filename ?? t('stage.opening')}</h1>
        </div>
        <div class="stage-actions">
          {total > 1 && (
            <>
              <IconButton icon="chevron" class="source-prev" label={t('source.prev')} disabled={page <= 1} onClick={() => setPage(page - 1)} />
              <span class="source-count" aria-live="polite">{t('source.pageOf', { n: page, total })}</span>
              <IconButton icon="chevron" class="source-next" label={t('source.next')} disabled={page >= total} onClick={() => setPage(page + 1)} />
            </>
          )}
          <IconButton icon="close" label={t('common.close')} onClick={props.onClose} />
        </div>
      </header>
      {error ? (
        <div class="notice bad" role="alert">
          <p>{t('source.failed', { error })}</p>
        </div>
      ) : (
        <div class="source-page">
          {shown?.pageImageBase && !imageFailed ? (
            <img src={`${shown.pageImageBase}${page}`} alt={text || filename} onError={() => setImageFailed(true)} />
          ) : (
            shown && <pre dir="auto">{text}</pre>
          )}
        </div>
      )}
      {shown && (
        <div class="source-desk">
          <textarea
            aria-label={t('source.scratch')}
            placeholder={t('source.scratch')}
            dir="auto"
            rows={4}
            value={step}
            onInput={(e) => {
              setStep(e.currentTarget.value);
              writePref(scratchKey, e.currentTarget.value);
            }}
          />
          <div class="source-actions">
            <button type="button" class="button" onClick={() => ask(t('source.askPrompt', { n: page, file: filename! }))}>
              {t('source.ask', { tutor: props.tutorName })}
            </button>
            <button
              type="button"
              class="button primary"
              disabled={!step.trim()}
              onClick={() => ask(t('source.checkPrompt', { n: page, file: filename!, step: step.trim() }))}
            >
              {t('source.check')}
            </button>
          </div>
        </div>
      )}
    </section>
  );
}
