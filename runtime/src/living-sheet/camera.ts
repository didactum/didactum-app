/**
 * Living Sheet Infinite Camera, Stable Spatial Island Layout, and Separated
 * Narration Timeline vs Fork DAG state.
 *
 * Strictly zero DOM string injection (`innerHTML`/`outerHTML`) and zero `eval`.
 */

export interface Vec2 {
  x: number;
  y: number;
}

export interface BoundingBox {
  minX: number;
  minY: number;
  maxX: number;
  maxY: number;
}

export interface ViewportSize {
  width: number;
  height: number;
}

export interface CameraTransform {
  /** World-space X at viewport center. */
  x: number;
  /** World-space Y at viewport center. */
  y: number;
  /** Uniform zoom scale (> 0). */
  scale: number;
}

export interface IslandCoord {
  x: number;
  y: number;
  scale: number;
}

export interface IslandRecord {
  sheetId: string;
  coord: IslandCoord;
  title?: string;
  bounds?: BoundingBox;
  pinned: boolean;
  createdRev: number;
  updatedRev: number;
}

/**
 * Narration / simulation playback timeline state.
 * Strictly orthogonal to branching fork DAG (`ForkDagState`).
 */
export interface NarrationTimelineState {
  timelineMs: number;
  durationMs: number;
  beat: number;
  maxBeat: number;
  playing: boolean;
  playbackRate: number;
}

export interface ForkBranchHead {
  branchId: string;
  headRev: string;
  parentRev: string | null;
  parentBranchId: string | null;
  createdAtMs: number;
}

/**
 * History / remix fork DAG state.
 * Never conflated with `NarrationTimelineState.timelineMs`.
 */
export interface ForkDagState {
  branchId: string;
  parentRev: string | null;
  headRev: string;
  branches: Record<string, ForkBranchHead>;
}

export interface CameraOptions {
  initial?: Partial<CameraTransform>;
  minScale?: number;
  maxScale?: number;
  /** Damping half-life in ms when reduced motion is off. Default 120ms. */
  dampingMs?: number;
  /** Explicit reduced-motion override; falls back to `prefers-reduced-motion`. */
  reducedMotion?: boolean;
  /** Pan step in screen pixels for Arrow keys. Default 64. */
  keyboardPanStepPx?: number;
  /** Zoom multiplier per `+`/`-` keypress. Default 1.2. */
  keyboardZoomFactor?: number;
  onChange?: (transform: CameraTransform) => void;
}

export interface CameraKeyCallbacks {
  onPlayPause?: () => void;
  onBeatStep?: (delta: -1 | 1) => void;
  onExitFocus?: () => void;
  onToggleExpand?: () => void;
  onFit?: () => BoundingBox | null | undefined;
}

export const DEFAULT_ISLAND_SPACING = 1200;
const GOLDEN_ANGLE = 2.399963229728653;

function clamp(v: number, min: number, max: number): number {
  return Math.max(min, Math.min(max, v));
}

function isFinitePositive(v: number): boolean {
  return Number.isFinite(v) && v > 0;
}

export function prefersReducedMotion(): boolean {
  if (typeof window === 'undefined' || typeof window.matchMedia !== 'function') {
    return false;
  }
  try {
    return window.matchMedia('(prefers-reduced-motion: reduce)').matches;
  } catch {
    return false;
  }
}

/**
 * Pure world-to-screen projection.
 */
export function worldToScreen(
  world: Vec2,
  camera: CameraTransform,
  viewport: ViewportSize,
): Vec2 {
  return {
    x: (world.x - camera.x) * camera.scale + viewport.width * 0.5,
    y: (world.y - camera.y) * camera.scale + viewport.height * 0.5,
  };
}

/**
 * Pure screen-to-world inverse projection.
 */
export function screenToWorld(
  screen: Vec2,
  camera: CameraTransform,
  viewport: ViewportSize,
): Vec2 {
  const safeScale = isFinitePositive(camera.scale) ? camera.scale : 1;
  return {
    x: (screen.x - viewport.width * 0.5) / safeScale + camera.x,
    y: (screen.y - viewport.height * 0.5) / safeScale + camera.y,
  };
}

