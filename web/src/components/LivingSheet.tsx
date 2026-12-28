import { useCallback, useEffect, useMemo, useRef, useState } from 'preact/hooks';
import {
  AudioMasterClock,
  ControlSurface,
  FieldShaderRenderer,
  IslandLayout,
  LivingSheetCamera,
  SheetAuthoringEngine,
  TimelineForkController,
  cameraToCssTransform,
  prefersReducedMotion,
  type BoundingBox,
  type CameraTransform,
  type ControlChangeEvent,
  type ControlGateOp,
  type FieldShaderSpec,
  type ForkDagState,
  type InkStroke,
  type NarrationTimelineState,
  type SheetAuthoringEvent,
  type VisualPulseDescriptor,
} from '../../../runtime/src/living-sheet/index.ts';
import { t } from '../i18n';
import { kindLabel } from '../lib/format';
import { IconButton } from './ui';
import './living-sheet.css';

export interface LiveSheetOpItem {
  id: string;
  label: string;
  /** Accessible description for images when the visible label is intentionally omitted. */
  altLabel?: string;
  /** Visual category of embedded SVG for contrast-aware dark-theme presentation. */
  svgKind?: 'math' | 'diagram' | 'plot' | 'svg';
  body?: string;
  /** Safe `data:image/svg+xml;charset=utf-8,...` URI rendered via isolated `<img>` (zero `innerHTML`). */
  svgDataUri?: string;
  width?: number;
  height?: number;
  truthClass?: 'class_a' | 'class_b';
  x?: number;
  y?: number;
}

export interface PinnedStudyKitArtifact {
  id: string;
  kind: 'quiz' | 'flashcards' | 'cheatsheet' | 'explainer' | 'note' | 'board' | 'slideshow' | 'notebook' | 'test';
  title: string;
  summary: string;
  sourceLabel?: string;
  x?: number;
  y?: number;
}

export interface LivingSheetProps {
  sheetId: string;
  title?: string;
  /** Live tutor or MCP operations rendered on the infinite Sheet. */
  liveOps?: readonly LiveSheetOpItem[];
  /** Declarative interactive controls & pre-reveal bet gates rendered via ControlSurface. */
  controlOps?: readonly ControlGateOp[];
  /** Live GPU/WebGL2/Canvas2D shader fields bound to handles and master clock. */
  fields?: readonly FieldShaderSpec[];
  /** Frozen read-only legacy Study Kit artifacts pinned alongside live ops (never hide live ops!). */
  pinnedArtifacts?: readonly PinnedStudyKitArtifact[];
  /** Narration timeline duration in ms (strictly orthogonal to fork DAG). */
  durationMs?: number;
  /** Total beats on the narration timeline. */
  maxBeat?: number;
  /** Whether the sheet carries narration/multi-step timeline playback. Defaults to `maxBeat > 1`. */
  hasTimeline?: boolean;
  /** Initial fork branch ID (default `'main'`). */
  initialBranchId?: string;
  /** Initial fork revision ID (default `'rev:0'`). */
  initialRev?: string;
  /** Controlled expanded/focus state (toggled via Cmd/Ctrl+Shift+F or Escape). */
  expanded?: boolean;
  /** Audio muted state (when true, every cue emits a visual pulse equivalent). */
  muted?: boolean;
  /** Optional external IslandLayout for cross-sheet spatial persistence. */
  islandLayout?: IslandLayout;
  /** Optional external AudioMasterClock. */
  audioClock?: AudioMasterClock;
  /** Active visual stage-pulse kind from `didactum:stage-pulse` (reduced-motion gated by caller). */
  pulseKind?: string | null;
  /** Callbacks */
  onOpenKcMap?: (bounds: BoundingBox | null) => void;
  onTeachBack?: (sheetId: string) => void;
  onOpenPinnedArtifact?: (artifact: PinnedStudyKitArtifact) => void;
  /** Leaves the sheet; without it there is no Close button. */
  onClose?: () => void;
  onToggleExpand?: (expanded: boolean) => void;
  onControlChange?: (ev: ControlChangeEvent) => void;
  onAuthoringEvent?: (ev: SheetAuthoringEvent) => void;
  onForkBranch?: (dag: ForkDagState) => void;
  onTimelineChange?: (timeline: NarrationTimelineState) => void;
}

function strokeToSvgPath(stroke: InkStroke): string {
  if (stroke.points.length === 0) return '';
  if (stroke.points.length === 1) {
    const p = stroke.points[0];
    return `M ${p.x.toFixed(1)} ${p.y.toFixed(1)} l 0.1 0.1`;
  }
  return stroke.points
    .map((p, i) => `${i === 0 ? 'M' : 'L'} ${p.x.toFixed(1)} ${p.y.toFixed(1)}`)
    .join(' ');
}

function formatMs(ms: number): string {
  const totalSec = Math.max(0, Math.floor(ms / 1000));
  const m = Math.floor(totalSec / 60);
  const s = totalSec % 60;
  return `${m}:${String(s).padStart(2, '0')}`;
}

