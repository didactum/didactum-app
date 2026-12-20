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
import './living-sheet.css';

export interface LiveSheetOpItem {
  id: string;
  label: string;
  body?: string;
  svgDataUri?: string;
  width?: number;
  height?: number;
  truthClass?: 'class_a' | 'class_b';
  x?: number;
  y?: number;
}

export interface PinnedStudyKitArtifact {
  id: string;
  kind: 'quiz' | 'flashcards' | 'cheatsheet' | 'explainer' | 'note';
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
  /** Initial fork branch ID (default `'main'`). */
  initialBranchId?: string;
  /** Initial fork revision ID (default `'rev:0'`). */
  initialRev?: string;
  /** Controlled expanded/focus state (toggled via Cmd/Ctrl+Shift+F or Escape). */
  expanded?: boolean;
  /** Audio muted state (when true, every cue emits a visual pulse equivalent). */
  muted?: boolean;
  /** Transient semantic visual pulse kind from host `didactum:stage-pulse` events. */
  pulseKind?: string | null;
  /** Optional external IslandLayout for cross-sheet spatial persistence. */
  islandLayout?: IslandLayout;
  /** Optional external AudioMasterClock. */
  audioClock?: AudioMasterClock;
  /** Callbacks */
  onOpenKcMap?: (bounds: BoundingBox | null) => void;
  onTeachBack?: (sheetId: string) => void;
  onToggleExpand?: (expanded: boolean) => void;
  onControlChange?: (ev: ControlChangeEvent) => void;
  onAuthoringEvent?: (ev: SheetAuthoringEvent) => void;
  onForkBranch?: (dag: ForkDagState) => void;
  onTimelineChange?: (timeline: NarrationTimelineState) => void;
  /** Optional non-destructive toggle to inspect the full legacy Study Kit artifact. */
  onOpenPinnedArtifact?: (artifact: PinnedStudyKitArtifact) => void;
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

export function LivingSheet(props: LivingSheetProps) {
  const {
    sheetId,
    title = 'Living Sheet',
    liveOps = [],
    controlOps = [],
    fields = [],
    pinnedArtifacts = [],
    durationMs = 12000,
    maxBeat = 4,
    initialBranchId = 'main',
    initialRev = 'rev:0',
    expanded: controlledExpanded,
    muted: initialMuted = false,
    pulseKind = null,
    islandLayout: externalLayout,
    audioClock: externalClock,
    onOpenKcMap,
    onTeachBack,
    onToggleExpand,
    onControlChange,
    onAuthoringEvent,
    onForkBranch,
    onTimelineChange,
    onOpenPinnedArtifact,
  } = props;

  const rootRef = useRef<HTMLDivElement | null>(null);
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
  const controlSurface = useMemo(() => new ControlSurface(), []);

  const [camTransform, setCamTransform] = useState<CameraTransform>(() => camera.transform);
  const [viewport, setViewport] = useState<{ width: number; height: number }>({
    width: 960,
    height: 600,
  });
  const [timelineState, setTimelineState] = useState<NarrationTimelineState>(() => timelineFork.timeline);
  const [dagState, setDagState] = useState<ForkDagState>(() => timelineFork.dag);
  const [internalExpanded, setInternalExpanded] = useState(Boolean(controlledExpanded));
  const [muted, setMuted] = useState(Boolean(initialMuted));
  const [inkMode, setInkMode] = useState(false);
  const [inkStrokes, setInkStrokes] = useState<InkStroke[]>([]);
  const [liveAnnouncement, setLiveAnnouncement] = useState('');
  const [lastVisualPulse, setLastVisualPulse] = useState<VisualPulseDescriptor | null>(null);

  const expanded = controlledExpanded !== undefined ? controlledExpanded : internalExpanded;

  // Register this sheet stably on the spatial island atlas (never moves existing islands).
  useEffect(() => {
    islandLayout.placeOrGet(sheetId, title, { minX: -360, minY: -240, maxX: 360, maxY: 240 });
  }, [islandLayout, sheetId, title]);

  // Sync mute state with AudioMasterClock and listen for visual equivalence pulses.
  useEffect(() => {
    audioClock.setMuted(muted);
  }, [audioClock, muted]);

  useEffect(() => {
    const unsub = audioClock.onVisualPulse((pulse) => {
      setLastVisualPulse(pulse);
      if (pulse.muted && pulse.label) {
        setLiveAnnouncement(`Visual cue: ${pulse.label}`);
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
        for (const renderer of fieldRenderersRef.current.values()) {
          if (renderer.onHandleChange(ev.controlId, ev.value) || renderer.onHandleChange(ev.param, ev.value)) {
            renderer.renderFrame(timelineFork.timeline.timelineMs / 1000);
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
          `Bet revealed on ${ev.controlId}: guess ${ev.betReveal.learnerValue}, truth ${ev.betReveal.truthValue}, gap ${ev.betReveal.gap}.`,
        );
      }
      onControlChange?.(ev);
    });
  }, [controlSurface, authoring, timelineFork, onControlChange]);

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

  // Initialize and render live shader fields (WebGPU -> WebGL2 -> deterministic 2D fallback).
  useEffect(() => {
    let cancelled = false;
    const active = new Map<string, FieldShaderRenderer>();

    for (const spec of fields) {
      const canvas = fieldCanvasRefs.current.get(spec.id);
      if (!canvas) continue;
      const renderer = new FieldShaderRenderer(canvas, spec);
      active.set(spec.id, renderer);
      void renderer.init().then(() => {
        if (!cancelled) {
          renderer.renderFrame(timelineFork.timeline.timelineMs / 1000);
        }
      });
    }
    fieldRenderersRef.current = active;

    return () => {
      cancelled = true;
      for (const r of active.values()) r.destroy();
      fieldRenderersRef.current.clear();
    };
  }, [fields, timelineFork]);

  const setExpandedState = useCallback(
    (next: boolean) => {
      if (controlledExpanded === undefined) {
        setInternalExpanded(next);
      }
      onToggleExpand?.(next);
      setLiveAnnouncement(next ? 'Expanded Living Sheet focus view.' : 'Exited Living Sheet focus view.');
    },
    [controlledExpanded, onToggleExpand],
  );

  const handlePlayPause = useCallback(() => {
    const nowPlaying = timelineFork.togglePlay();
    const next = timelineFork.timeline;
    setTimelineState(next);
    if (nowPlaying) audioClock.start(next.timelineMs);
    else audioClock.pause();
    onTimelineChange?.(next);
    setLiveAnnouncement(nowPlaying ? 'Narration playing.' : 'Narration paused.');
  }, [timelineFork, audioClock, onTimelineChange]);

  const handleBeatStep = useCallback(
    (delta: -1 | 1) => {
      const next = timelineFork.stepBeat(delta);
      setTimelineState(next);
      onTimelineChange?.(next);
      setLiveAnnouncement(`Beat ${next.beat} of ${next.maxBeat}.`);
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
        r.renderFrame(next.timelineMs / 1000);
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
    setLiveAnnouncement(`Forked branch ${nextBranch} from ${fromRev}.`);
  }, [timelineFork, authoring, onForkBranch]);

  const handleSwitchBranch = useCallback(
    (branchId: string) => {
      const nextDag = timelineFork.switchBranch(branchId);
      setDagState(nextDag);
      onForkBranch?.(nextDag);
      setLiveAnnouncement(`Switched to branch ${branchId}.`);
    },
    [timelineFork, onForkBranch],
  );

  const handleOpenKcMap = useCallback(() => {
    const bounds = islandLayout.allBounds();
    if (bounds) {
      camera.fitBounds(bounds, 64, viewport, true);
    }
    onOpenKcMap?.(bounds);
    setLiveAnnouncement('Opened KC Map overview.');
  }, [islandLayout, camera, viewport, onOpenKcMap]);

  // Attach infinite camera listeners (wheel/pinch/drag/dblclick/keyboard) to root element.
  useEffect(() => {
    const el = rootRef.current;
    if (!el) return;

    const measure = () => {
      const rect = el.getBoundingClientRect();
      if (rect.width > 0 && rect.height > 0) {
        setViewport({ width: rect.width, height: rect.height });
      }
    };
    measure();

    const unsubCam = camera.subscribe((t) => setCamTransform(t));
    const detach = camera.attach(
      el,
      () => {
        const rect = el.getBoundingClientRect();
        return rect.width > 0 && rect.height > 0 ? { width: rect.width, height: rect.height } : viewport;
      },
      {
        onPlayPause: handlePlayPause,
        onBeatStep: handleBeatStep,
        onExitFocus: () => setExpandedState(false),
        onToggleExpand: () => setExpandedState(!expanded),
        getFitBounds: () => islandLayout.allBounds() ?? { minX: -360, minY: -240, maxX: 360, maxY: 240 },
      },
    );

    return () => {
      unsubCam();
      detach();
    };
  }, [camera, expanded, handleBeatStep, handlePlayPause, islandLayout, setExpandedState, viewport]);

  // Freehand ink pointer capture when ink mode is enabled.
  const handleViewportPointerDown = useCallback(
    (ev: PointerEvent) => {
      if (!inkMode || !rootRef.current) return;
      ev.stopPropagation();
      const rect = rootRef.current.getBoundingClientRect();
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
      if (!inkMode || !rootRef.current) return;
      if (ev.buttons === 0) return;
      ev.stopPropagation();
      const rect = rootRef.current.getBoundingClientRect();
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

  const worldStyle = {
    transform: cameraToCssTransform(camTransform, viewport),
  };

  const branchNames = Object.keys(dagState.branches);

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
    >
      {/* Subtle whisper bar: zero settings gear, zero zoom strip, zero modal dialogs */}
      <header class="ls-whisper-bar">
        <div class="ls-sheet-identity">
          <span class="ls-sheet-title">{title}</span>
          <span class="ls-live-pill" data-role="live-indicator">
            Live
          </span>
        </div>

        <div class="ls-whisper-actions">
          <button
            type="button"
            class="ls-whisper-btn"
            data-action="open-kc-map"
            onClick={handleOpenKcMap}
          >
            Open KC Map
          </button>

          {onTeachBack && (
            <button
              type="button"
              class="ls-whisper-btn"
              data-action="teach-back"
              onClick={() => onTeachBack(sheetId)}
            >
              Teach back
            </button>
          )}

          <button
            type="button"
            class="ls-whisper-btn"
            data-action="toggle-ink"
            aria-pressed={inkMode}
            onClick={() => setInkMode((v) => !v)}
          >
            Ink
          </button>

          <button
            type="button"
            class="ls-whisper-btn"
            data-action="toggle-mute"
            aria-pressed={muted}
            onClick={() => setMuted((m) => !m)}
          >
            {muted ? 'Muted' : 'Audio'}
          </button>

          <button
            type="button"
            class="ls-whisper-btn"
            data-action="toggle-expand"
            aria-pressed={expanded}
            onClick={() => setExpandedState(!expanded)}
          >
            {expanded ? 'Exit Focus' : 'Expand'}
          </button>
        </div>
      </header>

      {/* Muted visual-equivalence pulse strip */}
      {muted && lastVisualPulse && (
        <div class="ls-muted-pulse" data-role="muted-visual-pulse">
          <span class="ls-muted-pulse-dot" aria-hidden="true" />
          <span>{lastVisualPulse.label ?? lastVisualPulse.kind}</span>
        </div>
      )}

      {/* Full-bleed infinite spatial canvas */}
      <div
        class="ls-viewport"
        data-role="sheet-viewport"
        onPointerDown={handleViewportPointerDown}
        onPointerMove={handleViewportPointerMove}
        onPointerUp={handleViewportPointerUp}
      >
        <div class="ls-world" data-role="sheet-world" style={worldStyle}>
          {/* Live Tutor / MCP Ops Layer — ALWAYS visible, never hidden by pinned Study Kits */}
          <div class="ls-ops-layer" data-role="live-ops-layer">
            {liveOps.map((item) => (
              <article
                key={item.id}
                class="ls-op-card"
                data-op-id={item.id}
                data-truth-class={item.truthClass ?? 'class_b'}
              >
                <h3 class="ls-op-label">{item.label}</h3>
                {item.svgDataUri && (
                  <img
                    class="ls-op-svg"
                    src={item.svgDataUri}
                    alt={item.label}
                    width={item.width}
                    height={item.height}
                  />
                )}
                {item.body && <p class="ls-op-body">{item.body}</p>}
              </article>
            ))}

            {/* Live Shader Fields (WebGPU -> WebGL2 -> 2D Contour) */}
            {fields.map((field) => (
              <div key={field.id} class="ls-field-card" data-field-id={field.id}>
                <div class="ls-field-head">
                  <span>{field.id}</span>
                  <span>{field.expr ?? 'shader field'}</span>
                </div>
                <canvas
                  class="ls-field-canvas"
                  width={320}
                  height={160}
                  ref={(el) => {
                    if (el) fieldCanvasRefs.current.set(field.id, el);
                    else fieldCanvasRefs.current.delete(field.id);
                  }}
                />
              </div>
            ))}

            {/* Distinct Interactive Controls mounted via ControlSurface (zero innerHTML) */}
            <div ref={controlsHostRef} class="ls-controls-layer" data-role="controls-layer" />
          </div>

          {/* Pinned Read-Only Legacy Study Kit Artifacts (coexist smoothly alongside live ops) */}
          {pinnedArtifacts.map((artifact, idx) => (
            <aside
              key={artifact.id}
              class="ls-pinned-artifact"
              aria-label={`Pinned ${artifact.kind}: ${artifact.title}`}
              data-artifact-id={artifact.id}
              data-artifact-kind={artifact.kind}
              data-readonly="true"
              style={{
                left: `${artifact.x ?? 420}px`,
                top: `${artifact.y ?? idx * 160}px`,
              }}
            >
              <div class="ls-pinned-header">
                <span class="ls-pinned-badge">Read-only · {artifact.kind}</span>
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
                  Open full lesson
                </button>
              )}
            </aside>
          ))}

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

      {/* Bottom Floating Dock: Narration Timeline Scrubber STRICTLY SEPARATED from Fork Branch Selector */}
      <footer class="ls-bottom-dock">
        <div class="ls-timeline-bar" data-section="narration-timeline">
          <button
            type="button"
            class="ls-whisper-btn"
            data-action="play-pause"
            aria-label={timelineState.playing ? 'Pause narration' : 'Play narration'}
            onClick={handlePlayPause}
          >
            {timelineState.playing ? 'Pause' : 'Play'}
          </button>

          <button
            type="button"
            class="ls-whisper-btn"
            data-action="beat-prev"
            aria-label="Previous beat"
            onClick={() => handleBeatStep(-1)}
          >
            [
          </button>

          <input
            type="range"
            class="ls-timeline-scrubber"
            aria-label="Narration timeline"
            min={0}
            max={Math.max(100, timelineState.durationMs)}
            step={100}
            value={Math.round(timelineState.timelineMs)}
            onInput={(ev) => handleTimelineScrub(Number((ev.currentTarget as HTMLInputElement).value))}
          />

          <button
            type="button"
            class="ls-whisper-btn"
            data-action="beat-next"
            aria-label="Next beat"
            onClick={() => handleBeatStep(1)}
          >
            ]
          </button>

          <span class="ls-timeline-meta" data-role="timeline-readout">
            {formatMs(timelineState.timelineMs)} · Beat {timelineState.beat}/{timelineState.maxBeat}
          </span>
        </div>

        <div class="ls-fork-bar" data-section="fork-dag">
          <select
            class="ls-fork-select"
            aria-label="Fork branch"
            value={dagState.branchId}
            onChange={(ev) => handleSwitchBranch((ev.currentTarget as HTMLSelectElement).value)}
          >
            {branchNames.map((name) => (
              <option key={name} value={name}>
                {name}
              </option>
            ))}
          </select>

          <span class="ls-fork-rev" data-role="fork-rev">
            {dagState.parentRev ? `from ${dagState.parentRev}` : dagState.headRev}
          </span>

          <button
            type="button"
            class="ls-whisper-btn"
            data-action="fork-branch"
            onClick={handleForkBranch}
          >
            Fork
          </button>
        </div>
      </footer>

      {/* Accessible live region */}
      <div class="ls-live-region" role="status" aria-live="polite" aria-atomic="true">
        {liveAnnouncement}
      </div>
    </section>
  );
}