/**
 * Formats a CSS `transform` matrix string placing world origin relative to viewport.
 */
export function cameraToCssTransform(
  camera: CameraTransform,
  viewport: ViewportSize,
): string {
  const tx = viewport.width * 0.5 - camera.x * camera.scale;
  const ty = viewport.height * 0.5 - camera.y * camera.scale;
  return `translate(${tx.toFixed(2)}px, ${ty.toFixed(2)}px) scale(${camera.scale.toFixed(4)})`;
}

/**
 * Stable per-Sheet spatial island layout (mirrors `crates/sheet-log/src/space.rs`).
 * Auto-places new sheets on a deterministic golden-angle spiral and NEVER moves
 * previously placed islands when new sheets are added or others are archived.
 */
export class IslandLayout {
  private readonly _spacing: number;
  private _nextRev = 0;
  private readonly _islands = new Map<string, IslandRecord>();

  constructor(spacing = DEFAULT_ISLAND_SPACING) {
    this._spacing = isFinitePositive(spacing) ? spacing : DEFAULT_ISLAND_SPACING;
  }

  get spacing(): number {
    return this._spacing;
  }

  get size(): number {
    return this._islands.size;
  }

  get(sheetId: string): IslandRecord | undefined {
    const rec = this._islands.get(sheetId);
    return rec ? { ...rec, coord: { ...rec.coord } } : undefined;
  }

  list(): IslandRecord[] {
    return [...this._islands.values()]
      .sort((a, b) => a.sheetId.localeCompare(b.sheetId))
      .map((rec) => ({ ...rec, coord: { ...rec.coord } }));
  }

  /**
   * Returns the exact existing coordinate for `sheetId`, or deterministically allocates
   * the first collision-free slot without ever shifting previously placed islands.
   */
  placeOrGet(sheetId: string, title?: string, bounds?: BoundingBox): IslandCoord {
    const existing = this._islands.get(sheetId);
    if (existing) {
      if (title !== undefined && existing.title !== title) {
        existing.title = title;
      }
      if (bounds !== undefined) {
        existing.bounds = { ...bounds };
      }
      return { ...existing.coord };
    }
    const coord = this._allocateSlot();
    this._nextRev += 1;
    this._islands.set(sheetId, {
      sheetId,
      coord,
      title,
      bounds: bounds ? { ...bounds } : undefined,
      pinned: false,
      createdRev: this._nextRev,
      updatedRev: this._nextRev,
    });
    return { ...coord };
  }

  /**
   * Explicitly moves and pins an existing sheet island to user-chosen coordinates.
   */
  moveIsland(sheetId: string, coord: IslandCoord): IslandRecord {
    if (!Number.isFinite(coord.x) || !Number.isFinite(coord.y) || !isFinitePositive(coord.scale)) {
      throw new Error(`Invalid island coordinate (${coord.x}, ${coord.y}, ${coord.scale})`);
    }
    const rec = this._islands.get(sheetId);
    if (!rec) {
      throw new Error(`Unknown sheet island "${sheetId}"`);
    }
    this._nextRev += 1;
    rec.coord = { x: coord.x, y: coord.y, scale: coord.scale };
    rec.pinned = true;
    rec.updatedRev = this._nextRev;
    return { ...rec, coord: { ...rec.coord } };
  }

  /**
   * Removes an island without shifting any remaining islands.
   */
  archiveIsland(sheetId: string): boolean {
    return this._islands.delete(sheetId);
  }

