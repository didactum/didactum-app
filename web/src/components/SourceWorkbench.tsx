import { useCallback, useEffect, useRef, useState } from 'preact/hooks';
import { call } from '../api';
import { t, useLocale } from '../i18n';
import { learnerError } from '../lib/format';
import { INK_HEIGHT, INK_WIDTH, paintInkStrokes, pointerStrokePoint, renderInkDataUrl, type Stroke } from '../lib/ink';
import { readPref, removePref } from '../lib/prefs';
import { speakText, spokenText, stopSpeech } from '../lib/speech';
import { setSourceFocus, type SourcePage } from '../lib/stageFocus';
import type { SourceLessonLink, SourceShowing, SourceWorkState } from '../types';
import { DEFAULT_ZOOM_IDX, stepZoom, ZOOM_STEPS, ZoomControl } from './ExplainerStage';
import { Icon } from './Icons';
import { IconButton } from './ui';

const SPEAKER_NOTES_MARKER = '--- Speaker notes ---';
const MAX_MIGRATED_PAGES = 300;

interface PageWorkDraft {
  notes: string;
  strokes: Stroke[];
}

interface CachedSourceWork {
  lastPage: number;
  zoomIdx: number;
  pages: Record<number, PageWorkDraft>;
}

// Per-profile in-memory mirror when running without a SQLite backend (e.g. unit test mocks).
const fallbackWorkCache = new Map<string, CachedSourceWork>();

function clampPage(page: number, total: number): number {
  const safe = Number.isFinite(page) ? Math.round(page) : 1;
  return total > 0 ? Math.min(total, Math.max(1, safe)) : Math.max(1, safe);
}