function formatVersionLabel(branchId: string): string {
  if (branchId === 'main') return t('sheet.original');
  const match = /^remix-(\d+)$/i.exec(branchId);
  if (match) return t('sheet.remixN', { n: match[1]! });
  return branchId;
}

function formatFieldCaption(expr?: string): string {
  const clean = (expr ?? '').trim();
  if (!clean || clean.length > 72) return '';
  return clean;
}

/** Crisp, uniform 15px inline SVG icons (zero raw Unicode/bracket placeholders). */
function SheetIcon({ name }: { name: 'play' | 'pause' | 'prev' | 'next' | 'ink' | 'audio' | 'muted' | 'map' | 'teach' | 'expand' | 'collapse' | 'remix' | 'reset' }) {
  const common = {
    width: 15,
    height: 15,
    viewBox: '0 0 16 16',
    fill: 'none',
    stroke: 'currentColor',
    'stroke-width': 1.6,
    'stroke-linecap': 'round' as const,
    'stroke-linejoin': 'round' as const,
    'aria-hidden': true,
  };
  switch (name) {
    case 'play':
      return (
        <svg {...common} fill="currentColor" stroke="none">
          <path d="M4.5 3.2a.7.7 0 0 1 1.05-.6l7.2 4.8a.7.7 0 0 1 0 1.2l-7.2 4.8A.7.7 0 0 1 4.5 12.8V3.2Z" />
        </svg>
      );
    case 'pause':
      return (
        <svg {...common} fill="currentColor" stroke="none">
          <rect x="4" y="3" width="3" height="10" rx="0.8" />
          <rect x="9.5" y="3" width="3" height="10" rx="0.8" />
        </svg>
      );
    case 'prev':
      return (
        <svg {...common}>
          <path d="M10.5 3.5 6 8l4.5 4.5" />
          <path d="M4.5 4v8" />
        </svg>
      );
    case 'next':
      return (
        <svg {...common}>
          <path d="M5.5 3.5 10 8l-4.5 4.5" />
          <path d="M11.5 4v8" />
        </svg>
      );
    case 'ink':
      return (
        <svg {...common}>
          <path d="M11.8 2.6a1.5 1.5 0 0 1 2.1 2.1L6.4 12.2 3 13l.8-3.4 8-7Z" />
        </svg>
      );
    case 'audio':
      return (
        <svg {...common}>
          <path d="M2.5 6.3h2.6L8.5 3.5v9L5.1 9.7H2.5V6.3Z" />
          <path d="M11 5.6a3.4 3.4 0 0 1 0 4.8" />
          <path d="M12.8 4a5.6 5.6 0 0 1 0 8" />
        </svg>
      );
    case 'muted':
      return (
        <svg {...common}>
          <path d="M2.5 6.3h2.6L8.5 3.5v9L5.1 9.7H2.5V6.3Z" />
          <path d="m11 6 3 4" />
          <path d="m14 6-3 4" />
        </svg>
      );
    case 'map':
      return (
        <svg {...common}>
          <circle cx="4" cy="4.5" r="1.7" />
          <circle cx="12" cy="4.5" r="1.7" />
          <circle cx="8" cy="11.8" r="1.7" />
          <path d="M5.7 4.5h4.6M4.9 6l2.3 4.3M11.1 6l-2.3 4.3" />
        </svg>
      );
    case 'teach':
      return (
        <svg {...common}>
          <path d="M2.5 4.2A1.7 1.7 0 0 1 4.2 2.5h7.6a1.7 1.7 0 0 1 1.7 1.7v5.6a1.7 1.7 0 0 1-1.7 1.7H6.8L3.5 14v-2.5h-.3a.7.7 0 0 1-.7-.7V4.2Z" />
        </svg>
      );
    case 'expand':
      return (
        <svg {...common}>
          <path d="M9.5 2.5h4v4M13.5 2.5 9 7M6.5 13.5h-4v-4M2.5 13.5 7 9" />
        </svg>
      );
    case 'collapse':
      return (
        <svg {...common}>
          <path d="M13 6.5H9.5V3M9.5 6.5 13.5 2.5M3 9.5h3.5V13M6.5 9.5 2.5 13.5" />
        </svg>
      );
    case 'remix':
      return (
        <svg {...common}>
          <rect x="5.5" y="5.5" width="7.5" height="7.5" rx="1.6" />
          <path d="M10.5 5.5V4.2A1.7 1.7 0 0 0 8.8 2.5H4.2A1.7 1.7 0 0 0 2.5 4.2v4.6a1.7 1.7 0 0 0 1.7 1.7h1.3" />
        </svg>
      );
    case 'reset':
      return (
        <svg {...common}>
          <path d="M3 8a5 5 0 1 1 1.5 3.6" />
          <path d="M3 4.5V8h3.5" />
        </svg>
      );
  }
}