  /**
   * Computes a world-space bounding box framing all placed islands (for KC Map / zoom-out).
   */
  allBounds(islandHalfExtent = this._spacing * 0.35): BoundingBox | null {
    if (this._islands.size === 0) return null;
    let minX = Infinity;
    let minY = Infinity;
    let maxX = -Infinity;
    let maxY = -Infinity;
    for (const rec of this._islands.values()) {
      const b = rec.bounds;
      if (b) {
        minX = Math.min(minX, rec.coord.x + b.minX);
        minY = Math.min(minY, rec.coord.y + b.minY);
        maxX = Math.max(maxX, rec.coord.x + b.maxX);
        maxY = Math.max(maxY, rec.coord.y + b.maxY);
      } else {
        minX = Math.min(minX, rec.coord.x - islandHalfExtent);
        minY = Math.min(minY, rec.coord.y - islandHalfExtent);
        maxX = Math.max(maxX, rec.coord.x + islandHalfExtent);
        maxY = Math.max(maxY, rec.coord.y + islandHalfExtent);
      }
    }
    return { minX, minY, maxX, maxY };
  }

  toJSON(): { spacing: number; nextRev: number; islands: IslandRecord[] } {
    return {
      spacing: this._spacing,
      nextRev: this._nextRev,
      islands: this.list(),
    };
  }

  static fromJSON(raw: { spacing?: number; nextRev?: number; islands?: IslandRecord[] }): IslandLayout {
    const layout = new IslandLayout(raw.spacing ?? DEFAULT_ISLAND_SPACING);
    layout._nextRev = typeof raw.nextRev === 'number' && Number.isFinite(raw.nextRev) ? raw.nextRev : 0;
    for (const rec of raw.islands ?? []) {
      if (!rec || typeof rec.sheetId !== 'string') continue;
      if (!Number.isFinite(rec.coord?.x) || !Number.isFinite(rec.coord?.y) || !isFinitePositive(rec.coord?.scale)) {
        continue;
      }
      layout._islands.set(rec.sheetId, {
        sheetId: rec.sheetId,
        coord: { x: rec.coord.x, y: rec.coord.y, scale: rec.coord.scale },
        title: rec.title,
        bounds: rec.bounds ? { ...rec.bounds } : undefined,
        pinned: Boolean(rec.pinned),
        createdRev: rec.createdRev ?? 0,
        updatedRev: rec.updatedRev ?? 0,
      });
    }
    return layout;
  }

  private _allocateSlot(): IslandCoord {
    if (this._islands.size === 0) {
      return { x: 0, y: 0, scale: 1 };
    }
    const minDist = this._spacing * 0.92;
    for (let idx = 1; idx < 100_000; idx++) {
      const r = this._spacing * Math.sqrt(idx);
      const theta = idx * GOLDEN_ANGLE;
      const cx = Math.round(r * Math.cos(theta));
      const cy = Math.round(r * Math.sin(theta));
      let collides = false;
      for (const existing of this._islands.values()) {
        const dx = cx - existing.coord.x;
        const dy = cy - existing.coord.y;
        if (Math.hypot(dx, dy) < minDist) {
          collides = true;
          break;
        }
      }
      if (!collides) {
        return { x: cx, y: cy, scale: 1 };
      }
    }
    return { x: this._spacing * (this._islands.size + 1), y: 0, scale: 1 };
  }
}

/**
 * Manages strictly separated narration timeline (`timelineMs`) and branching fork DAG
 * (`branchId`, `parentRev`) state.
 */
export class TimelineForkController {
  private _timeline: NarrationTimelineState;
  private _dag: ForkDagState;

  constructor(opts?: {
    durationMs?: number;
    maxBeat?: number;
    initialBranch?: string;
    initialRev?: string;
  }) {
    const branchId = opts?.initialBranch ?? 'main';
    const headRev = opts?.initialRev ?? 'rev:0';
    this._timeline = {
      timelineMs: 0,
      durationMs: Math.max(0, opts?.durationMs ?? 0),
      beat: 0,
      maxBeat: Math.max(0, opts?.maxBeat ?? 0),
      playing: false,
      playbackRate: 1,
    };
    this._dag = {
      branchId,
      parentRev: null,
      headRev,
      branches: {
        [branchId]: {
          branchId,
          headRev,
          parentRev: null,
          parentBranchId: null,
          createdAtMs: 0,
        },
      },
    };
  }

  get timeline(): Readonly<NarrationTimelineState> {
    return { ...this._timeline };
  }

  get dag(): Readonly<ForkDagState> {
    return {
      branchId: this._dag.branchId,
      parentRev: this._dag.parentRev,
      headRev: this._dag.headRev,
      branches: { ...this._dag.branches },
    };
  }

