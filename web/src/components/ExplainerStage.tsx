import { useCallback, useEffect, useLayoutEffect, useRef, useState } from 'preact/hooks';
import { call, errorText, subscribeEvents } from '../api';
import { createExplainerHost, type DeckState, type ExplainerHost, type Shortcut, type StageContext, type StageDeltaPayload } from '../channel';
import { useVoiceInput } from '../hooks/useVoiceInput';
import { t, tn, useLocale } from '../i18n';
import { learnerError } from '../lib/format';
import { downloadBase64, downloadText } from '../lib/files';
import { speakText, stopSpeech } from '../lib/speech';
import { setStageFocus } from '../lib/stageFocus';
import { reportExplainer } from '../lib/telemetry';
import type {
  ArtifactOriginChat,
  CastStatus,
  ExplainerDetail,
  ExplainerLink,
  ExplainerSourceLink,
  Misconception,
  Showing,
  Skin,
  Subject,
  Theme,
} from '../types';
import { takeRestored, useCheckpoint } from '../lib/checkpoint';
import { Icon } from './Icons';
import { LessonMenu, OrganizePopover } from './OrganizePopover';
import { canRemix, RemixStyle } from './RemixStyle';
import { formatTimelineWhen, Timeline } from './Timeline';
import { IconButton, MasteryRing, notify } from './ui';

/** Never add allow-same-origin: the explainer is generated code. */
const linkLabel = (link: ExplainerLink) =>
  t(
    link.relation === 'prerequisite'
      ? 'stage.linkPrereq'
      : link.relation === 'next_step'
        ? 'stage.linkNext'
        : link.relation === 'deep_dive'
          ? 'stage.linkDeepDive'
          : 'stage.linkRelated',
    {
      title: link.targetTitle,
    },
  );

interface QuizOutcome {
  score: number;
  correctCount?: number;
  totalCount?: number;
  missedConcepts: string[];
}

function parseQuizOutcome(payload: unknown): QuizOutcome {
  const p = (payload && typeof payload === 'object' ? payload : {}) as Record<string, unknown>;
  const correctCount = typeof p.correctCount === 'number' ? p.correctCount : typeof p.correct_count === 'number' ? p.correct_count : undefined;
  const totalCount = typeof p.totalCount === 'number' ? p.totalCount : typeof p.total_count === 'number' ? p.total_count : undefined;
  const rawScore =
    typeof p.score === 'number' && Number.isFinite(p.score)
      ? p.score
      : totalCount && totalCount > 0 && typeof correctCount === 'number'
        ? correctCount / totalCount
        : 1;
  const score = Math.max(0, Math.min(1, rawScore > 1 && rawScore <= 100 && totalCount === undefined ? rawScore / 100 : rawScore));
  const rawMissed = Array.isArray(p.missedConcepts) ? p.missedConcepts : Array.isArray(p.missed_concepts) ? p.missed_concepts : [];
  const missedConcepts = rawMissed.filter((c): c is string => typeof c === 'string' && c.trim() !== '').map((c) => c.trim());
  return { score, correctCount, totalCount, missedConcepts };
}

function buildPostQuizAction(opts: {
  detail: ExplainerDetail | null;
  outcome: QuizOutcome | null;
  traps: number;
  tutorName: string;
  onDismiss: () => void;
  onRepair: (prompt: string, explainer: ExplainerDetail, diagnostic: string) => void;
  onReview: (explainerId: string, trap?: number) => void;
  onOpenLink: (idOrSlug: string) => void;
  onTeachBack?: (detail: ExplainerDetail, missedConcepts: string[]) => void;
}) {
  const { detail, outcome, traps, tutorName, onDismiss } = opts;
  if (!detail || !outcome) return null;
  const pct = Math.round(outcome.score * 100);
  const scoreLabel =
    typeof outcome.correctCount === 'number' && typeof outcome.totalCount === 'number' && outcome.totalCount > 0
      ? t('stage.quizScoreCount', { correct: outcome.correctCount, total: outcome.totalCount, percent: pct })
      : t('stage.quizScore', { percent: pct });
  const teachBack = opts.onTeachBack
    ? {
        label: t('teachBack.action'),
        run: () => {
          onDismiss();
          opts.onTeachBack!(detail, outcome.missedConcepts);
        },
      }
    : undefined;

  if (outcome.score < 0.7) {
    const topics = outcome.missedConcepts.length > 0 ? outcome.missedConcepts.join(', ') : detail.title;
    return {
      scoreLabel,
      label: t('exam.repair'),
      run: () => {
        onDismiss();
        opts.onRepair(t('stage.quizRepairPrompt', { title: detail.title, topics }), detail, '');
      },
      teachBack,
    };
  }
  if (traps > 0) {
    return {
      scoreLabel,
      label: t('trap.open', { n: traps }),
      run: () => {
        onDismiss();
        opts.onReview(detail.id, Date.now());
      },
      teachBack,
    };
  }
  if (detail.dueCards > 0) {
    return {
      scoreLabel,
      label: t('library.review', { cards: tn('count.card', detail.dueCards) }),
      run: () => {
        onDismiss();
        opts.onReview(detail.id);
      },
      teachBack,
    };
  }
  const nextLink = detail.links.find((l) => l.relation === 'next_step') ?? detail.links.find((l) => l.relation === 'deep_dive');
  if (nextLink) {
    return {
      scoreLabel,
      label: linkLabel(nextLink),
      run: () => {
        onDismiss();
        opts.onOpenLink(nextLink.targetId);
      },
      teachBack,
    };
  }
  if (teachBack) {
    return {
      scoreLabel,
      label: teachBack.label,
      run: teachBack.run,
    };
  }
  return {
    scoreLabel,
    label: t('library.ask', { tutor: tutorName }),
    run: () => {
      onDismiss();
      opts.onRepair(t('stage.quizNextPrompt', { title: detail.title, percent: pct }), detail, '');
    },
  };
}

/** The one step worth offering: onward once the lesson is learned, back to the groundwork until then. */
function primaryJump(detail: ExplainerDetail): ExplainerLink | undefined {
  const order = detail.masteryScore >= 0.7 ? ['next_step', 'prerequisite'] : ['prerequisite', 'next_step'];
  return order.map((relation) => detail.links.find((l) => l.relation === relation)).find(Boolean);
}

export const SANDBOX = 'allow-scripts allow-forms allow-modals allow-downloads';

const newStudySessionId = () =>
  typeof crypto !== 'undefined' && typeof crypto.randomUUID === 'function'
    ? crypto.randomUUID()
    : `${Date.now().toString(16)}-${Math.random().toString(16).slice(2, 10)}`;

const recordStudySession = (sessionKind: 'quiz' | 'teach_back', sessionId: string) => {
  void Promise.resolve(call('telemetry_record_study', { sessionKind, sessionId })).catch(() => {});
};
export const ZOOM_STEPS = [0.75, 0.85, 1, 1.15, 1.3, 1.5] as const;
export const DEFAULT_ZOOM_IDX = 2;

/** `− 100% +`: the one zoom control for whatever is on the Stage. */
export function ZoomControl(props: { index: number; onChange: (index: number) => void }) {
  const { index } = props;
  return (
    <div class="stage-zoom" role="group" aria-label={t('stage.zoomReset')}>
      <button
        type="button"
        class="icon-button stage-zoom-btn"
        aria-label={t('stage.zoomOut')}
        title={t('stage.zoomOut')}
        disabled={index <= 0}
        onClick={() => props.onChange(stepZoom(index, -1))}
      >
        −
      </button>
      <button
        type="button"
        class="stage-zoom-pct"
        aria-label={t('stage.zoomReset')}
        title={t('stage.zoomReset')}
        disabled={index === DEFAULT_ZOOM_IDX}
        onClick={() => props.onChange(DEFAULT_ZOOM_IDX)}
      >
        {Math.round(ZOOM_STEPS[index]! * 100)}%
      </button>
      <button
        type="button"
        class="icon-button stage-zoom-btn"
        aria-label={t('stage.zoomIn')}
        title={t('stage.zoomIn')}
        disabled={index >= ZOOM_STEPS.length - 1}
        onClick={() => props.onChange(stepZoom(index, 1))}
      >
        +
      </button>
    </div>
  );
}

export const stepZoom = (index: number, by: number) => Math.min(ZOOM_STEPS.length - 1, Math.max(0, index + by));

export interface StageTarget {
  idOrSlug: string;
  version?: number;
}