function zoomToIdx(zoom: number): number {
  if (!Number.isFinite(zoom)) return DEFAULT_ZOOM_IDX;
  let best = DEFAULT_ZOOM_IDX;
  let bestDiff = Infinity;
  for (let i = 0; i < ZOOM_STEPS.length; i++) {
    const diff = Math.abs(ZOOM_STEPS[i]! - zoom);
    if (diff < bestDiff) {
      bestDiff = diff;
      best = i;
    }
  }
  return best;
}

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
  profileId?: string;
  initialPage?: number;
  libraryRevision?: number;
  tutorName: string;
  focus?: boolean;
  onToggleFocus?: () => void;
  onAsk: (prompt: string, page: SourcePage, ink?: string) => void;
  onOpenExplainer?: (explainerId: string) => void;
  onClose: () => void;
  /** Set when a lesson was on the Stage before the file was opened. */
  onReturn?: () => void;
}) {
  const { attachmentId } = props;
  const cacheKey = `${props.profileId ?? 'default'}:${attachmentId}`;
  const locale = useLocale();
  const [shown, setShown] = useState<SourceShowing | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [asked, setPage] = useState(() =>
    props.initialPage && props.initialPage >= 1
      ? Math.round(props.initialPage)
      : fallbackWorkCache.get(cacheKey)?.lastPage ?? 1,
  );
  const [pageDraft, setPageDraft] = useState(() => String(asked));
  const [imageFailed, setImageFailed] = useState(false);
  const [pagesWork, setPagesWork] = useState<Record<number, PageWorkDraft>>(
    () => fallbackWorkCache.get(cacheKey)?.pages ?? {},
  );
  const [lessons, setLessons] = useState<SourceLessonLink[]>([]);
  const [deskOpen, setDeskOpen] = useState(false);
  const [inkOpen, setInkOpen] = useState(false);
  const [zoomIdx, setZoomIdx] = useState<number>(
    () => fallbackWorkCache.get(cacheKey)?.zoomIdx ?? DEFAULT_ZOOM_IDX,
  );
  const [reading, setReading] = useState(false);
  const scratchRef = useRef<HTMLTextAreaElement>(null);
  const inkCanvasRef = useRef<HTMLCanvasElement>(null);
  const activeStrokeRef = useRef<Stroke | null>(null);
  const readingRef = useRef(false);
  readingRef.current = reading;
  const workLoadedRef = useRef(false);
  const pagesWorkRef = useRef(pagesWork);
  pagesWorkRef.current = pagesWork;
  const zoomIdxRef = useRef(zoomIdx);
  zoomIdxRef.current = zoomIdx;

  const zoom = ZOOM_STEPS[zoomIdx]!;
  const total = shown?.pages.length ?? 0;
  const page = total ? Math.min(asked, total) : asked;
  const pageRef = useRef(page);
  pageRef.current = page;

  const currentWork = pagesWork[page] ?? { notes: '', strokes: [] };
  const step = currentWork.notes;
  const strokes = currentWork.strokes;

  const syncCache = useCallback(
    (nextLastPage: number, nextZoomIdx: number, nextPages: Record<number, PageWorkDraft>) => {
      fallbackWorkCache.set(cacheKey, {
        lastPage: nextLastPage,
        zoomIdx: nextZoomIdx,
        pages: nextPages,
      });
    },
    [cacheKey],
  );

  const persistWork = useCallback(
    (patch: {
      lastPage?: number;
      zoom?: number;
      page?: number;
      notes?: string;
      inkStrokes?: Stroke[];
    }) => {
      void call<SourceWorkState>('save_source_work', {
        attachmentId,
        ...patch,
      }).then(
        (updated) => {
          if (updated && Array.isArray(updated.lessons)) setLessons(updated.lessons);
        },
        () => {},
      );
    },
    [attachmentId],
  );

  useEffect(() => {
    let stale = false;
    workLoadedRef.current = false;
    call<SourceShowing>('open_attachment_showing', { attachmentId }).then(
      async (next) => {
        if (stale) return;
        const work =
          next.work ??
          (await call<SourceWorkState | null>('get_source_work', { attachmentId }).catch(() => null));
        if (stale) return;

        const totalPages = next.pages.length;
        const nextPages: Record<number, PageWorkDraft> = {};
        if (work && Array.isArray(work.pages)) {
          for (const pw of work.pages) {
            nextPages[pw.page] = {
              notes: pw.notes ?? '',
              strokes: Array.isArray(pw.inkStrokes) ? pw.inkStrokes : [],
            };
          }
        } else {
          const cached = fallbackWorkCache.get(cacheKey);
          if (cached) {
            for (const [k, v] of Object.entries(cached.pages)) {
              nextPages[Number(k)] = { notes: v.notes, strokes: v.strokes.map((s) => [...s]) };
            }
          }
        }

        // One-time migration of legacy global localStorage drafts into profile-scoped SQLite.
        const maxScan = Math.min(Math.max(totalPages, 1), MAX_MIGRATED_PAGES);
        for (let p = 1; p <= maxScan; p++) {
          const legacyDraft = readPref(`scratch:${attachmentId}:${p}`);
          if (legacyDraft && !nextPages[p]?.notes) {
            nextPages[p] = {
              notes: legacyDraft,
              strokes: nextPages[p]?.strokes ?? [],
            };
            persistWork({ page: p, notes: legacyDraft });
          }
          if (legacyDraft !== null) removePref(`scratch:${attachmentId}:${p}`);
        }

        const legacyPageRaw = readPref(`scratchPage:${attachmentId}`);
        const legacyPage = legacyPageRaw ? Math.floor(Number(legacyPageRaw)) : 0;
        if (legacyPageRaw !== null) removePref(`scratchPage:${attachmentId}`);

        const cachedView = fallbackWorkCache.get(cacheKey);
        let initialPage = 1;
        if (props.initialPage && props.initialPage >= 1) {
          initialPage = clampPage(props.initialPage, totalPages);
          if (!work || work.lastPage !== initialPage) {
            persistWork({ lastPage: initialPage });
          }
        } else if (work?.hasViewState) {
          initialPage = clampPage(work.lastPage, totalPages);
        } else if (cachedView && cachedView.lastPage >= 1) {
          initialPage = clampPage(cachedView.lastPage, totalPages);
        } else if (legacyPage >= 1) {
          initialPage = clampPage(legacyPage, totalPages);
          persistWork({ lastPage: initialPage });
        }

        const initialZoomIdx = work?.hasViewState
          ? zoomToIdx(work.zoom)
          : cachedView
            ? cachedView.zoomIdx
            : DEFAULT_ZOOM_IDX;

        syncCache(initialPage, initialZoomIdx, nextPages);
        pagesWorkRef.current = nextPages;
        setPagesWork(nextPages);
        setPage(initialPage);
        setPageDraft(String(initialPage));
        setZoomIdx(initialZoomIdx);
        if (work && Array.isArray(work.lessons)) setLessons(work.lessons);
        workLoadedRef.current = true;
        setShown(next);
      },
      (reason) => !stale && setError(learnerError(reason instanceof Error ? reason.message : String(reason))),
    );
    return () => {
      stale = true;
    };
  }, [attachmentId, cacheKey, persistWork, syncCache]);

  // Honor explicit deep-link page jumps even when the file is already open.
  useEffect(() => {
    if (!props.initialPage || props.initialPage < 1 || !workLoadedRef.current) return;
    const clamped = clampPage(props.initialPage, total);
    if (clamped !== pageRef.current) {
      setPage(clamped);
      setPageDraft(String(clamped));
      syncCache(clamped, zoomIdxRef.current, pagesWorkRef.current);
      persistWork({ lastPage: clamped });
    }
  }, [props.initialPage, total, persistWork, syncCache]);

  // Refresh derived lesson chips when the library changes while a file is open.
  const seenRevision = useRef(props.libraryRevision);
  useEffect(() => {
    if (props.libraryRevision === undefined || props.libraryRevision === seenRevision.current) return;
    seenRevision.current = props.libraryRevision;
    let stale = false;
    call<SourceWorkState | null>('get_source_work', { attachmentId }).then(
      (work) => {
        if (!stale && work && Array.isArray(work.lessons)) setLessons(work.lessons);
      },
      () => {},
    );
    return () => {
      stale = true;
    };
  }, [attachmentId, props.libraryRevision]);

  useEffect(() => {
    setPageDraft(String(page));
    setImageFailed(false);
  }, [page]);

  useEffect(() => {
    if (deskOpen && !inkOpen) scratchRef.current?.focus();
  }, [deskOpen, inkOpen]);

  const strokeColor = useCallback(() => {
    const canvas = inkCanvasRef.current;
    if (!canvas) return '#15251f';
    const css = getComputedStyle(canvas);
    return css.getPropertyValue('--ink').trim() || css.color || '#15251f';
  }, []);

  const repaintInk = useCallback(
    (list: readonly Stroke[]) => {
      const canvas = inkCanvasRef.current;
      if (!canvas) return;
      paintInkStrokes(canvas.getContext?.('2d'), list, strokeColor());
    },
    [strokeColor],
  );

  useEffect(() => {
    const canvas = inkCanvasRef.current;
    if (!inkOpen || !canvas) return;
    repaintInk(pagesWorkRef.current[pageRef.current]?.strokes ?? []);
    const observer = new MutationObserver(() => repaintInk(pagesWorkRef.current[pageRef.current]?.strokes ?? []));
    observer.observe(document.documentElement, { attributes: true, attributeFilter: ['data-theme', 'data-skin'] });

    const onDown = (e: PointerEvent) => {
      const pt = pointerStrokePoint(canvas, e);
      const stroke: Stroke = [pt];
      activeStrokeRef.current = stroke;
      canvas.setPointerCapture?.(e.pointerId);
      const curPage = pageRef.current;
      const cur = pagesWorkRef.current[curPage] ?? { notes: '', strokes: [] };
      const nextStrokes = [...cur.strokes, stroke];
      const nextMap = { ...pagesWorkRef.current, [curPage]: { ...cur, strokes: nextStrokes } };
      pagesWorkRef.current = nextMap;
      setPagesWork(nextMap);
      repaintInk(nextStrokes);
    };
    const onMove = (e: PointerEvent) => {
      const active = activeStrokeRef.current;
      if (!active) return;
      active.push(pointerStrokePoint(canvas, e));
      repaintInk(pagesWorkRef.current[pageRef.current]?.strokes ?? []);
    };
    const onUp = () => {
      if (!activeStrokeRef.current) return;
      activeStrokeRef.current = null;
      const curPage = pageRef.current;
      const latestStrokes = pagesWorkRef.current[curPage]?.strokes ?? [];
      syncCache(curPage, zoomIdxRef.current, pagesWorkRef.current);
      persistWork({ page: curPage, inkStrokes: latestStrokes });
    };

    canvas.addEventListener('pointerdown', onDown);
    canvas.addEventListener('pointermove', onMove);
    canvas.addEventListener('pointerup', onUp);
    canvas.addEventListener('pointercancel', onUp);
    return () => {
      observer.disconnect();
      canvas.removeEventListener('pointerdown', onDown);
      canvas.removeEventListener('pointermove', onMove);
      canvas.removeEventListener('pointerup', onUp);
      canvas.removeEventListener('pointercancel', onUp);
    };
  }, [inkOpen, page, deskOpen, repaintInk, persistWork, syncCache]);

  useEffect(() => {
    if (!inkOpen) return;
    repaintInk(strokes);
  }, [inkOpen, strokes, repaintInk]);

  const goToPage = useCallback(
    (nextPage: number) => {
      const clamped = clampPage(nextPage, total);
      setPage(clamped);
      setPageDraft(String(clamped));
      if (workLoadedRef.current) {
        syncCache(clamped, zoomIdxRef.current, pagesWorkRef.current);
        persistWork({ lastPage: clamped });
      }
    },
    [total, persistWork, syncCache],
  );

  const changeZoom = useCallback(
    (updater: number | ((prev: number) => number)) => {
      setZoomIdx((prev) => {
        const nextIdx = typeof updater === 'function' ? updater(prev) : updater;
        const bounded = Math.min(ZOOM_STEPS.length - 1, Math.max(0, nextIdx));
        if (workLoadedRef.current && bounded !== prev) {
          syncCache(pageRef.current, bounded, pagesWorkRef.current);
          persistWork({ zoom: ZOOM_STEPS[bounded]! });
        }
        return bounded;
      });
    },
    [persistWork, syncCache],
  );

  const commitPageJump = (raw: string) => {
    const parsed = Number.parseInt(raw, 10);
    if (!Number.isFinite(parsed)) {
      setPageDraft(String(page));
      return;
    }
    goToPage(parsed);
  };

  const updateCurrentPageWork = useCallback(
    (updater: (prev: PageWorkDraft) => PageWorkDraft, persist: { notes?: boolean; ink?: boolean }) => {
      const curPage = pageRef.current;
      const cur = pagesWorkRef.current[curPage] ?? { notes: '', strokes: [] };
      const nextDraft = updater(cur);
      const nextMap = { ...pagesWorkRef.current, [curPage]: nextDraft };
      pagesWorkRef.current = nextMap;
      setPagesWork(nextMap);
      syncCache(curPage, zoomIdxRef.current, nextMap);
      persistWork({
        page: curPage,
        ...(persist.notes ? { notes: nextDraft.notes } : {}),
        ...(persist.ink ? { inkStrokes: nextDraft.strokes } : {}),
      });
    },
    [persistWork, syncCache],
  );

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
        goToPage(next);
      } else if (event.key === '+' || event.key === '=') changeZoom((i) => stepZoom(i, 1));
      else if (event.key === '-') changeZoom((i) => stepZoom(i, -1));
      else if (event.key === '0') changeZoom(DEFAULT_ZOOM_IDX);
      else return;
      event.preventDefault();
    };
    document.addEventListener('keydown', onKey);
    return () => document.removeEventListener('keydown', onKey);
  }, [page, total, goToPage, changeZoom]);

  const ask = (prompt: string, includeInk = false) => {
    const inkUri = includeInk && strokes.length > 0
      ? renderInkDataUrl(strokes, inkCanvasRef.current, strokeColor())
      : undefined;
    props.onAsk(prompt, { attachmentId, page }, inkUri);
  };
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

  const toggleInk = () => {
    if (!deskOpen) {
      setDeskOpen(true);
      setInkOpen(true);
    } else {
      setInkOpen((open) => !open);
    }
  };

  const openDesk = () => {
    setDeskOpen(true);
    if (strokes.length > 0) setInkOpen(true);
  };

  const orderedLessons = [...lessons].sort(
    (a, b) => Number(b.page === page) - Number(a.page === page) || b.createdAt - a.createdAt,
  );
  const canCheckStep = Boolean(step.trim()) || strokes.length > 0;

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
              <IconButton icon="chevron" class="source-prev" label={t('source.prev')} disabled={page <= 1} onClick={() => goToPage(page - 1)} />
              <span class="source-jump-group">
                <input
                  type="number"
                  class="source-page-input"
                  min={1}
                  max={total}
                  aria-label={t('source.jumpToPage')}
                  value={pageDraft}
                  onInput={(e) => setPageDraft(e.currentTarget.value)}
                  onChange={(e) => commitPageJump(e.currentTarget.value)}
                  onBlur={(e) => commitPageJump(e.currentTarget.value)}
                  onKeyDown={(e) => {
                    if (e.key === 'Enter') {
                      e.preventDefault();
                      commitPageJump(e.currentTarget.value);
                    }
                  }}
                />
                <span class="source-count" aria-live="polite">/ {total}</span>
              </span>
              <IconButton icon="chevron" class="source-next" label={t('source.next')} disabled={page >= total} onClick={() => goToPage(page + 1)} />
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
          {shown && <ZoomControl index={zoomIdx} onChange={changeZoom} />}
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
            <>
              <textarea
                ref={scratchRef}
                aria-label={t('source.scratch')}
                placeholder={t('source.scratch')}
                dir="auto"
                rows={4}
                value={step}
                onInput={(e) => {
                  const value = e.currentTarget.value;
                  updateCurrentPageWork((cur) => ({ ...cur, notes: value }), { notes: true });
                }}
              />
              {inkOpen && (
                <div class="source-ink-wrap">
                  <canvas
                    ref={inkCanvasRef}
                    class="source-ink"
                    width={INK_WIDTH}
                    height={INK_HEIGHT}
                    aria-label={t('source.inkCanvas')}
                  />
                  <div class="source-ink-bar">
                    <button
                      type="button"
                      class="button ghost small source-ink-undo"
                      aria-label={t('source.inkUndo')}
                      title={t('source.inkUndo')}
                      disabled={strokes.length === 0}
                      onClick={() =>
                        updateCurrentPageWork(
                          (cur) => ({ ...cur, strokes: cur.strokes.slice(0, -1) }),
                          { ink: true },
                        )
                      }
                    >
                      ↶
                    </button>
                    <button
                      type="button"
                      class="button ghost small source-ink-clear"
                      aria-label={t('source.inkClear')}
                      title={t('source.inkClear')}
                      disabled={strokes.length === 0}
                      onClick={() =>
                        updateCurrentPageWork((cur) => ({ ...cur, strokes: [] }), { ink: true })
                      }
                    >
                      ✕
                    </button>
                  </div>
                </div>
              )}
            </>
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
            <button
              type="button"
              class="button ghost source-ink-toggle"
              aria-pressed={deskOpen && inkOpen}
              data-has-ink={strokes.length > 0 ? 'true' : undefined}
              onClick={toggleInk}
            >
              <Icon name="pen" size={14} />
              <span>{t('source.inkToggle')}</span>
            </button>
            <button type="button" class="button" onClick={() => ask(t('source.askPrompt', { n: page, file: filename! }))}>
              {t('source.ask', { tutor: props.tutorName })}
            </button>
            {deskOpen ? (
              <button
                type="button"
                class="button primary"
                disabled={!canCheckStep}
                onClick={() => {
                  const prompt = step.trim()
                    ? t('source.checkPrompt', { n: page, file: filename!, step: step.trim() })
                    : t('source.checkInkPrompt', { n: page, file: filename! });
                  ask(prompt, true);
                }}
              >
                {t('source.check')}
              </button>
            ) : (
              <button
                type="button"
                class="button source-desk-toggle"
                aria-expanded={false}
                onClick={openDesk}
              >
                {t('source.check')}
              </button>
            )}
          </div>
        </div>
      )}
      {orderedLessons.length > 0 && props.onOpenExplainer && (
        <footer class="stage-foot source-links-foot" aria-label={t('source.derivedLessons')}>
          <div class="lesson-links source-links">
            {orderedLessons.map((link) => (
              <button
                key={`${link.explainerId}-${link.page}`}
                type="button"
                class="tag link-chip source-lesson-chip"
                dir="auto"
                onClick={() => props.onOpenExplainer?.(link.explainerId)}
              >
                <Icon name={link.explainerKind} size={12} />
                <span>{link.explainerTitle}</span>
                {link.page !== page && (
                  <span class="source-link-page">{t('source.lessonPage', { n: link.page })}</span>
                )}
              </button>
            ))}
          </div>
        </footer>
      )}
    </section>
  );
}