  /** Scrubbing narration time NEVER mutates `branchId`, `parentRev`, or `headRev`. */
  scrubTimeline(ms: number): NarrationTimelineState {
    const upper = this._timeline.durationMs > 0 ? this._timeline.durationMs : Math.max(0, ms);
    this._timeline.timelineMs = clamp(Number.isFinite(ms) ? ms : 0, 0, upper);
    return { ...this._timeline };
  }

  setDurationMs(durationMs: number): void {
    this._timeline.durationMs = Math.max(0, Number.isFinite(durationMs) ? durationMs : 0);
    if (this._timeline.timelineMs > this._timeline.durationMs) {
      this._timeline.timelineMs = this._timeline.durationMs;
    }
  }

  setBeat(beat: number, maxBeat?: number): NarrationTimelineState {
    if (maxBeat !== undefined) {
      this._timeline.maxBeat = Math.max(0, Math.round(maxBeat));
    }
    this._timeline.beat = clamp(Math.round(beat), 0, this._timeline.maxBeat);
    return { ...this._timeline };
  }

  stepBeat(delta: -1 | 1): NarrationTimelineState {
    return this.setBeat(this._timeline.beat + delta);
  }

  togglePlay(): boolean {
    this._timeline.playing = !this._timeline.playing;
    return this._timeline.playing;
  }

  setPlaying(playing: boolean): void {
    this._timeline.playing = playing;
  }

  /**
   * Advances revision on the current fork branch without mutating `timelineMs`.
   */
  commitRevision(nextRev: string): ForkDagState {
    const cur = this._dag.branches[this._dag.branchId];
    const parentRev = cur ? cur.headRev : this._dag.headRev;
    this._dag.parentRev = parentRev;
    this._dag.headRev = nextRev;
    this._dag.branches[this._dag.branchId] = {
      branchId: this._dag.branchId,
      headRev: nextRev,
      parentRev,
      parentBranchId: cur?.parentBranchId ?? null,
      createdAtMs: cur?.createdAtMs ?? Date.now(),
    };
    return this.dag;
  }

  /**
   * Forks a new remix branch from `fromRev` (defaults to current `headRev`).
   * Does NOT reset or corrupt `timelineMs`.
   */
  forkBranch(newBranchId: string, fromRev?: string, nowMs = Date.now()): ForkDagState {
    const clean = newBranchId.trim();
    if (!clean) throw new Error('Branch name cannot be empty');
    if (this._dag.branches[clean]) {
      throw new Error(`Branch "${clean}" already exists`);
    }
    const parentRev = fromRev ?? this._dag.headRev;
    const parentBranchId = this._dag.branchId;
    const headRev = `${clean}:0`;
    this._dag.branches[clean] = {
      branchId: clean,
      headRev,
      parentRev,
      parentBranchId,
      createdAtMs: nowMs,
    };
    this._dag.branchId = clean;
    this._dag.parentRev = parentRev;
    this._dag.headRev = headRev;
    return this.dag;
  }

  /**
   * Switches active branch in the fork DAG without altering narration `timelineMs`.
   */
  switchBranch(branchId: string): ForkDagState {
    const target = this._dag.branches[branchId];
    if (!target) {
      throw new Error(`Unknown branch "${branchId}"`);
    }
    this._dag.branchId = target.branchId;
    this._dag.parentRev = target.parentRev;
    this._dag.headRev = target.headRev;
    return this.dag;
  }
}

interface ActivePointer {
  id: number;
  x: number;
  y: number;
}

function isEditableTarget(target: EventTarget | null): boolean {
  if (!target || typeof target !== 'object') return false;
  const el = target as { tagName?: string; isContentEditable?: boolean; getAttribute?: (k: string) => string | null };
  const tag = (el.tagName ?? '').toUpperCase();
  if (tag === 'INPUT' || tag === 'TEXTAREA' || tag === 'SELECT') return true;
  if (el.isContentEditable) return true;
  const role = el.getAttribute?.('role');
  if (role === 'slider' || role === 'textbox' || role === 'spinbutton') return true;
  return false;
}