export interface ExplainerStageProps {
  target: StageTarget;
  theme: Theme;
  skin?: Skin;
  subjects: Subject[];
  libraryRevision: number;
  refreshNonce?: number;
  focus: boolean;
  onToggleFocus: () => void;
  onClose: () => void;
  /** The chat on screen; a lesson made in another one offers the way there. */
  conversationId?: string | null;
  onOpenOriginalChat?: (origin: ArtifactOriginChat) => void;
  onLoaded: (explainer: ExplainerDetail) => void;
  onFilter: (subjectId: string, topicId?: string) => void;
  onLibraryChanged: () => void;
  onAskTutor: (prompt: string, explainer: ExplainerDetail) => void;
  onRepair: (prompt: string, explainer: ExplainerDetail, diagnostic: string) => void;
  /** Step to a linked concept. */
  onOpenLink: (idOrSlug: string) => void;
  /** Jump back to a source page this lesson was built from. */
  onOpenSource?: (attachmentId: string, page?: number) => void;
  /** Review just this lesson's due cards, or with `trap`, open its Trap Check. */
  onReview: (explainerId: string, trap?: number) => void;
  /** A review waiting where the learner left it. */
  resume?: { left: number; run: () => void };
  /** Set when the lesson was opened from the Concept Graph. */
  onBackToGraph?: () => void;
  /** An app shortcut typed inside the lesson, where the app itself never sees the key. */
  onShortcut: (shortcut: Shortcut) => void;
  /** The lesson is live at the Cast server's `/study`; the status carries its link. */
  onShared?: (status: CastStatus) => void;
  /** The share followers can open right now, and whether its popover is showing. */
  study?: CastStatus['study'];
  shareOpen?: boolean;
  onShareOpen?: (open: boolean) => void;
  /** The loaded model's family (`Qwen4`), or `Tutor`. */
  tutorName: string;
  /** Streaming `StageDelta`s arriving live before the persisted `v<n>/index.html` saves. */
  liveStageOps?: Record<string, unknown>[];
  /** Origin key for `liveStageOps` (`rpc` vs `turn:<id>`). */
  liveStageSource?: string;
  /** A board on this page has finished revealing what its gate held. */
  onRevealDone?: () => void;
  /** Called when the learner commits on a bet/lie gate inside the Stage. */
  onBetCommit?: (context?: StageContext) => void;
  /** Called when an artifact action completes a lesson arc step that may auto-continue. */
  onArcStepDone?: (conversationId: string) => void;
  /** Optional non-destructive jump back to the live Living Sheet while live ops are active. */
  onReturnToLivingSheet?: () => void;
  /** Reports whether the learner has interacted with the currently loaded lesson. */
  onUse?: (used: boolean) => void;
  /** Reports when the iframe itself loads a specific lesson version. */
  onFrameVersion?: (explainerId: string, slug: string, version: number) => void;
}

function isBetCommitContext(stage?: string): boolean {
  return Boolean(
    stage &&
      (stage.includes('wait:') || stage.includes('hunt found=') || stage.includes('hunt revealed=')),
  );
}

const REVEAL_DONE = '[STAGE] reveal=done';

/** The board itself: every op, drawn as it arrives. */
export function StageSurface(props: {
  deltas: Record<string, unknown>[];
  sourceKey?: string;
  onBetCommit?: (context?: StageContext) => void;
  /** Everything the gate held back is now on the board. */
  onRevealDone?: () => void;
}) {
  const containerRef = useRef<HTMLDivElement>(null);
  const stageElRef = useRef<(HTMLElement & { applyDelta: (d: Record<string, unknown>) => void; destroy?: () => void; haptics?: { setPulseSink?: (cb: (kind: string) => void) => void } }) | null>(null);
  const appliedRef = useRef(0);
  const latestDeltasRef = useRef(props.deltas);
  latestDeltasRef.current = props.deltas;
  const onBetCommitRef = useRef(props.onBetCommit);
  onBetCommitRef.current = props.onBetCommit;
  const onRevealDoneRef = useRef(props.onRevealDone);
  onRevealDoneRef.current = props.onRevealDone;
  const originDelta = props.deltas[0];

  useEffect(() => {
    const container = containerRef.current;
    if (!container) return;
    let cancelled = false;
    void Promise.all([
      import('../../../runtime/src/stage.ts' as string),
      import('../../../runtime/src/stage.css' as string),
    ]).then(([mod]) => {
      if (cancelled || !containerRef.current) return;
      const mount = (mod as { mountStage?: (target: Element, opts?: Record<string, unknown>) => HTMLElement & { applyDelta: (d: Record<string, unknown>) => void; destroy?: () => void; haptics?: { setPulseSink?: (cb: (kind: string) => void) => void } } }).mountStage;
      const el = mount
        ? mount(containerRef.current, {
            onContext: (ctx: StageContext) => {
              if (ctx.stage === REVEAL_DONE) {
                onRevealDoneRef.current?.();
              } else if (isBetCommitContext(ctx.stage)) {
                onBetCommitRef.current?.(ctx);
              }
            },
          })
        : null;
      if (!el) return;
      el.haptics?.setPulseSink?.((kind) => {
        void call('stage_pulse', { kind }).catch(() => {});
      });
      stageElRef.current = el;
      appliedRef.current = 0;
      for (const delta of latestDeltasRef.current) {
        el.applyDelta(delta);
        appliedRef.current += 1;
      }
    });
    return () => {
      cancelled = true;
      stageElRef.current?.destroy?.();
      stageElRef.current?.remove();
      stageElRef.current = null;
      appliedRef.current = 0;
    };
  }, [props.sourceKey, originDelta]);

  useEffect(() => {
    const el = stageElRef.current;
    if (!el) return;
    while (appliedRef.current < props.deltas.length) {
      el.applyDelta(props.deltas[appliedRef.current]!);
      appliedRef.current += 1;
    }
  }, [props.deltas]);

  return <div class="board-surface" ref={containerRef} data-stage-live="true" />;
}

/**
 * Lightweight live `<didactum-stage>` surface shown while `<stage>` tokens stream before a
 * saved `explainers/<id>/v<n>/index.html` opens in the sandboxed iframe.
 * Dynamically loads sibling `stage.ts` + `stage.css` assets with zero main-bundle bloat.
 */
export function LiveStageView(props: {
  deltas: Record<string, unknown>[];
  sourceKey?: string;
  focus: boolean;
  onToggleFocus: () => void;
  onClose: () => void;
  onBetCommit?: (context?: StageContext) => void;
  /** Everything the gate held back is now on the board. */
  onRevealDone?: () => void;
  title?: string;
  /** The lesson opened underneath this board, when there is one. */
  pinned?: { title: string; onOpen: () => void };
}) {
  return (
    <section class="stage" aria-label={t('stage.label')}>
      <header class="stage-head">
        <div class="crumbs">
          <span class="stage-title">
            <h1 class="ellipsis" dir="auto">{props.title || t('stage.label')}</h1>
          </span>
        </div>
        <div class="stage-actions">
          {props.pinned && (
            <button type="button" class="badge review-pill" data-action="open-pinned-artifact" dir="auto" onClick={props.pinned.onOpen}>
              {props.pinned.title}
            </button>
          )}
          <IconButton
            icon={props.focus ? 'unfocus' : 'focus'}
            label={props.focus ? t('stage.leaveFocus') : t('stage.focus')}
            pressed={props.focus}
            onClick={props.onToggleFocus}
          />
          <IconButton icon="close" label={t('stage.close')} onClick={props.onClose} />
        </div>
      </header>
      <div class="board">
        <div class="board-viewport">
          <StageSurface deltas={props.deltas} sourceKey={props.sourceKey} onBetCommit={props.onBetCommit} onRevealDone={props.onRevealDone} />
        </div>
      </div>
    </section>
  );
}

