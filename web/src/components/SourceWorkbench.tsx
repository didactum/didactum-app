import { useEffect, useRef, useState } from 'preact/hooks';
import { call } from '../api';
import { t, useLocale } from '../i18n';
import { learnerError } from '../lib/format';
import { readPref, writePref } from '../lib/prefs';
import { speakText, spokenText, stopSpeech } from '../lib/speech';
import { setSourceFocus, type SourcePage } from '../lib/stageFocus';
import type { SourceShowing } from '../types';
import { DEFAULT_ZOOM_IDX, stepZoom, ZOOM_STEPS, ZoomControl } from './ExplainerStage';
import { Icon } from './Icons';
import { IconButton } from './ui';

const SPEAKER_NOTES_MARKER = '--- Speaker notes ---';

export function splitSlidePage(text: string): { body: string; notes: string | null } {
  const idx = text.indexOf(SPEAKER_NOTES_MARKER);
  if (idx === -1) return { body: text, notes: null };
  if (idx > 0 && text[idx - 1] !== '\n') return { body: text, notes: null };
  const after = text.slice(idx + SPEAKER_NOTES_MARKER.length);
  if (after.length > 0 && after[0] !== '\n') return { body: text, notes: null };
  const body = text.slice(0, idx).trimEnd();
  const notes = after.replace(/^\n+/, '').trimEnd();
  return { body, notes: notes || null };
}