/**
 * Infinite pan/zoom/pinch/keyboard/auto-fit camera with damped transitions
 * honoring `prefers-reduced-motion`.
 */
export class LivingSheetCamera {
  private _current: CameraTransform;
  private _target: CameraTransform;
  private readonly _minScale: number;
  private readonly _maxScale: number;
  private readonly _dampingMs: number;
  private _reducedMotionOverride: boolean | undefined;
  private readonly _keyboardPanStepPx: number;
  private readonly _keyboardZoomFactor: number;
  private readonly _listeners = new Set<(t: CameraTransform) => void>();
  private _rafId: number | null = null;
  private _lastFrameTs: number | null = null;
  private readonly _pointers = new Map<number, ActivePointer>();
  private _lastPinchDist: number | null = null;
  private _lastPinchMid: Vec2 | null = null;

  constructor(opts?: CameraOptions) {
    this._minScale = opts?.minScale ?? 0.05;
    this._maxScale = opts?.maxScale ?? 8;
    this._dampingMs = Math.max(16, opts?.dampingMs ?? 120);
    this._reducedMotionOverride = opts?.reducedMotion;
    this._keyboardPanStepPx = opts?.keyboardPanStepPx ?? 64;
    this._keyboardZoomFactor = opts?.keyboardZoomFactor ?? 1.2;
    const init: CameraTransform = {
      x: Number.isFinite(opts?.initial?.x) ? opts!.initial!.x! : 0,
      y: Number.isFinite(opts?.initial?.y) ? opts!.initial!.y! : 0,
      scale: clamp(opts?.initial?.scale ?? 1, this._minScale, this._maxScale),
    };
    this._current = { ...init };
    this._target = { ...init };
    if (opts?.onChange) {
      this._listeners.add(opts.onChange);
    }
  }

  get transform(): CameraTransform {
    return { ...this._current };
  }

  get target(): CameraTransform {
    return { ...this._target };
  }

  get isTransitioning(): boolean {
    return (
      Math.abs(this._current.x - this._target.x) > 1e-3 ||
      Math.abs(this._current.y - this._target.y) > 1e-3 ||
      Math.abs(this._current.scale - this._target.scale) > 1e-4
    );
  }

  get reducedMotion(): boolean {
    return this._reducedMotionOverride ?? prefersReducedMotion();
  }

  setReducedMotion(reduced: boolean | undefined): void {
    this._reducedMotionOverride = reduced;
    if (this.reducedMotion && this.isTransitioning) {
      this._snapToTarget();
    }
  }

  subscribe(fn: (t: CameraTransform) => void): () => void {
    this._listeners.add(fn);
    return () => {
      this._listeners.delete(fn);
    };
  }

  worldToScreen(world: Vec2, viewport: ViewportSize): Vec2 {
    return worldToScreen(world, this._current, viewport);
  }

  screenToWorld(screen: Vec2, viewport: ViewportSize): Vec2 {
    return screenToWorld(screen, this._current, viewport);
  }

  setTransform(next: Partial<CameraTransform>, animate = false): CameraTransform {
    const resolved: CameraTransform = {
      x: next.x !== undefined && Number.isFinite(next.x) ? next.x : this._target.x,
      y: next.y !== undefined && Number.isFinite(next.y) ? next.y : this._target.y,
      scale: clamp(
        next.scale !== undefined && Number.isFinite(next.scale) ? next.scale : this._target.scale,
        this._minScale,
        this._maxScale,
      ),
    };
    this._target = resolved;
    if (!animate || this.reducedMotion) {
      this._snapToTarget();
    } else {
      this._scheduleRaf();
    }
    return this.transform;
  }

  panByScreenDelta(dxScreen: number, dyScreen: number, animate = false): CameraTransform {
    const safeScale = this._target.scale || 1;
    return this.setTransform(
      {
        x: this._target.x - dxScreen / safeScale,
        y: this._target.y - dyScreen / safeScale,
      },
      animate,
    );
  }