export function LivingSheet(props: LivingSheetProps) {
  const {
    sheetId,
    title = t('sheet.name'),
    liveOps = [],
    controlOps = [],
    fields = [],
    pinnedArtifacts = [],
    durationMs = 12000,
    maxBeat = 4,
    hasTimeline: explicitHasTimeline,
    initialBranchId = 'main',
    initialRev = 'rev:0',
    expanded: controlledExpanded,
    muted: initialMuted = false,
    islandLayout: externalLayout,
    audioClock: externalClock,
    pulseKind = null,
    onOpenKcMap,
    onTeachBack,
    onOpenPinnedArtifact,
    onClose,
    onToggleExpand,
    onControlChange,
    onAuthoringEvent,
    onForkBranch,
    onTimelineChange,
  } = props;

  const rootRef = useRef<HTMLDivElement | null>(null);
  const viewportRef = useRef<HTMLDivElement | null>(null);
  const stageRef = useRef<HTMLDivElement | null>(null);
  const controlsHostRef = useRef<HTMLDivElement | null>(null);
  const fieldCanvasRefs = useRef<Map<string, HTMLCanvasElement>>(new Map());
  const fieldRenderersRef = useRef<Map<string, FieldShaderRenderer>>(new Map());

  const islandLayout = useMemo(() => externalLayout ?? new IslandLayout(), [externalLayout]);
  const camera = useMemo(() => new LivingSheetCamera({ initial: { x: 0, y: 0, scale: 1 } }), []);
  const timelineFork = useMemo(
    () =>
      new TimelineForkController({
        durationMs,
        maxBeat,
        initialBranch: initialBranchId,
        initialRev,
      }),
    [durationMs, maxBeat, initialBranchId, initialRev],
  );
  const audioClock = useMemo(
    () => externalClock ?? new AudioMasterClock({ muted: initialMuted }),
    [externalClock, initialMuted],
  );
  const authoring = useMemo(() => new SheetAuthoringEngine(), []);
  const controlSurface = useMemo(() => new ControlSurface({ lock: t('sheet.lock'), prediction: t('sheet.prediction'), answer: t('sheet.answer') }), []);

  const [camTransform, setCamTransform] = useState<CameraTransform>(() => camera.transform);
  const [viewport, setViewport] = useState<{ width: number; height: number }>({
    width: 720,
    height: 600,
  });
  const [stageHeight, setStageHeight] = useState<number>(360);
  const [timelineState, setTimelineState] = useState<NarrationTimelineState>(() => timelineFork.timeline);
  const [dagState, setDagState] = useState<ForkDagState>(() => timelineFork.dag);
  const [internalExpanded, setInternalExpanded] = useState(Boolean(controlledExpanded));
  const [muted, setMuted] = useState(Boolean(initialMuted));
  const [motionPaused, setMotionPaused] = useState(() => prefersReducedMotion());
  const motionTimeRef = useRef<number>(0.75);
  const [inkMode, setInkMode] = useState(false);
  const [inkStrokes, setInkStrokes] = useState<InkStroke[]>([]);
  const [liveAnnouncement, setLiveAnnouncement] = useState('');
  const [lastVisualPulse, setLastVisualPulse] = useState<VisualPulseDescriptor | null>(null);

  const expanded = controlledExpanded !== undefined ? controlledExpanded : internalExpanded;
  const showTimeline = explicitHasTimeline !== undefined ? explicitHasTimeline : maxBeat > 1;
  const branchNames = Object.keys(dagState.branches);
  const showBranchSwitcher = branchNames.length > 1;
  const showBottomDock = showTimeline || showBranchSwitcher;
  const isCompactViewport = viewport.width < 520;
  const isWideViewport = viewport.width >= 760;
  const isHeroField = fields.length === 1 && liveOps.length === 0;
  const isCameraMoved =
    Math.abs(camTransform.x) > 4 ||
    Math.abs(camTransform.y) > 4 ||
    Math.abs(camTransform.scale - 1) > 0.02;

  // Responsive stage width adapts live to any window/split size with generous breathing room.
  const horizontalPad = isCompactViewport ? 18 : 32;
  const maxStageWidth = expanded ? 1140 : 880;
  const stageWidth = Math.max(260, Math.min(viewport.width - horizontalPad * 2, maxStageWidth));

  // Register this sheet stably on the spatial island atlas (never moves existing islands).
  useEffect(() => {
    const halfW = stageWidth / 2;
    const halfH = Math.max(200, stageHeight / 2);
    islandLayout.placeOrGet(sheetId, title, {
      minX: -halfW,
      minY: -halfH,
      maxX: halfW,
      maxY: halfH,
    });
  }, [islandLayout, sheetId, title, stageWidth, stageHeight]);

  // Live ResizeObserver on viewport and stage (rAF-scheduled to prevent WebKit ResizeObserver loops).
  useEffect(() => {
    const vpEl = viewportRef.current ?? rootRef.current;
    if (!vpEl) return;

    let rafId: number | null = null;
    const measureNow = () => {
      const rect = vpEl.getBoundingClientRect();
      if (rect.width > 0 && rect.height > 0) {
        setViewport((prev) =>
          Math.abs(prev.width - rect.width) > 0.5 || Math.abs(prev.height - rect.height) > 0.5
            ? { width: rect.width, height: rect.height }
            : prev,
        );
      }
    };
    const scheduleMeasure = () => {
      if (typeof requestAnimationFrame !== 'function') {
        measureNow();
        return;
      }
      if (rafId !== null) return;
      rafId = requestAnimationFrame(() => {
        rafId = null;
        measureNow();
      });
    };
    measureNow();

    let vpRo: ResizeObserver | null = null;
    if (typeof ResizeObserver !== 'undefined') {
      vpRo = new ResizeObserver(scheduleMeasure);
      vpRo.observe(vpEl);
    }
    window.addEventListener('resize', scheduleMeasure);

    return () => {
      if (rafId !== null && typeof cancelAnimationFrame === 'function') {
        cancelAnimationFrame(rafId);
      }
      vpRo?.disconnect();
      window.removeEventListener('resize', scheduleMeasure);
    };
  }, [expanded]);

  useEffect(() => {
    const stEl = stageRef.current;
    if (!stEl) return;
    let rafId: number | null = null;
    const measureNow = () => {
      const rect = stEl.getBoundingClientRect();
      if (rect.height > 0) {
        const nextH = rect.height / (camTransform.scale || 1);
        setStageHeight((prev) => (Math.abs(prev - nextH) > 1 ? nextH : prev));
      }
    };
    const scheduleMeasure = () => {
      if (typeof requestAnimationFrame !== 'function') {
        measureNow();
        return;
      }
      if (rafId !== null) return;
      rafId = requestAnimationFrame(() => {
        rafId = null;
        measureNow();
      });
    };
    measureNow();
    if (typeof ResizeObserver === 'undefined') return;
    const ro = new ResizeObserver(scheduleMeasure);
    ro.observe(stEl);
    return () => {
      if (rafId !== null && typeof cancelAnimationFrame === 'function') {
        cancelAnimationFrame(rafId);
      }
      ro.disconnect();
    };
  }, [liveOps, fields, controlOps, pinnedArtifacts, stageWidth, camTransform.scale]);

  // Sync mute state with AudioMasterClock and listen for visual equivalence pulses.
  useEffect(() => {
    audioClock.setMuted(muted);
  }, [audioClock, muted]);

  useEffect(() => {
    const unsub = audioClock.onVisualPulse((pulse) => {
      setLastVisualPulse(pulse);
      if (pulse.muted && pulse.label) {
        setLiveAnnouncement(pulse.label);
      }
    });
    return unsub;
  }, [audioClock]);

  // Wire authoring events to parent callback.
  useEffect(() => {
    if (!onAuthoringEvent) return;
    return authoring.onEvent(onAuthoringEvent);
  }, [authoring, onAuthoringEvent]);

  // Wire ControlSurface changes to live shaders, authoring engine, and parent callback.
  useEffect(() => {
    return controlSurface.onChange((ev) => {
      if (typeof ev.value === 'number') {
        const currentTimeSec = showTimeline
          ? timelineFork.timeline.timelineMs / 1000 + 0.75
          : motionTimeRef.current;
        for (const renderer of fieldRenderersRef.current.values()) {
          if (renderer.onHandleChange(ev.controlId, ev.value) || renderer.onHandleChange(ev.param, ev.value)) {
            renderer.renderFrame(currentTimeSec);
          }
        }
      }
      if (ev.betReveal) {
        authoring.recordBetResolve({
          betId: ev.betReveal.betId,
          controlId: ev.controlId,
          learnerValue: ev.betReveal.learnerValue,
          truthValue: ev.betReveal.truthValue,
          modality: ev.modality,
        });
        setLiveAnnouncement(
          t('sheet.revealed', { guess: ev.betReveal.learnerValue, truth: ev.betReveal.truthValue }),
        );
      }
      onControlChange?.(ev);
    });
  }, [controlSurface, authoring, timelineFork, showTimeline, onControlChange]);

  // Apply incoming controlOps safely via ControlSurface and mount DOM widgets (zero innerHTML).
  useEffect(() => {
    const host = controlsHostRef.current;
    if (!host) return;
    while (host.firstChild) {
      host.removeChild(host.firstChild);
    }
    const mountedIds = new Set<string>();
    for (const op of controlOps) {
      controlSurface.applyOp(op);
      if (op.op === 'control' && !mountedIds.has(op.spec.id)) {
        mountedIds.add(op.spec.id);
        host.appendChild(controlSurface.mountControl(op.spec.id));
      }
    }
  }, [controlOps, controlSurface]);

  // 1. Field renderer lifecycle: stays alive across pause/resume so slider-bound params & time NEVER reset!
  useEffect(() => {
    let cancelled = false;
    const active = new Map<string, FieldShaderRenderer>();
    const initialSec = showTimeline ? timelineFork.timeline.timelineMs / 1000 + 0.75 : motionTimeRef.current;

    for (const spec of fields) {
      const canvas = fieldCanvasRefs.current.get(spec.id);
      if (!canvas) continue;
      const renderer = new FieldShaderRenderer(canvas, spec);
      active.set(spec.id, renderer);
      void renderer.init().then(() => {
        if (!cancelled) {
          renderer.renderFrame(initialSec);
        }
      });
    }
    fieldRenderersRef.current = active;

    return () => {
      cancelled = true;
      for (const r of active.values()) r.destroy();
      fieldRenderersRef.current.clear();
    };
  }, [fields, timelineFork, showTimeline]);

  // 2. Animation loop: decoupled from renderer lifecycle so pause freezes in-place, and on narrated
  //    sheets (`showTimeline`), the timeline strictly drives `t` (scrubbing when paused sticks!).
  useEffect(() => {
    const shouldAnimate = showTimeline ? timelineState.playing : !motionPaused;
    if (!shouldAnimate || fields.length === 0 || typeof requestAnimationFrame !== 'function') {
      return;
    }

    let cancelled = false;
    let rafId: number | null = null;
    const startWallMs = typeof performance !== 'undefined' ? performance.now() : Date.now();
    const baseSec = showTimeline
      ? timelineFork.timeline.timelineMs / 1000 + 0.75
      : motionTimeRef.current;
    let lastDrawMs = 0;

    const tick = (nowMs: number) => {
      if (cancelled) return;
      if (nowMs - lastDrawMs >= 33) {
        lastDrawMs = nowMs;
        const nextSec = baseSec + (nowMs - startWallMs) / 1000;
        if (!showTimeline) {
          motionTimeRef.current = nextSec;
        }
        for (const r of fieldRenderersRef.current.values()) {
          r.renderFrame(nextSec);
        }
      }
      rafId = requestAnimationFrame(tick);
    };
    rafId = requestAnimationFrame(tick);

    return () => {
      cancelled = true;
      if (rafId !== null && typeof cancelAnimationFrame === 'function') {
        cancelAnimationFrame(rafId);
      }
    };
  }, [fields, showTimeline, motionPaused, timelineState.playing, timelineFork]);

  const setExpandedState = useCallback(
    (next: boolean) => {
      if (controlledExpanded === undefined) {
        setInternalExpanded(next);
      }
      onToggleExpand?.(next);
      setLiveAnnouncement(next ? t('stage.focus') : title);
    },
    [controlledExpanded, onToggleExpand, title],
  );

  const handlePlayPause = useCallback(() => {
    if (!showTimeline && fields.length > 0) {
      setMotionPaused((paused) => {
        const nextPaused = !paused;
        setLiveAnnouncement(t(nextPaused ? 'stage.deckPause' : 'stage.deckPlay'));
        return nextPaused;
      });
      return;
    }
    const nowPlaying = timelineFork.togglePlay();
    const next = timelineFork.timeline;
    setTimelineState(next);
    if (nowPlaying) audioClock.start(next.timelineMs);
    else audioClock.pause();
    onTimelineChange?.(next);
    setLiveAnnouncement(t(nowPlaying ? 'stage.deckPlay' : 'stage.deckPause'));
  }, [showTimeline, fields.length, timelineFork, audioClock, onTimelineChange]);

  const handleBeatStep = useCallback(
    (delta: -1 | 1) => {
      const next = timelineFork.stepBeat(delta);
      setTimelineState(next);
      onTimelineChange?.(next);
      setLiveAnnouncement(t('sheet.step', { n: next.beat, total: next.maxBeat }));
    },
    [timelineFork, onTimelineChange],
  );

  const handleTimelineScrub = useCallback(
    (ms: number) => {
      // Strictly updates narration timelineMs — NEVER mutates fork DAG (branchId/parentRev)!
      const next = timelineFork.scrubTimeline(ms);
      setTimelineState(next);
      audioClock.seek(next.timelineMs);
      for (const r of fieldRenderersRef.current.values()) {
        r.renderFrame(next.timelineMs / 1000 + 0.75);
      }
      onTimelineChange?.(next);
    },
    [timelineFork, audioClock, onTimelineChange],
  );

  const handleForkBranch = useCallback(() => {
    const count = Object.keys(timelineFork.dag.branches).length;
    const nextBranch = `remix-${count}`;
    const fromRev = timelineFork.dag.headRev;
    // Strictly updates fork DAG — NEVER mutates narration timelineMs!
    const nextDag = timelineFork.forkBranch(nextBranch, fromRev);
    setDagState(nextDag);
    authoring.recordRemixFork({ branchId: nextBranch, parentRev: fromRev });
    onForkBranch?.(nextDag);
    setLiveAnnouncement(t('sheet.showing', { name: formatVersionLabel(nextBranch) }));
  }, [timelineFork, authoring, onForkBranch]);

  const handleSwitchBranch = useCallback(
    (branchId: string) => {
      const nextDag = timelineFork.switchBranch(branchId);
      setDagState(nextDag);
      onForkBranch?.(nextDag);
      setLiveAnnouncement(t('sheet.showing', { name: formatVersionLabel(branchId) }));
    },
    [timelineFork, onForkBranch],
  );

  const handleResetView = useCallback(() => {
    camera.setTransform({ x: 0, y: 0, scale: 1 }, true);
    setLiveAnnouncement(t('sheet.center'));
  }, [camera]);

  const handleOpenKcMap = useCallback(() => {
    const bounds = islandLayout.allBounds();
    if (bounds) {
      camera.fitBounds(bounds, 48, viewport, true);
    }
    onOpenKcMap?.(bounds);
    setLiveAnnouncement(t('sheet.map'));
  }, [islandLayout, camera, viewport, onOpenKcMap]);

  // Attach infinite camera listeners (wheel/pinch/drag/dblclick/keyboard) to root element.
  useEffect(() => {
    const el = rootRef.current;
    if (!el) return;

    const unsubCam = camera.subscribe((next) => setCamTransform(next));
    const detach = camera.attach(
      el,
      () => {
        const vpEl = viewportRef.current ?? el;
        const rect = vpEl.getBoundingClientRect();
        return rect.width > 0 && rect.height > 0 ? { width: rect.width, height: rect.height } : viewport;
      },
      {
        onPlayPause: handlePlayPause,
        onBeatStep: handleBeatStep,
        onExitFocus: () => setExpandedState(false),
        onToggleExpand: () => setExpandedState(!expanded),
        getFitBounds: () => ({
          minX: -stageWidth / 2,
          minY: -Math.max(180, stageHeight / 2),
          maxX: stageWidth / 2,
          maxY: Math.max(180, stageHeight / 2),
        }),
      },
    );

    return () => {
      unsubCam();
      detach();
    };
  }, [camera, expanded, handleBeatStep, handlePlayPause, setExpandedState, viewport, stageWidth, stageHeight]);

  // Freehand ink pointer capture when ink mode is enabled.
  const handleViewportPointerDown = useCallback(
    (ev: PointerEvent) => {
      if (!inkMode || !viewportRef.current) return;
      ev.stopPropagation();
      const rect = viewportRef.current.getBoundingClientRect();
      const worldPt = camera.screenToWorld(
        { x: ev.clientX - rect.left, y: ev.clientY - rect.top },
        viewport,
      );
      authoring.beginInkStroke({
        x: worldPt.x,
        y: worldPt.y,
        pressure: ev.pressure || 0.5,
      });
    },
    [inkMode, camera, viewport, authoring],
  );

  const handleViewportPointerMove = useCallback(
    (ev: PointerEvent) => {
      if (!inkMode || !viewportRef.current) return;
      if (ev.buttons === 0) return;
      ev.stopPropagation();
      const rect = viewportRef.current.getBoundingClientRect();
      const worldPt = camera.screenToWorld(
        { x: ev.clientX - rect.left, y: ev.clientY - rect.top },
        viewport,
      );
      authoring.appendInkPoint(worldPt.x, worldPt.y, ev.pressure || 0.5);
    },
    [inkMode, camera, viewport, authoring],
  );

  const handleViewportPointerUp = useCallback(() => {
    if (!inkMode) return;
    const finalized = authoring.endInkStroke();
    if (finalized) {
      setInkStrokes(authoring.strokes);
    }
  }, [inkMode, authoring]);

  // World-space placement: horizontally centered around world x=0, vertically optically centered
  // when shorter than the viewport or anchored below its top edge when taller.
  const topSafePx = 24;
  const bottomSafePx = showBottomDock ? 96 : 28;
  const usableHeight = Math.max(200, viewport.height - topSafePx - bottomSafePx);
  const stageOverflows = stageHeight > usableHeight;
  const stageTopWorld = !stageOverflows
    ? -viewport.height / 2 + topSafePx + (usableHeight - stageHeight) / 2
    : -viewport.height / 2 + topSafePx;

  const worldStyle = {
    transform: cameraToCssTransform(camTransform, viewport),
  };

  const stageStyle = {
    width: `${Math.round(stageWidth)}px`,
    top: `${Math.round(stageTopWorld)}px`,
  };

  const isPlayingVisual = showTimeline ? timelineState.playing : !motionPaused;

  return (
    <section
      ref={rootRef}
      class="living-sheet"
      role="region"
      aria-label={title}
      tabIndex={0}
      data-sheet-id={sheetId}
      data-expanded={String(expanded)}
      data-branch-id={dagState.branchId}
      data-timeline-ms={String(Math.round(timelineState.timelineMs))}
      data-pulse-kind={pulseKind ?? undefined}
      data-compact={String(isCompactViewport)}
    >
      <header class="stage-head ls-head">
        <div class="crumbs">
          <h2 class="ls-sheet-title" dir="auto" title={title}>
            {title}
          </h2>
        </div>
        <div class="stage-actions" role="toolbar" aria-label={t('sheet.tools')}>
          {isCameraMoved && (
            <button
              type="button"
              class="icon-button"
              data-action="reset-view"
              aria-label={t('sheet.center')}
              title={t('sheet.center')}
              onClick={handleResetView}
            >
              <SheetIcon name="reset" />
            </button>
          )}
          <button
            type="button"
            class="icon-button"
            data-action="open-kc-map"
            aria-label={t('sheet.map')}
            title={t('sheet.map')}
            onClick={handleOpenKcMap}
          >
            <SheetIcon name="map" />
          </button>
          {onTeachBack && (
            <button
              type="button"
              class="icon-button"
              data-action="teach-back"
              aria-label={t('teachBack.action')}
              title={t('teachBack.action')}
              onClick={() => onTeachBack(sheetId)}
            >
              <SheetIcon name="teach" />
            </button>
          )}
          <button
            type="button"
            class="icon-button"
            data-action="toggle-ink"
            aria-label={t(inkMode ? 'sheet.sketchStop' : 'sheet.sketch')}
            title={t(inkMode ? 'sheet.sketchStop' : 'sheet.sketch')}
            aria-pressed={inkMode}
            onClick={() => setInkMode((v) => !v)}
          >
            <SheetIcon name="ink" />
          </button>
          <button
            type="button"
            class="icon-button"
            data-action="toggle-mute"
            aria-label={t(muted ? 'sheet.unmute' : 'sheet.mute')}
            title={t(muted ? 'sheet.unmute' : 'sheet.mute')}
            aria-pressed={muted}
            onClick={() => setMuted((m) => !m)}
          >
            <SheetIcon name={muted ? 'muted' : 'audio'} />
          </button>
          <button
            type="button"
            class="icon-button"
            data-action="fork-branch"
            aria-label={t('sheet.remix')}
            title={t('sheet.remix')}
            onClick={handleForkBranch}
          >
            <SheetIcon name="remix" />
          </button>
          <button
            type="button"
            class="icon-button"
            data-action="toggle-expand"
            aria-label={t(expanded ? 'stage.leaveFocus' : 'stage.focus')}
            title={t(expanded ? 'stage.leaveFocus' : 'stage.focus')}
            aria-pressed={expanded}
            onClick={() => setExpandedState(!expanded)}
          >
            <SheetIcon name={expanded ? 'collapse' : 'expand'} />
          </button>
          {onClose && <IconButton icon="close" class="ls-close" label={t('stage.close')} onClick={onClose} />}
        </div>
      </header>

      {/* Muted visual-equivalence pulse strip */}
      {muted && lastVisualPulse && (
        <div class="ls-muted-pulse" data-role="muted-visual-pulse">
          <span class="ls-muted-pulse-dot" aria-hidden="true" />
          <span>{lastVisualPulse.label ?? lastVisualPulse.kind}</span>
        </div>
      )}

      {/* Full-bleed responsive infinite spatial canvas */}
      <div
        ref={viewportRef}
        class={`ls-viewport${showBottomDock && stageOverflows ? ' has-bottom-fade' : ''}`}
        data-role="sheet-viewport"
        data-ink-active={String(inkMode)}
        onPointerDown={handleViewportPointerDown}
        onPointerMove={handleViewportPointerMove}
        onPointerUp={handleViewportPointerUp}
      >
        <div class="ls-world" data-role="sheet-world" style={worldStyle}>
          {/* Centered, responsive, borderless Living Sheet stage */}
          <div
            ref={stageRef}
            class={`ls-sheet-stage${isWideViewport ? ' is-wide' : ''}${isHeroField ? ' is-hero' : ''}${showBottomDock && stageOverflows ? ' has-dock-clearance' : ''}`}
            data-role="live-ops-layer"
            style={stageStyle}
          >
            {/* Editorial live visuals: math, flowcharts, graphics, notes — NO stacked card chrome */}
            {liveOps.length > 0 && (
              <div class={`ls-visual-flow${liveOps.length >= 2 && isWideViewport ? ' is-multi' : ''}`}>
                {liveOps.map((item) => {
                  const isWideFigure =
                    item.svgKind === 'diagram' ||
                    item.svgKind === 'plot' ||
                    (item.width !== undefined && item.width >= 360) ||
                    liveOps.length === 1;
                  return (
                    <figure
                      key={item.id}
                      class={`ls-op-item${isWideFigure ? ' is-wide' : ''}${item.svgKind ? ` is-${item.svgKind}` : ''}`}
                      data-op-id={item.id}
                      data-truth-class={item.truthClass ?? 'class_b'}
                    >
                      {item.label && <figcaption class="ls-op-label">{item.label}</figcaption>}
                      {item.svgDataUri && (
                        <div class={`ls-svg-frame${item.svgKind ? ` is-${item.svgKind}` : ''}`}>
                          <img
                            class="ls-op-svg"
                            data-svg-kind={item.svgKind ?? 'svg'}
                            src={item.svgDataUri}
                            alt={item.altLabel || item.label || t('sheet.figure')}
                            width={item.width}
                            height={item.height}
                          />
                        </div>
                      )}
                      {item.body && <p class="ls-op-body">{item.body}</p>}
                    </figure>
                  );
                })}
              </div>
            )}

            {/* Live animated shader / scalar-field figures (zero black screens, zero raw IDs) */}
            {fields.map((field, fieldIndex) => {
              const caption = formatFieldCaption(field.expr);
              return (
                <figure
                  key={field.id}
                  class={`ls-field-figure${isHeroField ? ' is-hero' : ''}`}
                  data-field-id={field.id}
                >
                  <div class="ls-field-canvas-wrap">
                    <canvas
                      class="ls-field-canvas"
                      width={isHeroField ? 480 : 416}
                      height={isHeroField ? 270 : 234}
                      ref={(el) => {
                        if (el) fieldCanvasRefs.current.set(field.id, el);
                        else fieldCanvasRefs.current.delete(field.id);
                      }}
                    />
                    {!showTimeline && fieldIndex === 0 && (
                      <button
                        type="button"
                        class="ls-field-motion-btn"
                        data-action="play-pause"
                        aria-label={t(isPlayingVisual ? 'stage.deckPause' : 'stage.deckPlay')}
                        title={t(isPlayingVisual ? 'stage.deckPause' : 'stage.deckPlay')}
                        onClick={handlePlayPause}
                      >
                        <SheetIcon name={isPlayingVisual ? 'pause' : 'play'} />
                      </button>
                    )}
                  </div>
                  {caption && <figcaption class="ls-field-caption">{caption}</figcaption>}
                </figure>
              );
            })}

            {/* Distinct Interactive Controls mounted via ControlSurface (zero innerHTML) */}
            <div
              ref={controlsHostRef}
              class="ls-controls-layer"
              data-role="controls-layer"
              hidden={controlOps.length === 0}
            />

            {/* Pinned Read-Only Legacy Study Kit Artifacts (cleanly integrated, never hiding live ops) */}
            {pinnedArtifacts.length > 0 && (
              <div class="ls-pinned-strip">
                {pinnedArtifacts.map((artifact) => (
                  <aside
                    key={artifact.id}
                    class="ls-pinned-artifact"
                    aria-label={t('sheet.pinned', { title: artifact.title })}
                    data-artifact-id={artifact.id}
                    data-artifact-kind={artifact.kind}
                    data-readonly="true"
                  >
                    <div class="ls-pinned-header">
                      <span class="ls-pinned-badge">{t('sheet.readOnly')} · {artifact.kind === 'note' ? kindLabel('notebook') : kindLabel(artifact.kind)}</span>
                      {artifact.sourceLabel && <span class="ls-pinned-badge">{artifact.sourceLabel}</span>}
                    </div>
                    <h4 class="ls-pinned-title">{artifact.title}</h4>
                    <p class="ls-pinned-summary">{artifact.summary}</p>
                    {onOpenPinnedArtifact && (
                      <button
                        type="button"
                        class="ls-pinned-open-btn"
                        data-action="open-pinned-artifact"
                        onClick={() => onOpenPinnedArtifact(artifact)}
                      >
                        {t('sheet.openFull')}
                      </button>
                    )}
                  </aside>
                ))}
              </div>
            )}
          </div>

          {/* Freehand Learner Ink SVG overlay */}
          <svg class="ls-ink-svg" aria-hidden="true" data-role="ink-layer">
            {inkStrokes.map((stroke) => (
              <path
                key={stroke.strokeId}
                d={strokeToSvgPath(stroke)}
                fill="none"
                stroke={stroke.colorToken}
                stroke-width={stroke.baseWidth}
                stroke-linecap="round"
                stroke-linejoin="round"
              />
            ))}
          </svg>
        </div>
      </div>

      {/* Bottom Floating Dock: calm, single-line, icon-driven transport (zero git jargon!) */}
      {showBottomDock && (
        <footer class="ls-bottom-dock">
          {showTimeline && (
            <div class="ls-timeline-bar" data-section="narration-timeline">
              <button
                type="button"
                class="ls-transport-btn ls-transport-primary"
                data-action="play-pause"
                aria-label={t(isPlayingVisual ? 'stage.deckPause' : 'stage.deckPlay')}
                title={t(isPlayingVisual ? 'stage.deckPause' : 'stage.deckPlay')}
                onClick={handlePlayPause}
              >
                <SheetIcon name={isPlayingVisual ? 'pause' : 'play'} />
              </button>

              <button
                type="button"
                class="ls-transport-btn"
                data-action="beat-prev"
                aria-label={t('sheet.prev')}
                title={t('sheet.prev')}
                onClick={() => handleBeatStep(-1)}
              >
                <SheetIcon name="prev" />
              </button>

              <input
                type="range"
                class="ls-timeline-scrubber"
                aria-label={t('sheet.scrub')}
                min={0}
                max={Math.max(100, timelineState.durationMs)}
                step={100}
                value={Math.round(timelineState.timelineMs)}
                onInput={(ev) => handleTimelineScrub(Number((ev.currentTarget as HTMLInputElement).value))}
              />

              <button
                type="button"
                class="ls-transport-btn"
                data-action="beat-next"
                aria-label={t('sheet.next')}
                title={t('sheet.next')}
                onClick={() => handleBeatStep(1)}
              >
                <SheetIcon name="next" />
              </button>

              <span class="ls-timeline-meta" data-role="timeline-readout">
                {formatMs(timelineState.timelineMs)} · {timelineState.beat}/{timelineState.maxBeat}
              </span>
            </div>
          )}

          {/* Version switcher appears ONLY once the learner has actually created a remix copy */}
          {showBranchSwitcher && (
            <div class="ls-fork-bar" data-section="fork-dag">
              <select
                class="ls-fork-select"
                aria-label={t('sheet.version')}
                value={dagState.branchId}
                onChange={(ev) => handleSwitchBranch((ev.currentTarget as HTMLSelectElement).value)}
              >
                {branchNames.map((name) => (
                  <option key={name} value={name}>
                    {formatVersionLabel(name)}
                  </option>
                ))}
              </select>
            </div>
          )}
        </footer>
      )}

      {/* Accessible live region */}
      <div class="ls-live-region" role="status" aria-live="polite" aria-atomic="true">
        {liveAnnouncement}
      </div>
    </section>
  );
}