/** The live link, held beside the lesson so the presenter keeps teaching while followers join. */
function SharePopover(props: {
  study: NonNullable<CastStatus['study']>;
  lessonId: string;
  onAddressGap?: (prompt: string, explainerId: string, title: string) => void;
  onStopped: (status: CastStatus) => void;
  onClose: () => void;
}) {
  const { study } = props;
  const ref = useRef<HTMLDivElement>(null);
  const [stopping, setStopping] = useState(false);
  const close = useRef(props.onClose);
  close.current = props.onClose;

  useEffect(() => {
    const before = document.activeElement as HTMLElement | null;
    ref.current?.querySelector<HTMLElement>('button')?.focus();
    const outside = (event: MouseEvent) => {
      const target = event.target as Element;
      // The Share button and the titlebar pill toggle the popover themselves.
      if (!ref.current?.parentElement?.contains(target) && !target.closest?.('.cast-presence-pill')) close.current();
    };
    // Captured, so the app's own Escape handler sees it as spent.
    const escape = (event: KeyboardEvent) => {
      if (event.key !== 'Escape' || document.querySelector('dialog[open]')) return;
      event.preventDefault();
      close.current();
      before?.focus();
    };
    document.addEventListener('mousedown', outside);
    document.addEventListener('keydown', escape, true);
    return () => {
      document.removeEventListener('mousedown', outside);
      document.removeEventListener('keydown', escape, true);
    };
  }, []);

  const copy = () =>
    void navigator.clipboard.writeText(study.url).then(
      () => notify(t('cast.urlCopied')),
      () => notify(t('stage.copyFailed'), 'bad'),
    );

  const stop = async () => {
    setStopping(true);
    try {
      props.onStopped(await call<CastStatus>('cast_unshare_lesson', { explainerId: study.explainerId }));
    } catch (reason) {
      setStopping(false);
      notify(errorText(reason), 'bad');
    }
  };

  const followers = study.followers ?? 0;
  const pulse = study.pulse;
  const gotIt = pulse?.gotIt ?? 0;
  const lost = pulse?.lost ?? 0;
  const slides = [...(pulse?.slides ?? [])]
    .filter((s) => s.gotIt > 0 || s.lost > 0)
    .sort((a, b) => b.lost - a.lost || a.slideIndex - b.slideIndex);
  const missedConcepts = pulse?.missedConcepts ?? [];
  const hasGap = lost > 0 || missedConcepts.length > 0;
  const gapDetails = [
    ...slides
      .filter((s) => s.lost > 0)
      .slice(0, 3)
      .map((s) => `${t('stage.shareSlide', { n: s.slideIndex + 1 })} (${t('stage.shareLostCount', { n: s.lost })})`),
    ...missedConcepts.slice(0, 4).map((c) => `${c.concept} (${c.count})`),
  ].join(', ');
  const gapPrompt = t('stage.addressGapPrompt', { title: study.title, details: gapDetails });

  return (
    <div class="popover share-popover" role="dialog" aria-label={t('stage.shareLive')} ref={ref}>
      {study.explainerId !== props.lessonId && <strong dir="auto">{study.title}</strong>}
      <div
        class="cast-qr-large"
        // Safe: deterministic inline SVG generated locally by src-tauri/src/cast.rs.
        dangerouslySetInnerHTML={{ __html: study.qrSvg }}
      />
      <button type="button" class="cast-url-button" title={study.url} onClick={copy}>
        <code dir="ltr" class="ellipsis">
          {study.url.replace(/^https?:\/\//, '')}
        </code>
        <span class="cast-url-copy-label">
          <Icon name="copy" size={13} />
          <span>{t('cast.copyUrl')}</span>
        </span>
      </button>
      <div class="share-telemetry">
        <div class="share-room-row">
          <span class="share-followers">
            <span class={followers > 0 ? 'share-dot is-live' : 'share-dot'} aria-hidden="true" />
            <span>{tn('stage.shareFollowers', followers)}</span>
          </span>
          {(gotIt > 0 || lost > 0) && (
            <span class="share-counts">
              {gotIt > 0 && <span class="share-tally good">{t('stage.shareGotItCount', { n: gotIt })}</span>}
              {lost > 0 && <span class="share-tally warn">{t('stage.shareLostCount', { n: lost })}</span>}
            </span>
          )}
        </div>
        {slides.length > 0 && (
          <div class="share-slides">
            {slides.slice(0, 3).map((s) => (
              <div key={s.slideIndex} class="share-slide-row">
                <span>{t('stage.shareSlide', { n: s.slideIndex + 1 })}</span>
                <span class="share-counts">
                  {s.gotIt > 0 && <span class="share-tally good">{t('stage.shareGotItCount', { n: s.gotIt })}</span>}
                  {s.lost > 0 && <span class="share-tally warn">{t('stage.shareLostCount', { n: s.lost })}</span>}
                </span>
              </div>
            ))}
          </div>
        )}
        {missedConcepts.length > 0 && (
          <div class="share-concepts">
            <span class="share-concepts-label">{t('stage.shareMissedConcepts')}</span>
            <div class="share-concept-chips">
              {missedConcepts.slice(0, 4).map((c) => (
                <span key={c.concept} class="share-concept-chip" dir="auto">
                  {c.concept} · {c.count}
                </span>
              ))}
            </div>
          </div>
        )}
        {hasGap && props.onAddressGap && (
          <button
            type="button"
            class="button primary small share-address-gap"
            onClick={() => props.onAddressGap?.(gapPrompt, study.explainerId, study.title)}
          >
            <Icon name="spark" size={12} />
            <span>{t('stage.addressGap')}</span>
          </button>
        )}
      </div>
      <button type="button" class="button small share-stop" disabled={stopping} onClick={() => void stop()}>
        <Icon name="stop" size={12} />
        <span>{t('stage.stopShare')}</span>
      </button>
    </div>
  );
}

export function ExplainerStage(props: ExplainerStageProps) {
  const locale = useLocale();
  const [showing, setShowing] = useState<Showing | null>(null);
  const [detail, setDetail] = useState<ExplainerDetail | null>(null);
  const [sources, setSources] = useState<ExplainerSourceLink[]>([]);
  const [version, setVersion] = useState(props.target.version);
  const [frameVer, setFrameVer] = useState<number | undefined>(undefined);
  const [reload, setReload] = useState(0);
  const [error, setError] = useState<string | null>(null);
  const [fault, setFault] = useState<string | null>(null);
  const [link, setLink] = useState<string | null>(null);
  const [menu, setMenu] = useState<'actions' | 'organize' | null>(null);
  const [exporting, setExporting] = useState(false);
  const [versionsOpen, setVersionsOpen] = useState(false);
  const [frameReady, setFrameReady] = useState(false);
  const [traps, setTraps] = useState(0);
  const [quizOutcome, setQuizOutcome] = useState<QuizOutcome | null>(null);
  const [quizNonce, setQuizNonce] = useState(0);
  const [zoomIdx, setZoomIdx] = useState<number>(DEFAULT_ZOOM_IDX);
  const [listening, setListening] = useState(false);
  const [deckPlaying, setDeckPlaying] = useState(false);
  const [deckHasNotes, setDeckHasNotes] = useState(false);
  const [deckSlideCount, setDeckSlideCount] = useState(0);
  const [hasSpeechVoice, setHasSpeechVoice] = useState(() => {
    if (typeof window === 'undefined') return false;
    if ('__TAURI_INTERNALS__' in window) return true;
    if (!window.speechSynthesis || typeof SpeechSynthesisUtterance === 'undefined') return false;
    return window.speechSynthesis.getVoices().length > 0;
  });
  const [teachBackOpen, setTeachBackOpen] = useState(false);
  const [teachBackText, setTeachBackText] = useState('');
  const [teachBackConcepts, setTeachBackConcepts] = useState<string[]>([]);
  const [enrichingCheatsheet, setEnrichingCheatsheet] = useState(false);
  const [bringingBack, setBringingBack] = useState(false);
  const teachBackSpoken = useRef('');
  const teachBackVoice = useVoiceInput({
    lang: locale,
    onTranscript: (text, isFinal) => {
      const base = teachBackSpoken.current;
      const joined = base ? `${base} ${text}` : text;
      setTeachBackText(joined);
      if (isFinal) teachBackSpoken.current = joined;
    },
    onError: () => notify(t('chat.micDenied'), 'bad'),
  });
  const stopTeachBackVoiceRef = useRef(teachBackVoice.stop);
  stopTeachBackVoiceRef.current = teachBackVoice.stop;
  const listeningRef = useRef(false);
  listeningRef.current = listening;
  const deckPlayingRef = useRef(false);
  deckPlayingRef.current = deckPlaying;
  const deckAdvancingRef = useRef(false);
  const deckPlayingSlideRef = useRef<number | null>(null);
  const deckSilentTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const deckSpeechGenRef = useRef(0);
  const playDeckSlideRef = useRef<(deck: DeckState) => void>(() => {});
  const stopDeckPlaybackRef = useRef<() => void>(() => {});
  const frame = useRef<HTMLIFrameElement>(null);
  const zoom = ZOOM_STEPS[zoomIdx];
  const host = useRef<ExplainerHost | null>(null);
  const sentStageOpsRef = useRef(0);
  const sentStageOpsOriginRef = useRef<{ source?: string; head: unknown }>({ source: undefined, head: undefined });
  /** One per showing received: the frame must be rebuilt even if the token repeats. */
  const generation = useRef(0);
  const latest = useRef(props);
  latest.current = props;
  const detailRef = useRef(detail);
  detailRef.current = detail;
  const versionRef = useRef(version);
  versionRef.current = version;
  const frameVerRef = useRef(frameVer);
  frameVerRef.current = frameVer;
  const usedRef = useRef(false);
  const pinnedByUserRef = useRef(false);
  const markUsed = useCallback(() => {
    if (usedRef.current) return;
    usedRef.current = true;
    latest.current.onUse?.(true);
  }, []);
  useEffect(() => () => latest.current.onUse?.(false), []);
  useEffect(() => {
    const onBlur = () => {
      if (document.activeElement === frame.current) {
        markUsed();
      }
    };
    window.addEventListener('blur', onBlur);
    return () => window.removeEventListener('blur', onBlur);
  }, [markUsed]);
  const live = useRef<{ deck: DeckState | null; widgets: StageContext; readable: string; missedConcepts?: string[] }>({
    deck: null,
    widgets: {},
    readable: '',
  });
  const narratedSlideRef = useRef<number | null>(null);
  const waitingReadableRef = useRef(false);
  const readableFallbackTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const narrateBeatRef = useRef<() => void>(() => {});
  const publishFocus = useCallback(() => {
    const d = detailRef.current;
    if (!d) return;
    const { deck, widgets } = live.current;
    const shown = versionRef.current ?? frameVerRef.current;
    setStageFocus({
      explainerId: d.id,
      title: d.title,
      ...(deck ? { slide: deck.slideIndex + 1, slideCount: deck.slideCount, slideTitle: deck.title || undefined } : {}),
      ...(shown !== undefined && shown !== d.currentVersion
        ? { earlier: { shown, latest: d.currentVersion } }
        : {}),
      ...widgets,
    });
  }, []);

  // Keep selected version in sync when the stage target is updated in-place (e.g. patched v1 -> v2).
  useEffect(() => {
    pinnedByUserRef.current = false;
    setVersion(props.target.version);
    setZoomIdx(DEFAULT_ZOOM_IDX);
    stopTeachBackVoiceRef.current();
    teachBackSpoken.current = '';
    setTeachBackOpen(false);
    setTeachBackText('');
    setTeachBackConcepts([]);
    // An answer half-written when the app went away is waiting right where it was.
    const saved = takeRestored<{ text?: string; concepts?: string[] }>('teachback_draft', `stage:${props.target.idOrSlug}`);
    if (saved?.text) {
      setTeachBackText(saved.text);
      setTeachBackConcepts(Array.isArray(saved.concepts) ? saved.concepts.filter((c) => typeof c === 'string') : []);
      setTeachBackOpen(true);
    }
  }, [props.target.idOrSlug, props.target.version]);

  useCheckpoint(
    'teachback_draft',
    `stage:${props.target.idOrSlug}`,
    teachBackOpen && teachBackText.trim() ? { text: teachBackText, concepts: teachBackConcepts } : null,
  );

  const adopt = useCallback((next: ExplainerDetail) => {
    detailRef.current = next;
    setDetail(next);
    latest.current.onLoaded(next);
  }, []);

  useEffect(() => {
    let stale = false;
    if (!pinnedByUserRef.current) {
      usedRef.current = false;
      latest.current.onUse?.(false);
    } else {
      usedRef.current = true;
      latest.current.onUse?.(true);
    }
    setError(null);
    setFault(null);
    setLink(null);
    setQuizOutcome(null);
    call<Showing>('open_explainer_showing', {
      idOrSlug: props.target.idOrSlug,
      version,
      theme: latest.current.theme,
      skin: latest.current.skin ?? 'classic',
    }).then(
      (next) => {
        if (stale) return;
        generation.current += 1;
        setFrameReady(false);
        const loadedVersion = version ?? next.explainer.currentVersion;
        if (version === undefined) setFrameVer(next.explainer.currentVersion);
        setShowing(next);
        setSources(Array.isArray(next.sources) ? next.sources : []);
        adopt(next.explainer);
        latest.current.onFrameVersion?.(next.explainer.id, next.explainer.slug, loadedVersion);
        if (!Array.isArray(next.sources)) {
          call<ExplainerSourceLink[]>('list_explainer_sources', { explainerId: next.explainer.id }).then(
            (list) => !stale && Array.isArray(list) && setSources(list),
            () => {},
          );
        }
      },
      (reason) => !stale && setError(errorText(reason)),
    );
    return () => {
      stale = true;
    };
  }, [props.target.idOrSlug, version, reload, props.refreshNonce, adopt]);

  // Layout effect: the listener must exist before the frame can say hello.
  useLayoutEffect(() => {
    if (!showing) return;
    const explainer = { ...showing.explainer };
    const kind = showing.explainer.kind;
    const renderedVersion = versionRef.current ?? showing.explainer.currentVersion;
    const pageMeta = { explainerId: explainer.id, version: renderedVersion };
    const openedAt = performance.now();
    let rendered = false;
    const created = createExplainerHost({
      explainer,
      frameWindow: () => frame.current?.contentWindow,
      theme: () => latest.current.theme,
      skin: () => latest.current.skin ?? 'classic',
      patchStore: async (explainerId, changes) => {
        const response = await call<{ store?: Record<string, unknown> }>('explainer_store_patch', { explainerId, changes });
        // A page that reloads itself must boot with what it just saved.
        if (response?.store) explainer.store = response.store;
      },
      runAction: async (explainerId, name, payload) => {
        const reply = await call<{
          result?: unknown;
          arc?: { conversationId?: string; continue?: boolean };
        }>('explainer_action', { explainerId, name, payload });
        if (reply?.arc?.continue && typeof reply.arc.conversationId === 'string' && reply.arc.conversationId) {
          latest.current.onArcStepDone?.(reply.arc.conversationId);
        }
        return reply;
      },
      onAction: (name, payload) => {
        markUsed();
        if (name === 'ask_tutor') {
          const prompt = (payload as { prompt?: unknown }).prompt;
          if (typeof prompt === 'string' && prompt.trim()) latest.current.onAskTutor(prompt, showing.explainer);
        } else if (name === 'quiz_submit') {
          setQuizOutcome(parseQuizOutcome(payload));
          setQuizNonce((n) => n + 1);
          latest.current.onLibraryChanged();
          recordStudySession('quiz', newStudySessionId());
        } else if (name === 'flashcard_rate') {
          latest.current.onLibraryChanged();
        }
      },
      onFault: (message) => {
        setFault(message);
        reportExplainer(kind, { fault: message }, pageMeta);
      },
      onOpen: setLink,
      onShortcut: (shortcut) => latest.current.onShortcut(shortcut),
      onStageContext: (widgets) => {
        // A signal to the app, not a new state of the page.
        if (widgets.stage === REVEAL_DONE) {
          latest.current.onRevealDone?.();
          return;
        }
        live.current.widgets = widgets;
        if (widgets.missedConcepts?.length) live.current.missedConcepts = widgets.missedConcepts;
        publishFocus();
        if (isBetCommitContext(widgets.stage)) {
          latest.current.onBetCommit?.({
            ...widgets,
            missedConcepts: widgets.missedConcepts ?? live.current.missedConcepts,
          });
        }
      },
      onStagePulse: (pulse) => {
        void call('stage_pulse', { ...pulse }).catch(() => {});
      },
      onReadableText: (text) => {
        live.current.readable = text;
        if (listeningRef.current && waitingReadableRef.current) {
          waitingReadableRef.current = false;
          if (readableFallbackTimerRef.current) {
            clearTimeout(readableFallbackTimerRef.current);
            readableFallbackTimerRef.current = null;
          }
          narrateBeatRef.current();
        }
      },
      onDeckState: (deckState) => {
        if (deckState && deckState.slideIndex > 0) markUsed();
        live.current.deck = deckState;
        publishFocus();
        void call('cast_update_deck_state', { deckState, explainerId: explainer.id }).catch(() => {});
        setDeckSlideCount(deckState?.slideCount ?? 0);
        if (deckState?.notes.trim()) setDeckHasNotes(true);
        if (deckPlayingRef.current) {
          if (!deckState) {
            stopDeckPlaybackRef.current();
          } else if (deckState.slideIndex !== deckPlayingSlideRef.current) {
            if (deckAdvancingRef.current) {
              deckAdvancingRef.current = false;
              playDeckSlideRef.current(deckState);
            } else {
              stopDeckPlaybackRef.current();
            }
          }
          return;
        }
        if (listeningRef.current && deckState && deckState.slideIndex !== narratedSlideRef.current) {
          narrateBeatRef.current();
        }
      },
      onReady: () => {
        if (!rendered) {
          rendered = true;
          reportExplainer(kind, { renderMs: performance.now() - openedAt }, pageMeta);
        }
        const pending = latest.current.liveStageSource === 'rpc' ? [] : (latest.current.liveStageOps ?? []);
        sentStageOpsOriginRef.current = { source: latest.current.liveStageSource, head: pending[0] };
        while (sentStageOpsRef.current < pending.length) {
          created.sendStageOps(pending[sentStageOpsRef.current] as unknown as StageDeltaPayload);
          sentStageOpsRef.current += 1;
        }
      },
    });
    host.current = created;
    sentStageOpsRef.current = 0;
    setDeckHasNotes(false);
    setDeckSlideCount(0);
    live.current = { deck: null, widgets: {}, readable: '', missedConcepts: undefined };
    window.addEventListener('message', created.handleWindowMessage);
    const unsubDeckCmd = subscribeEvents({
      deckCommand: (cmd) => {
        if (cmd && typeof cmd.action === 'string') {
          host.current?.sendDeckCommand(cmd.action);
        }
      },
    });
    return () => {
      unsubDeckCmd();
      window.removeEventListener('message', created.handleWindowMessage);
      created.dispose();
      host.current = null;
      if (readableFallbackTimerRef.current) {
        clearTimeout(readableFallbackTimerRef.current);
        readableFallbackTimerRef.current = null;
      }
      waitingReadableRef.current = false;
      narratedSlideRef.current = null;
      stopDeckPlaybackRef.current();
      if (listeningRef.current) {
        listeningRef.current = false;
        setListening(false);
        void stopSpeech();
      }
      void call('cast_update_deck_state', { deckState: null }).catch(() => {});
    };
  }, [showing, publishFocus, markUsed]);

  // A shared lesson follows what the Stage shows, so a new version reaches the followers too.
  useEffect(() => {
    if (!showing) return;
    const { id, currentVersion } = showing.explainer;
    void call('cast_share_lesson', { explainerId: id, version: versionRef.current ?? currentVersion, refresh: true }).catch(() => {});
  }, [showing]);

  // The title is known once the lesson loads; the page's own context follows it.
  useEffect(() => {
    if (showing && detail) publishFocus();
  }, [showing, detail?.id, detail?.title, detail?.currentVersion, version, frameVer, publishFocus]);
  useEffect(() => () => setStageFocus(null), []);

  useEffect(() => host.current?.setTheme({ theme: props.theme, skin: props.skin ?? 'classic' }), [props.theme, props.skin]);

  useEffect(() => {
    const ops = props.liveStageSource === 'rpc' ? [] : (props.liveStageOps ?? []);
    const prev = sentStageOpsOriginRef.current;
    if (
      ops.length < sentStageOpsRef.current ||
      ops[0] !== prev.head ||
      props.liveStageSource !== prev.source
    ) {
      sentStageOpsRef.current = 0;
      sentStageOpsOriginRef.current = { source: props.liveStageSource, head: ops[0] };
    }
    if (!host.current) return;
    while (sentStageOpsRef.current < ops.length) {
      host.current.sendStageOps(ops[sentStageOpsRef.current] as unknown as StageDeltaPayload);
      sentStageOpsRef.current += 1;
    }
  }, [props.liveStageOps, props.liveStageSource]);

  // Library changes refresh the header. Only a new version reloads the frame: anything
  // else would throw away a half-finished quiz.
  const seen = useRef(props.libraryRevision);
  useEffect(() => {
    const current = detailRef.current;
    if (seen.current === props.libraryRevision || !current) return;
    seen.current = props.libraryRevision;
    let stale = false;
    call<ExplainerDetail>('get_explainer', { idOrSlug: current.id }).then(
      (next) => {
        if (stale) return;
        const prev = detailRef.current;
        const newer = prev ? next.currentVersion > prev.currentVersion : false;
        adopt(next);
        if (newer && !usedRef.current) {
          if (versionRef.current === undefined) setReload((n) => n + 1);
          else setVersion(next.currentVersion);
        }
      },
      (reason) => {
        if (stale) return;
        if ((reason as { code?: string }).code === 'not_found') latest.current.onClose();
      },
    );
    call<ExplainerSourceLink[]>('list_explainer_sources', { explainerId: current.id }).then(
      (list) => !stale && Array.isArray(list) && setSources(list),
      () => {},
    );
    return () => {
      stale = true;
    };
  }, [props.libraryRevision, adopt]);

  useEffect(() => {
    setTraps(0);
  }, [detail?.id]);
  useEffect(() => {
    if (!detail?.id) return;
    let stale = false;
    call<Misconception[]>('list_open_misconceptions', { explainerId: detail.id }).then(
      (list) => !stale && setTraps(Array.isArray(list) ? list.length : 0),
      () => {},
    );
    return () => {
      stale = true;
    };
  }, [detail?.id, props.libraryRevision, quizNonce]);

  const togglePin = async () => {
    if (!detail) return;
    try {
      adopt(await call<ExplainerDetail>('organize_explainer', { explainerId: detail.id, pinned: !detail.pinned }));
      props.onLibraryChanged();
    } catch (reason) {
      notify(errorText(reason), 'bad');
    }
  };

  const exportHtml = async () => {
    if (!detail) return;
    try {
      const { filename, html } = await call<{ filename: string; html: string }>('export_explainer_html', {
        explainerId: detail.id,
      });
      downloadText(filename, html);
      notify(t('stage.exported', { file: filename }));
    } catch (reason) {
      notify(errorText(reason), 'bad');
    }
  };

  const exportDeck = async (format: 'apkg' | 'tsv') => {
    if (!detail) return;
    try {
      const { filename, mimeType, dataBase64 } = await call<{
        filename: string;
        mimeType: string;
        dataBase64: string;
      }>('export_flashcard_deck', { explainerId: detail.id, format });
      downloadBase64(filename, dataBase64, mimeType);
      notify(t('stage.exported', { file: filename }));
    } catch (reason) {
      notify(errorText(reason), 'bad');
    }
  };

  const printLesson = () => {
    if (host.current?.print()) return;
    try {
      frame.current?.contentWindow?.print();
    } catch {
      window.print();
    }
  };

  const enrichCheatsheet = async () => {
    if (!detail || detail.kind !== 'cheatsheet' || enrichingCheatsheet) return;
    setEnrichingCheatsheet(true);
    try {
      const res = await call<{ explainer?: ExplainerDetail; version?: number }>('enrich_cheatsheet', {
        explainerId: detail.id,
      });
      if (res?.explainer) adopt(res.explainer);
      pinnedByUserRef.current = false;
      setVersion(undefined);
      setReload((n) => n + 1);
      props.onLibraryChanged();
      notify(t('stage.cheatsheetEnriched'));
    } catch (reason) {
      notify(errorText(reason), 'bad');
    } finally {
      setEnrichingCheatsheet(false);
    }
  };

  const shownVersion = version ?? frameVer ?? detail?.currentVersion;

  const bringBack = async () => {
    if (!detail || shownVersion === undefined || shownVersion === detail.currentVersion || bringingBack) return;
    setBringingBack(true);
    try {
      const picked = detail.versions.find((v) => v.version === shownVersion);
      const when = formatTimelineWhen(picked?.createdAt ?? 0, locale);
      const res = await call<{ explainer?: ExplainerDetail; version?: number }>('bring_back_explainer_version', {
        explainerId: detail.id,
        version: shownVersion,
        note: t('timeline.note', { when }),
      });
      if (res?.explainer) adopt(res.explainer);
      pinnedByUserRef.current = false;
      setVersion(undefined);
      setReload((n) => n + 1);
      props.onLibraryChanged();
    } catch (reason) {
      notify(errorText(reason), 'bad');
    } finally {
      setBringingBack(false);
    }
  };

  const stopDeckPlayback = useCallback(() => {
    deckSpeechGenRef.current += 1;
    if (deckSilentTimerRef.current) {
      clearTimeout(deckSilentTimerRef.current);
      deckSilentTimerRef.current = null;
    }
    deckAdvancingRef.current = false;
    deckPlayingSlideRef.current = null;
    if (deckPlayingRef.current) {
      deckPlayingRef.current = false;
      setDeckPlaying(false);
      try {
        window.speechSynthesis?.cancel();
      } catch {
        // Ignore unavailable speech synthesis during teardown.
      }
      if (typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window) {
        void stopSpeech();
      }
    }
  }, []);
  stopDeckPlaybackRef.current = stopDeckPlayback;

  useEffect(() => {
    const isTauri = typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window;
    const synth = typeof window !== 'undefined' ? window.speechSynthesis : undefined;
    if (!synth || typeof SpeechSynthesisUtterance === 'undefined') {
      setHasSpeechVoice(isTauri);
      return;
    }
    const updateVoices = () => setHasSpeechVoice(isTauri || synth.getVoices().length > 0);
    updateVoices();
    synth.addEventListener?.('voiceschanged', updateVoices);
    return () => synth.removeEventListener?.('voiceschanged', updateVoices);
  }, []);

  playDeckSlideRef.current = (deck: DeckState) => {
    if (!deckPlayingRef.current) return;
    if (deckSilentTimerRef.current) {
      clearTimeout(deckSilentTimerRef.current);
      deckSilentTimerRef.current = null;
    }
    deckPlayingSlideRef.current = deck.slideIndex;
    const myGen = ++deckSpeechGenRef.current;
    const advanceOrStop = () => {
      if (!deckPlayingRef.current || myGen !== deckSpeechGenRef.current) return;
      const cur = live.current.deck;
      if (!cur || cur.slideIndex >= cur.slideCount - 1) {
        stopDeckPlayback();
        return;
      }
      deckAdvancingRef.current = true;
      const steps = Math.max(1, cur.buildCount - cur.buildStep + 1);
      for (let i = 0; i < steps; i++) host.current?.sendDeckCommand('next');
    };
    const notes = deck.notes.trim();
    if (!notes) {
      deckSilentTimerRef.current = setTimeout(() => {
        deckSilentTimerRef.current = null;
        advanceOrStop();
      }, 4000);
      return;
    }
    const synth = typeof window !== 'undefined' ? window.speechSynthesis : undefined;
    const Utterance = typeof SpeechSynthesisUtterance !== 'undefined' ? SpeechSynthesisUtterance : undefined;
    if (synth && Utterance && synth.getVoices().length > 0) {
      if (synth.speaking) synth.cancel();
      const utterance = new Utterance(notes);
      utterance.lang = locale;
      utterance.onend = advanceOrStop;
      utterance.onerror = () => {
        if (myGen === deckSpeechGenRef.current) stopDeckPlayback();
      };
      synth.speak(utterance);
      return;
    }
    if (typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window) {
      void speakText(notes, {
        lang: locale,
        onEnd: advanceOrStop,
        onCancel: () => {
          if (myGen === deckSpeechGenRef.current) stopDeckPlayback();
        },
      }).then((started) => {
        if (!started && myGen === deckSpeechGenRef.current) stopDeckPlayback();
      });
      return;
    }
    stopDeckPlayback();
  };

  const toggleDeckPlay = () => {
    if (deckPlayingRef.current) {
      stopDeckPlayback();
      return;
    }
    const deck = live.current.deck;
    if (!deck || !hasSpeechVoice) return;
    if (listeningRef.current) stopNarration();
    deckPlayingRef.current = true;
    deckAdvancingRef.current = false;
    setDeckPlaying(true);
    playDeckSlideRef.current(deck);
  };

  const stopNarration = useCallback(() => {
    stopDeckPlayback();
    if (readableFallbackTimerRef.current) {
      clearTimeout(readableFallbackTimerRef.current);
      readableFallbackTimerRef.current = null;
    }
    waitingReadableRef.current = false;
    narratedSlideRef.current = null;
    if (listeningRef.current) {
      listeningRef.current = false;
      setListening(false);
      void stopSpeech();
    }
  }, []);

  const openTeachBack = useCallback(
    (concepts: string[] = []) => {
      stopNarration();
      stopTeachBackVoiceRef.current();
      teachBackSpoken.current = '';
      setTeachBackConcepts(concepts);
      setTeachBackText('');
      setTeachBackOpen(true);
    },
    [stopNarration],
  );

  const closeTeachBack = useCallback(() => {
    stopTeachBackVoiceRef.current();
    teachBackSpoken.current = '';
    setTeachBackOpen(false);
    setTeachBackText('');
    setTeachBackConcepts([]);
  }, []);

  const toggleTeachBackMic = () => {
    if (!teachBackVoice.listening) teachBackSpoken.current = teachBackText.trim();
    teachBackVoice.toggle();
  };

  const submitTeachBack = () => {
    const clean = teachBackText.trim();
    if (!detail || !clean) return;
    teachBackVoice.stop();
    teachBackSpoken.current = '';
    const promptBody =
      teachBackConcepts.length > 0
        ? t('teachBack.stageExplainConceptsPrompt', {
            title: detail.title,
            concepts: teachBackConcepts.join(', '),
            explanation: clean,
          })
        : t('teachBack.stageExplainPrompt', {
            title: detail.title,
            explanation: clean,
          });
    setTeachBackOpen(false);
    setTeachBackText('');
    setTeachBackConcepts([]);
    recordStudySession('teach_back', newStudySessionId());
    props.onRepair(`/teach-back ${promptBody}`, detail, '');
  };

  narrateBeatRef.current = () => {
    if (!listeningRef.current) return;
    const deck = live.current.deck;
    const d = detailRef.current;
    const onCancel = () => {
      waitingReadableRef.current = false;
      narratedSlideRef.current = null;
      listeningRef.current = false;
      setListening(false);
    };
    if (deck) {
      narratedSlideRef.current = deck.slideIndex;
      const beatText = deck.notes.trim() || live.current.readable.trim() || deck.title.trim();
      if (!beatText) return stopNarration();
      void speakText(beatText, {
        lang: locale,
        onCancel,
        onEnd: () => {
          if (!listeningRef.current) return;
          const cur = live.current.deck;
          if (cur && cur.slideIndex < cur.slideCount - 1) {
            const steps = Math.max(1, cur.buildCount - cur.buildStep + 1);
            for (let i = 0; i < steps; i++) host.current?.sendDeckCommand('next');
          } else {
            listeningRef.current = false;
            narratedSlideRef.current = null;
            setListening(false);
          }
        },
      }).then((started) => !started && stopNarration());
      return;
    }
    const sectionText = live.current.readable.trim() || d?.summary?.trim() || d?.title?.trim() || '';
    if (!sectionText) return stopNarration();
    void speakText(sectionText, {
      lang: locale,
      onCancel,
      onEnd: () => {
        listeningRef.current = false;
        setListening(false);
      },
    }).then((started) => !started && stopNarration());
  };

  const toggleListen = () => {
    if (listeningRef.current) {
      stopNarration();
      return;
    }
    stopDeckPlayback();
    listeningRef.current = true;
    setListening(true);
    markUsed();
    if (!live.current.deck && !live.current.readable.trim()) {
      waitingReadableRef.current = true;
      host.current?.requestReadableText();
      readableFallbackTimerRef.current = setTimeout(() => {
        readableFallbackTimerRef.current = null;
        if (listeningRef.current && waitingReadableRef.current) {
          waitingReadableRef.current = false;
          narrateBeatRef.current();
        }
      }, 50);
      return;
    }
    narrateBeatRef.current();
  };

  const sharing = Boolean(props.study && props.shareOpen);
  const shareLive = async () => {
    if (!detail) return;
    if (props.study?.explainerId === detail.id) return props.onShareOpen?.(!props.shareOpen);
    try {
      const status = await call<CastStatus>('cast_share_lesson', {
        explainerId: detail.id,
        version: shownVersion,
        deckState: live.current.deck,
      });
      props.onShared?.(status);
      props.onShareOpen?.(true);
    } catch (reason) {
      notify(errorText(reason), 'bad');
    }
  };
  // The way forward first, then what the lesson is related to.
  const jump = detail ? primaryJump(detail) : undefined;
  const links = jump ? [jump, ...detail!.links.filter((l) => l !== jump)] : (detail?.links ?? []);
  const shown = shownVersion ?? detail?.currentVersion;
  const earlier = detail !== null && shown !== detail.currentVersion;
  const deckPlayable = detail?.kind === 'slideshow' && hasSpeechVoice && (deckHasNotes || deckSlideCount > 1);
  // One thing to do next, never a row of them.
  const cta = props.resume
    ? { label: t('review.resume', { n: props.resume.left }), run: props.resume.run }
    : detail && traps > 0
      ? { label: t('trap.open', { n: traps }), run: () => props.onReview(detail.id, Date.now()) }
      : detail && detail.dueCards > 0
        ? { label: t('library.review', { cards: tn('count.card', detail.dueCards) }), run: () => props.onReview(detail.id) }
        : null;
  const postQuizAction = buildPostQuizAction({
    detail,
    outcome: quizOutcome,
    traps,
    tutorName: props.tutorName,
    onDismiss: () => setQuizOutcome(null),
    onRepair: props.onRepair,
    onReview: props.onReview,
    onOpenLink: props.onOpenLink,
    onTeachBack: (_target, missedConcepts) => openTeachBack(missedConcepts),
  });
  const trigger = useRef<HTMLSpanElement>(null);
  const closeMenu = () => {
    // Keyboard users return to where they were; a click elsewhere keeps its own focus.
    if (trigger.current?.contains(document.activeElement)) trigger.current.querySelector('button')?.focus();
    setMenu(null);
    setExporting(false);
  };

  return (
    <section class="stage" aria-label={t('stage.label')}>
      <header class="stage-head">
        <div class="crumbs">
          {props.onReturnToLivingSheet && (
            <>
              <button type="button" class="stage-back" data-action="return-living-sheet" onClick={props.onReturnToLivingSheet}>
                {t('sheet.name')}
              </button>
              <Icon name="chevron" size={12} />
            </>
          )}
          {props.onBackToGraph && (
            <>
              <button type="button" class="stage-back" onClick={props.onBackToGraph}>
                {t('graph.back')}
              </button>
              <Icon name="chevron" size={12} />
            </>
          )}
          {(detail?.subjectId || detail?.topicId) && (
            <span class="crumbs-path">
              {detail.subjectId && (
                <>
                  <button type="button" title={detail.subjectName ?? undefined} onClick={() => props.onFilter(detail.subjectId!)}>
                    {detail.subjectName}
                  </button>
                  <Icon name="chevron" size={12} />
                </>
              )}
              {detail.topicId && (
                <>
                  <button type="button" title={detail.topicName ?? undefined} onClick={() => props.onFilter(detail.subjectId!, detail.topicId!)}>
                    {detail.topicName}
                  </button>
                  <Icon name="chevron" size={12} />
                </>
              )}
            </span>
          )}
          {props.onOpenOriginalChat && detail?.originChat && detail.originChat.conversationId !== props.conversationId && (
            <button
              type="button"
              class="link-chip origin-chat"
              title={t('stage.jumpToChat', { title: detail.originChat.conversationTitle })}
              onClick={() => props.onOpenOriginalChat?.(detail.originChat!)}
            >
              {t('stage.openOriginalChat')}
            </button>
          )}
          <span class="stage-title">
            <h1 class="ellipsis" dir="auto" title={detail?.title ?? undefined}>{detail?.title ?? t('stage.opening')}</h1>
            {detail && <MasteryRing score={detail.masteryScore} size={26} />}
          </span>
          {detail && detail.versions.length > 1 && !earlier && (
            <button
              type="button"
              class="stage-version"
              aria-expanded={versionsOpen}
              aria-label={`${t('timeline.label')}: v${shown}`}
              onClick={() => setVersionsOpen((open) => !open)}
            >
              v{shown}
              <Icon name="down" size={12} />
            </button>
          )}
        </div>
        {detail && detail.versions.length > 1 && (versionsOpen || earlier) && (
          <Timeline
            versions={detail.versions}
            shown={shownVersion ?? detail.currentVersion}
            current={detail.currentVersion}
            busy={bringingBack}
            onPick={(chosen) => {
              pinnedByUserRef.current = chosen !== detail.currentVersion;
              markUsed();
              const nextVersion = chosen === detail.currentVersion ? undefined : chosen;
              if (nextVersion === undefined && version === undefined && frameVer !== chosen) {
                setReload((n) => n + 1);
              }
              setVersion(nextVersion);
            }}
            onBringBack={() => void bringBack()}
          />
        )}
        {cta && (
          <button type="button" class="badge due review-pill" onClick={cta.run}>
            {cta.label}
          </button>
        )}
        <div class="stage-actions">
          {detail && (
            <>
              {deckPlayable ? (
                <IconButton
                  icon={deckPlaying ? 'pause' : 'play'}
                  class="stage-deck-play"
                  label={deckPlaying ? t('stage.deckPause') : t('stage.deckPlay')}
                  pressed={deckPlaying}
                  onClick={toggleDeckPlay}
                />
              ) : (
                <IconButton
                  icon={listening ? 'stop' : 'volume'}
                  class="stage-listen"
                  label={listening ? t('stage.stopListen') : t('stage.listen')}
                  pressed={listening}
                  onClick={toggleListen}
                />
              )}
              <span class="share-anchor">
                <IconButton icon="cast" label={t('stage.shareLive')} pressed={sharing} onClick={() => void shareLive()} />
                {props.study && props.shareOpen && (
                  <SharePopover
                    study={props.study}
                    lessonId={detail.id}
                    onAddressGap={(prompt, explainerId, title) => {
                      props.onShareOpen?.(false);
                      const target = detail.id === explainerId ? detail : { ...detail, id: explainerId, title };
                      props.onRepair(prompt, target, '');
                    }}
                    onClose={() => props.onShareOpen?.(false)}
                    onStopped={(status) => {
                      props.onShareOpen?.(false);
                      props.onShared?.(status);
                    }}
                  />
                )}
              </span>
              <span class="organize-anchor" ref={trigger}>
                <IconButton
                  icon="more"
                  label={t('stage.actions')}
                  class="organize-toggle lesson-actions-toggle"
                  pressed={menu !== null}
                  onClick={() => (menu ? closeMenu() : setMenu('actions'))}
                />
                {menu === 'organize' && (
                  <OrganizePopover
                    explainer={detail}
                    subjects={props.subjects}
                    onClose={closeMenu}
                    onSaved={(next) => {
                      adopt(next);
                      props.onLibraryChanged();
                    }}
                    onDeleted={() => {
                      props.onLibraryChanged();
                      props.onClose();
                    }}
                    onRestored={props.onLibraryChanged}
                  />
                )}
                {menu === 'actions' && (
                  <LessonMenu label={t('stage.actions')} onClose={closeMenu}>
                    <ZoomControl index={zoomIdx} onChange={setZoomIdx} />
                    <button
                      type="button"
                      class="lesson-menu-item"
                      aria-pressed={detail.pinned}
                      onClick={() => {
                        void togglePin();
                      }}
                    >
                      <Icon name="pin" size={14} />
                      <span>{detail.pinned ? t('stage.unpin') : t('stage.pin')}</span>
                    </button>
                    <button
                      type="button"
                      class="lesson-menu-item lesson-teach-back"
                      aria-label={t('teachBack.action')}
                      onClick={() => {
                        closeMenu();
                        openTeachBack();
                      }}
                    >
                      <Icon name="mic" size={14} />
                      <span>{t('teachBack.action')}</span>
                    </button>
                    {canRemix(detail.kind) && (
                      <RemixStyle
                        onRemix={(prompt) => {
                          closeMenu();
                          props.onAskTutor(prompt, detail);
                        }}
                      />
                    )}
                    {detail.kind === 'cheatsheet' && (
                      <button
                        type="button"
                        class="lesson-menu-item lesson-enrich-cheatsheet"
                        disabled={enrichingCheatsheet}
                        onClick={() => {
                          closeMenu();
                          void enrichCheatsheet();
                        }}
                      >
                        <Icon name="spark" size={14} />
                        <span>
                          {enrichingCheatsheet ? t('stage.enrichingCheatsheet') : t('stage.enrichCheatsheet', { tutor: props.tutorName })}
                        </span>
                      </button>
                    )}
                    <button
                      type="button"
                      class="lesson-menu-item"
                      data-action="organize"
                      onClick={() => {
                        setMenu('organize');
                      }}
                    >
                      <Icon name="tag" size={14} />
                      <span>{t('organize.open')}</span>
                    </button>
                    <button
                      type="button"
                      class="lesson-menu-item"
                      data-action="export"
                      aria-expanded={exporting}
                      onClick={() => {
                        setExporting((open) => !open);
                      }}
                    >
                      <Icon name="download" size={14} />
                      <span>{t('stage.exportMenu')}</span>
                    </button>
                    {exporting && (
                      <div class="lesson-menu-sub" role="group" aria-label={t('stage.exportMenu')}>
                        <button
                          type="button"
                          class="lesson-menu-item"
                          aria-label={t('stage.export')}
                          onClick={() => {
                            closeMenu();
                            void exportHtml();
                          }}
                        >
                          <Icon name="download" size={14} />
                          <span>{t('stage.export')}</span>
                        </button>
                        {(detail.kind === 'flashcards' || detail.flashcards.length > 0) && (
                          <>
                            <button
                              type="button"
                              class="lesson-menu-item"
                              aria-label={t('deck.exportApkg')}
                              onClick={() => {
                                closeMenu();
                                void exportDeck('apkg');
                              }}
                            >
                              <Icon name="download" size={14} />
                              <span>{t('deck.exportApkg')}</span>
                            </button>
                            <button
                              type="button"
                              class="lesson-menu-item"
                              aria-label={t('deck.exportTsv')}
                              onClick={() => {
                                closeMenu();
                                void exportDeck('tsv');
                              }}
                            >
                              <Icon name="download" size={14} />
                              <span>{t('deck.exportTsv')}</span>
                            </button>
                          </>
                        )}
                        <button
                          type="button"
                          class="lesson-menu-item lesson-print"
                          aria-label={t('stage.print')}
                          onClick={() => {
                            closeMenu();
                            printLesson();
                          }}
                        >
                          <Icon name="print" size={14} />
                          <span>{t('stage.print')}</span>
                        </button>
                      </div>
                    )}
                    <button
                      type="button"
                      class="lesson-menu-item"
                      aria-label={t('stage.restart')}
                      onClick={() => {
                        closeMenu();
                        setReload((n) => n + 1);
                      }}
                    >
                      <Icon name="reload" size={14} />
                      <span>{t('stage.restart')}</span>
                    </button>
                  </LessonMenu>
                )}
              </span>
            </>
          )}
          <IconButton
            icon={props.focus ? 'unfocus' : 'focus'}
            label={props.focus ? t('stage.leaveFocus') : t('stage.focus')}
            pressed={props.focus}
            onClick={props.onToggleFocus}
          />
          <IconButton icon="close" label={t('stage.close')} onClick={props.onClose} />
        </div>
      </header>

      {fault && detail && (
        <div class="notice glitch" role="alert">
          <Icon name="alert" />
          <p class="glitch-text">
            <strong>{t('stage.glitch')}</strong>
          </p>
          <button
            type="button"
            class="button primary small"
            onClick={() => {
              setFault(null);
              props.onRepair(
                t('stage.autofixAsk', { title: detail.title }),
                detail,
                `"${detail.title}" (version ${detail.currentVersion}): ${fault}`,
              );
            }}
          >
            {t('stage.autofix', { tutor: props.tutorName })}
          </button>
          <IconButton icon="close" label={t('common.dismiss')} onClick={() => setFault(null)} />
        </div>
      )}

      {link && (
        <div class="notice" role="status">
          <Icon name="link" />
          <p class="ellipsis">{t('stage.external', { link })}</p>
          <button
            type="button"
            class="button small"
            onClick={() =>
              void navigator.clipboard.writeText(link).then(
                () => {
                  notify(t('stage.linkCopied'));
                  setLink(null);
                },
                () => notify(t('stage.copyFailed'), 'bad'),
              )
            }
          >
            {t('stage.copyLink')}
          </button>
          <IconButton icon="close" label={t('common.dismiss')} onClick={() => setLink(null)} />
        </div>
      )}

      <div class="board">
        {error ? (
          <div class="empty">
            <h2>{t('stage.openFailed')}</h2>
            {learnerError(error) && <p>{learnerError(error)}</p>}
            <button type="button" class="button primary" onClick={() => setReload((n) => n + 1)}>
              {t('common.tryAgain')}
            </button>
          </div>
        ) : showing ? (
          <div class={zoom !== 1 ? 'board-viewport is-zoomed' : 'board-viewport'}>
            <div
              class="board-surface"
              style={
                zoom === 1
                  ? undefined
                  : zoom < 1
                    ? { width: `${100 / zoom}%`, height: `${100 / zoom}%`, transform: `scale(${zoom})`, transformOrigin: 'top left' }
                    : { width: `${100 * zoom}%`, height: `${100 * zoom}%` }
              }
            >
              <iframe
                key={generation.current}
                ref={frame}
                class={frameReady ? 'is-ready' : undefined}
                title={showing.explainer.title}
                sandbox={SANDBOX}
                allow="fullscreen"
                allowFullScreen
                src={showing.url}
                referrerpolicy="no-referrer"
                onLoad={() => setFrameReady(true)}
                style={
                  zoom > 1
                    ? { width: `${100 / zoom}%`, height: `${100 / zoom}%`, transform: `scale(${zoom})`, transformOrigin: 'top left' }
                    : undefined
                }
              />
            </div>
          </div>
        ) : (
          <div class="board-loading" role="status">
            {t('stage.loading')}
          </div>
        )}
      </div>
      {(links.length > 0 || (sources.length > 0 && Boolean(props.onOpenSource)) || postQuizAction || teachBackOpen) && (
        <footer class="stage-foot" aria-label={t('stage.footer')}>
          {(links.length > 0 || (sources.length > 0 && Boolean(props.onOpenSource))) && (
            <div class="lesson-links">
              {props.onOpenSource &&
                sources.map((src) => (
                  <button
                    key={`${src.attachmentId}-${src.page}`}
                    type="button"
                    class="tag link-chip source-link-chip"
                    dir="auto"
                    onClick={() => props.onOpenSource?.(src.attachmentId, src.page)}
                  >
                    <Icon name="file" size={12} />
                    <span>
                      {t(/\.pptx$/i.test(src.filename) ? 'stage.sourceSlideLink' : 'stage.sourceLink', {
                        file: src.filename,
                        page: src.page,
                      })}
                    </span>
                  </button>
                ))}
              {links.map((l) => (
                <button key={`${l.targetId}-${l.relation}`} type="button" class="tag link-chip" dir="auto" title={linkLabel(l)} onClick={() => props.onOpenLink(l.targetId)}>
                  {linkLabel(l)}
                </button>
              ))}
            </div>
          )}
          {postQuizAction && (
            <div class="stage-quiz-next" role="status" aria-live="polite">
              <span class="stage-quiz-score">{postQuizAction.scoreLabel}</span>
              <button type="button" class="button primary small stage-quiz-cta" onClick={postQuizAction.run}>
                {postQuizAction.label}
              </button>
              {postQuizAction.teachBack && (
                <button type="button" class="button small stage-quiz-teach-back" onClick={postQuizAction.teachBack.run}>
                  <Icon name="mic" size={13} />
                  <span>{postQuizAction.teachBack.label}</span>
                </button>
              )}
              <IconButton icon="close" label={t('common.dismiss')} onClick={() => setQuizOutcome(null)} />
            </div>
          )}
          {teachBackOpen && detail && (
            <form
              class="stage-teach-back"
              onSubmit={(e) => {
                e.preventDefault();
                submitTeachBack();
              }}
            >
              <div class="stage-teach-back-head">
                <span class="stage-teach-back-prompt" dir="auto">
                  {teachBackConcepts.length > 0
                    ? t('teachBack.stagePromptConcepts', { title: detail.title, concepts: teachBackConcepts.join(', ') })
                    : t('teachBack.stagePrompt', { title: detail.title })}
                </span>
                <IconButton icon="close" label={t('common.dismiss')} onClick={closeTeachBack} />
              </div>
              <div class="stage-teach-back-row">
                <input
                  class="input"
                  autoFocus
                  dir="auto"
                  value={teachBackText}
                  placeholder={t('teachBack.placeholder')}
                  aria-label={t('teachBack.placeholder')}
                  onInput={(e) => setTeachBackText((e.target as HTMLInputElement).value)}
                />
                {teachBackVoice.supported && (
                  <button
                    type="button"
                    class={`button ghost small stage-teach-back-mic ${teachBackVoice.listening ? 'mic-active' : ''}`}
                    aria-pressed={teachBackVoice.listening}
                    onClick={toggleTeachBackMic}
                  >
                    <Icon name="mic" size={14} />
                    <span>{teachBackVoice.listening ? t('chat.micStop') : t('chat.mic')}</span>
                  </button>
                )}
                <button type="submit" class="button primary small stage-teach-back-submit" disabled={!teachBackText.trim()}>
                  {t('teachBack.submit')}
                </button>
              </div>
            </form>
          )}
        </footer>
      )}
    </section>
  );
}