  /**
   * Zooms smoothly around `focalScreen` so the world point under the pointer stays pinned.
   */
  zoomAtScreenPoint(
    factor: number,
    focalScreen: Vec2,
    viewport: ViewportSize,
    animate = false,
  ): CameraTransform {
    if (!isFinitePositive(factor)) return this.transform;
    const base = animate ? this._target : this._current;
    const beforeWorld = screenToWorld(focalScreen, base, viewport);
    const nextScale = clamp(base.scale * factor, this._minScale, this._maxScale);
    const nextX = beforeWorld.x - (focalScreen.x - viewport.width * 0.5) / nextScale;
    const nextY = beforeWorld.y - (focalScreen.y - viewport.height * 0.5) / nextScale;
    return this.setTransform({ x: nextX, y: nextY, scale: nextScale }, animate);
  }

  /**
   * Computes and applies a camera transform framing `bbox` inside `viewport` with `padding`.
   */
  fitBounds(
    bbox: BoundingBox,
    padding: number,
    viewport: ViewportSize,
    animate = true,
  ): CameraTransform {
    const pad = Math.max(0, Number.isFinite(padding) ? padding : 0);
    const availW = Math.max(1, viewport.width - pad * 2);
    const availH = Math.max(1, viewport.height - pad * 2);
    const boxW = Math.max(1e-3, bbox.maxX - bbox.minX);
    const boxH = Math.max(1e-3, bbox.maxY - bbox.minY);
    const scale = clamp(Math.min(availW / boxW, availH / boxH), this._minScale, this._maxScale);
    const cx = (bbox.minX + bbox.maxX) * 0.5;
    const cy = (bbox.minY + bbox.maxY) * 0.5;
    return this.setTransform({ x: cx, y: cy, scale }, animate);
  }

  /**
   * Advances damped transitions by `dtMs` milliseconds (deterministic for tests & RAF).
   */
  stepTransition(dtMs: number): CameraTransform {
    if (!this.isTransitioning) return this.transform;
    if (this.reducedMotion || dtMs <= 0) {
      this._snapToTarget();
      return this.transform;
    }
    const alpha = 1 - Math.pow(0.5, dtMs / this._dampingMs);
    this._current = {
      x: this._current.x + (this._target.x - this._current.x) * alpha,
      y: this._current.y + (this._target.y - this._current.y) * alpha,
      scale: this._current.scale + (this._target.scale - this._current.scale) * alpha,
    };
    if (!this.isTransitioning) {
      this._current = { ...this._target };
    }
    this._emit();
    return this.transform;
  }

  /**
   * Handles wheel & macOS trackpad pinch-zoom (`ctrlKey`/`metaKey`) events.
   */
  handleWheel(
    ev: { deltaX: number; deltaY: number; ctrlKey?: boolean; metaKey?: boolean; clientX: number; clientY: number; preventDefault?: () => void },
    viewport: ViewportSize,
    origin: Vec2 = { x: 0, y: 0 },
  ): void {
    ev.preventDefault?.();
    const focal: Vec2 = { x: ev.clientX - origin.x, y: ev.clientY - origin.y };
    if (ev.ctrlKey || ev.metaKey) {
      // Trackpad pinch on macOS/WKWebView sends ctrlKey=true with deltaY.
      const clampedDelta = clamp(ev.deltaY, -120, 120);
      const factor = Math.exp(-clampedDelta * 0.008);
      this.zoomAtScreenPoint(factor, focal, viewport, false);
    } else {
      this.panByScreenDelta(-ev.deltaX, -ev.deltaY, false);
    }
  }

  handlePointerDown(ev: { pointerId: number; clientX: number; clientY: number }): void {
    this._pointers.set(ev.pointerId, { id: ev.pointerId, x: ev.clientX, y: ev.clientY });
    this._syncPinchBaseline();
  }