/** A learner's own file on the Stage: its pages, working space beside them, and the tutor one click away. */
export function SourceWorkbench(props: {
  attachmentId: string;
  tutorName: string;
  focus?: boolean;
  onToggleFocus?: () => void;
  onAsk: (prompt: string, page: SourcePage) => void;
  onClose: () => void;
  /** Set when a lesson was on the Stage before the file was opened. */
  onReturn?: () => void;
}) {
  const { attachmentId } = props;
  const locale = useLocale();
  const [shown, setShown] = useState<SourceShowing | null>(null);
  const [error, setError] = useState<string | null>(null);
  // Coming back to a file lands on the page the learner left.
  const [asked, setPage] = useState(() => Number(readPref(`scratchPage:${attachmentId}`)) || 1);
  const [imageFailed, setImageFailed] = useState(false);
  const [step, setStep] = useState('');
  const [deskOpen, setDeskOpen] = useState(false);
  const [zoomIdx, setZoomIdx] = useState<number>(DEFAULT_ZOOM_IDX);
  const [reading, setReading] = useState(false);
  const scratchRef = useRef<HTMLTextAreaElement>(null);
  const readingRef = useRef(false);
  readingRef.current = reading;
  const zoom = ZOOM_STEPS[zoomIdx]!;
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

  useEffect(() => {
    if (deskOpen) scratchRef.current?.focus();
  }, [deskOpen]);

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

  // Arrows turn pages and +/-/0 zoom, except where the learner is typing or a control took the key.
  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      if (event.defaultPrevented || event.metaKey || event.ctrlKey || event.altKey) return;
      const el = event.target;
      if (el instanceof HTMLElement && (el.isContentEditable || /^(INPUT|TEXTAREA|SELECT)$/.test(el.tagName))) return;
      if (document.querySelector('dialog[open]')) return;
      const forward = document.documentElement.dir === 'rtl' ? 'ArrowLeft' : 'ArrowRight';
      if (event.key === 'ArrowLeft' || event.key === 'ArrowRight') {
        const next = page + (event.key === forward ? 1 : -1);
        if (next < 1 || next > total) return;
        setPage(next);
      } else if (event.key === '+' || event.key === '=') setZoomIdx((i) => stepZoom(i, 1));
      else if (event.key === '-') setZoomIdx((i) => stepZoom(i, -1));
      else if (event.key === '0') setZoomIdx(DEFAULT_ZOOM_IDX);
      else return;
      event.preventDefault();
    };
    document.addEventListener('keydown', onKey);
    return () => document.removeEventListener('keydown', onKey);
  }, [page, total]);

  const ask = (prompt: string) => props.onAsk(prompt, { attachmentId, page });
  const text = shown?.pages[page - 1] ?? '';
  const isPptx = shown?.kind === 'pptx' || /\.pptx$/i.test(filename ?? '');
  const slide = isPptx ? splitSlidePage(text) : null;

  const stopReading = () => {
    if (!readingRef.current) return;
    readingRef.current = false;
    setReading(false);
    void stopSpeech();
  };

  useEffect(() => () => stopReading(), [attachmentId, page]);

  const toggleReadAloud = () => {
    if (readingRef.current) {
      stopReading();
      return;
    }
    if (!spokenText(text)) return;
    readingRef.current = true;
    setReading(true);
    void speakText(text, {
      lang: locale,
      onEnd: () => {
        readingRef.current = false;
        setReading(false);
      },
      onCancel: () => {
        readingRef.current = false;
        setReading(false);
      },
    }).then((started) => {
      if (!started) {
        readingRef.current = false;
        setReading(false);
      }
    });
  };

  const close = () => {
    stopReading();
    props.onClose();
  };

  return (
    <section class="stage source" aria-label={t('source.label')}>
      <header class="stage-head" data-tauri-drag-region>
        <div class="crumbs">
          {props.onReturn && (
            <>
              <button type="button" class="stage-back" onClick={props.onReturn}>
                {t('source.backToLesson')}
              </button>
              <Icon name="chevron" size={12} />
            </>
          )}
          <h1 class="ellipsis" dir="auto">{filename ?? t('stage.opening')}</h1>
          {shown?.attachment.sourceApp && <span class="source-app-tag">{shown.attachment.sourceApp}</span>}
        </div>
        <div class="stage-actions">
          {total > 1 && (
            <>
              <IconButton icon="chevron" class="source-prev" label={t('source.prev')} disabled={page <= 1} onClick={() => setPage(page - 1)} />
              <span class="source-count" aria-live="polite">{t('source.pageOf', { n: page, total })}</span>
              <IconButton icon="chevron" class="source-next" label={t('source.next')} disabled={page >= total} onClick={() => setPage(page + 1)} />
            </>
          )}
          {shown && (
            <IconButton
              icon={reading ? 'stop' : 'volume'}
              class="source-speak"
              label={reading ? t('source.stopReadAloud') : t('source.readAloud')}
              pressed={reading}
              disabled={!spokenText(text)}
              onClick={toggleReadAloud}
            />
          )}
          {shown && <ZoomControl index={zoomIdx} onChange={setZoomIdx} />}
          {props.onToggleFocus && (
            <IconButton
              icon={props.focus ? 'unfocus' : 'focus'}
              label={props.focus ? t('stage.leaveFocus') : t('stage.focus')}
              pressed={Boolean(props.focus)}
              onClick={props.onToggleFocus}
            />
          )}
          <IconButton icon="close" label={t('common.close')} onClick={close} />
        </div>
      </header>
      {error ? (
        <div class="notice bad" role="alert">
          <p>{t('source.failed', { error })}</p>
        </div>
      ) : (
        <div class="source-frame board">
          <div class="source-page" style={{ '--zoom': zoom }}>
            {shown?.pageImageBase && !imageFailed ? (
              <img src={`${shown.pageImageBase}${page}`} alt={text || filename} onError={() => setImageFailed(true)} />
            ) : slide ? (
              <div class="source-slide">
                {slide.body && <pre dir="auto">{slide.body}</pre>}
                {slide.notes && (
                  <aside class="source-notes" aria-label={t('source.speakerNotes')}>
                    <div class="source-notes-label">{t('source.speakerNotes')}</div>
                    <pre dir="auto">{slide.notes}</pre>
                  </aside>
                )}
                {!slide.body && !slide.notes && <p class="source-slide-empty" dir="auto">{t('source.emptySlide')}</p>}
              </div>
            ) : (
              shown && <pre dir="auto">{text}</pre>
            )}
          </div>
        </div>
      )}
      {shown && (
        <div class="source-desk">
          {deskOpen && (
            <textarea
              ref={scratchRef}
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
          )}
          <div class="source-actions">
            {deskOpen && (
              <button
                type="button"
                class="button ghost source-desk-toggle"
                aria-expanded={true}
                aria-label={t('common.close')}
                onClick={() => setDeskOpen(false)}
              >
                <Icon name="down" size={14} />
              </button>
            )}
            <button type="button" class="button" onClick={() => ask(t('source.askPrompt', { n: page, file: filename! }))}>
              {t('source.ask', { tutor: props.tutorName })}
            </button>
            {deskOpen ? (
              <button
                type="button"
                class="button primary"
                disabled={!step.trim()}
                onClick={() => ask(t('source.checkPrompt', { n: page, file: filename!, step: step.trim() }))}
              >
                {t('source.check')}
              </button>
            ) : (
              <button
                type="button"
                class="button source-desk-toggle"
                aria-expanded={false}
                onClick={() => setDeskOpen(true)}
              >
                {t('source.check')}
              </button>
            )}
          </div>
        </div>
      )}
    </section>
  );
}