  handlePointerMove(
    ev: { pointerId: number; clientX: number; clientY: number },
    viewport: ViewportSize,
    origin: Vec2 = { x: 0, y: 0 },
  ): void {
    const prev = this._pointers.get(ev.pointerId);
    if (!prev) return;
    const dx = ev.clientX - prev.x;
    const dy = ev.clientY - prev.y;
    prev.x = ev.clientX;
    prev.y = ev.clientY;

    if (this._pointers.size === 1) {
      this.panByScreenDelta(dx, dy, false);
      return;
    }

    if (this._pointers.size >= 2) {
      const [p1, p2] = [...this._pointers.values()];
      const dist = Math.hypot(p2.x - p1.x, p2.y - p1.y);
      const mid: Vec2 = { x: (p1.x + p2.x) * 0.5 - origin.x, y: (p1.y + p2.y) * 0.5 - origin.y };
      if (this._lastPinchMid) {
        this.panByScreenDelta(mid.x - this._lastPinchMid.x, mid.y - this._lastPinchMid.y, false);
      }
      if (this._lastPinchDist && this._lastPinchDist > 1 && dist > 1) {
        this.zoomAtScreenPoint(dist / this._lastPinchDist, mid, viewport, false);
      }
      this._lastPinchDist = dist;
      this._lastPinchMid = mid;
    }
  }

  handlePointerUp(ev: { pointerId: number }): void {
    this._pointers.delete(ev.pointerId);
    this._syncPinchBaseline();
  }

  /**
   * Handles Living Sheet keyboard navigation shortcuts.
   * Returns `true` if handled.
   */
  handleKeyDown(
    ev: {
      key: string;
      shiftKey?: boolean;
      ctrlKey?: boolean;
      metaKey?: boolean;
      target?: EventTarget | null;
      preventDefault?: () => void;
    },
    viewport: ViewportSize,
    callbacks?: CameraKeyCallbacks,
  ): boolean {
    const key = ev.key;
    const mod = Boolean(ev.metaKey || ev.ctrlKey);

    // Cmd/Ctrl+Shift+F expands/focuses even when focus is inside a child element.
    if (mod && ev.shiftKey && (key === 'F' || key === 'f')) {
      ev.preventDefault?.();
      callbacks?.onToggleExpand?.();
      return true;
    }

    if (key === 'Escape') {
      ev.preventDefault?.();
      callbacks?.onExitFocus?.();
      return true;
    }

    if (isEditableTarget(ev.target ?? null)) {
      return false;
    }

    const center: Vec2 = { x: viewport.width * 0.5, y: viewport.height * 0.5 };
    const step = this._keyboardPanStepPx;

    switch (key) {
      case 'ArrowLeft':
        ev.preventDefault?.();
        this.panByScreenDelta(step, 0, true);
        return true;
      case 'ArrowRight':
        ev.preventDefault?.();
        this.panByScreenDelta(-step, 0, true);
        return true;
      case 'ArrowUp':
        ev.preventDefault?.();
        this.panByScreenDelta(0, step, true);
        return true;
      case 'ArrowDown':
        ev.preventDefault?.();
        this.panByScreenDelta(0, -step, true);
        return true;
      case '+':
      case '=':
        ev.preventDefault?.();
        this.zoomAtScreenPoint(this._keyboardZoomFactor, center, viewport, true);
        return true;
      case '-':
      case '_':
        ev.preventDefault?.();
        this.zoomAtScreenPoint(1 / this._keyboardZoomFactor, center, viewport, true);
        return true;
      case '0': {
        ev.preventDefault?.();
        const bbox = callbacks?.onFit?.();
        if (bbox) {
          this.fitBounds(bbox, 48, viewport, true);
        } else {
          this.setTransform({ x: 0, y: 0, scale: 1 }, true);
        }
        return true;
      }
      case ' ':
        ev.preventDefault?.();
        callbacks?.onPlayPause?.();
        return true;
      case '[':
        ev.preventDefault?.();
        callbacks?.onBeatStep?.(-1);
        return true;
      case ']':
        ev.preventDefault?.();
        callbacks?.onBeatStep?.(1);
        return true;
      default:
        return false;
    }
  }

  /**
   * Attaches wheel, pointer pan/pinch, double-click auto-fit, and keyboard listeners
   * to a host HTMLElement. Returns a clean detach function.
   */
  attach(
    el: HTMLElement,
    getViewport: () => ViewportSize,
    callbacks?: CameraKeyCallbacks & { getFitBounds?: () => BoundingBox | null | undefined },
  ): () => void {
    const getOrigin = (): Vec2 => {
      const rect = el.getBoundingClientRect();
      return { x: rect.left, y: rect.top };
    };

    const onWheel = (e: WheelEvent) => {
      this.handleWheel(e, getViewport(), getOrigin());
    };
    const onPointerDown = (e: PointerEvent) => {
      if (isEditableTarget(e.target)) return;
      if (e.button !== 0 && e.pointerType === 'mouse') return;
      this.handlePointerDown(e);
    };
    const onPointerMove = (e: PointerEvent) => {
      if (!this._pointers.has(e.pointerId)) return;
      this.handlePointerMove(e, getViewport(), getOrigin());
    };
    const onPointerUp = (e: PointerEvent) => {
      this.handlePointerUp(e);
    };
    const onDblClick = (e: MouseEvent) => {
      if (isEditableTarget(e.target)) return;
      const bbox = callbacks?.getFitBounds?.() ?? callbacks?.onFit?.();
      if (bbox) {
        this.fitBounds(bbox, 48, getViewport(), true);
      } else {
        this.setTransform({ x: 0, y: 0, scale: 1 }, true);
      }
    };
    const onKeyDown = (e: KeyboardEvent) => {
      this.handleKeyDown(e, getViewport(), {
        ...callbacks,
        onFit: callbacks?.onFit ?? callbacks?.getFitBounds,
      });
    };

    el.addEventListener('wheel', onWheel, { passive: false });
    el.addEventListener('pointerdown', onPointerDown);
    el.addEventListener('pointermove', onPointerMove);
    el.addEventListener('pointerup', onPointerUp);
    el.addEventListener('pointercancel', onPointerUp);
    el.addEventListener('dblclick', onDblClick);
    el.addEventListener('keydown', onKeyDown);

    return () => {
      el.removeEventListener('wheel', onWheel);
      el.removeEventListener('pointerdown', onPointerDown);
      el.removeEventListener('pointermove', onPointerMove);
      el.removeEventListener('pointerup', onPointerUp);
      el.removeEventListener('pointercancel', onPointerUp);
      el.removeEventListener('dblclick', onDblClick);
      el.removeEventListener('keydown', onKeyDown);
      this.destroy();
    };
  }

  destroy(): void {
    if (this._rafId !== null && typeof cancelAnimationFrame === 'function') {
      cancelAnimationFrame(this._rafId);
      this._rafId = null;
    }
    this._pointers.clear();
  }

  private _syncPinchBaseline(): void {
    if (this._pointers.size >= 2) {
      const [p1, p2] = [...this._pointers.values()];
      this._lastPinchDist = Math.hypot(p2.x - p1.x, p2.y - p1.y);
      this._lastPinchMid = { x: (p1.x + p2.x) * 0.5, y: (p1.y + p2.y) * 0.5 };
    } else {
      this._lastPinchDist = null;
      this._lastPinchMid = null;
    }
  }

  private _snapToTarget(): void {
    this._current = { ...this._target };
    if (this._rafId !== null && typeof cancelAnimationFrame === 'function') {
      cancelAnimationFrame(this._rafId);
      this._rafId = null;
    }
    this._lastFrameTs = null;
    this._emit();
  }

  private _scheduleRaf(): void {
    if (this._rafId !== null || typeof requestAnimationFrame !== 'function') return;
    const tick = (ts: number) => {
      this._rafId = null;
      const dt = this._lastFrameTs === null ? 16 : Math.min(64, Math.max(1, ts - this._lastFrameTs));
      this._lastFrameTs = ts;
      this.stepTransition(dt);
      if (this.isTransitioning) {
        this._scheduleRaf();
      } else {
        this._lastFrameTs = null;
      }
    };
    this._rafId = requestAnimationFrame(tick);
  }

  private _emit(): void {
    const snap = this.transform;
    for (const fn of this._listeners) fn(snap);
  }
}
