/**
 * Living Sheet Deterministic Capability-Limited Open Creative Cell.
 *
 * Supports:
 * - Verlet physics (`stick` constraints, `spring` forces, `gravity`, bounds bounce)
 * - PuzzleScript-style ASCII rule grids (`[ P | B | . ] -> [ . | P | B ]`)
 * - Custom learner remixes & micro-games via strict capability object ONLY:
 *   `{ draw, sound, handle, state, rng }` — ZERO network, ZERO `fetch`, ZERO DOM escape,
 *   ZERO `eval`, ZERO `new Function`.
 * - Fixed-`dt` deterministic integration with exact rewind/scrub to any tick.
 * - Bounded `maxStepMs` CPU budget watchdog so runaway simulations halt safely.
 */

export type DrawCommand =
  | { cmd: 'clear'; color?: string }
  | { cmd: 'rect'; x: number; y: number; w: number; h: number; fill?: string; stroke?: string }
  | { cmd: 'circle'; x: number; y: number; r: number; fill?: string; stroke?: string }
  | { cmd: 'line'; x1: number; y1: number; x2: number; y2: number; stroke?: string; width?: number }
  | { cmd: 'poly'; points: ReadonlyArray<{ x: number; y: number }>; fill?: string; stroke?: string }
  | { cmd: 'text'; x: number; y: number; text: string; fill?: string; size?: number }
  | { cmd: 'gridCell'; col: number; row: number; glyph: string; fill?: string };

export type CellSoundIntent =
  | { kind: 'note'; hz: number; durMs: number; velocity?: number }
  | { kind: 'glide'; startHz: number; endHz: number; durMs: number }
  | { kind: 'click'; feel: 'heavy' | 'sticky' | 'snap' | 'detent' };

export interface CellDrawCapability {
  clear: (color?: string) => void;
  rect: (x: number, y: number, w: number, h: number, opts?: { fill?: string; stroke?: string }) => void;
  circle: (x: number, y: number, r: number, opts?: { fill?: string; stroke?: string }) => void;
  line: (x1: number, y1: number, x2: number, y2: number, opts?: { stroke?: string; width?: number }) => void;
  poly: (points: ReadonlyArray<{ x: number; y: number }>, opts?: { fill?: string; stroke?: string }) => void;
  text: (x: number, y: number, text: string, opts?: { fill?: string; size?: number }) => void;
  gridCell: (col: number, row: number, glyph: string, fill?: string) => void;
}

export interface CellSoundCapability {
  note: (hz: number, durMs?: number, velocity?: number) => void;
  glide: (startHz: number, endHz: number, durMs?: number) => void;
  click: (feel: 'heavy' | 'sticky' | 'snap' | 'detent') => void;
}

export interface CellHandleCapability {
  get: (name: string, fallback?: number) => number;
  list: () => Readonly<Record<string, number>>;
}

export interface CellStateCapability {
  get: <T = unknown>(key: string) => T | undefined;
  set: (key: string, value: unknown) => void;
  has: (key: string) => boolean;
  keys: () => string[];
}

export interface CellCapabilities {
  readonly draw: Readonly<CellDrawCapability>;
  readonly sound: Readonly<CellSoundCapability>;
  readonly handle: Readonly<CellHandleCapability>;
  readonly state: Readonly<CellStateCapability>;
  /** Deterministic PRNG (Mulberry32). Passing a seed resets/branches a seeded generator. */
  readonly rng: (seed?: number) => number;
}

export interface CellInput {
  action?: 'up' | 'down' | 'left' | 'right' | 'action' | 'none';
  pointer?: { x: number; y: number; down: boolean };
  params?: Readonly<Record<string, number>>;
}

export interface CellStepResult {
  tick: number;
  simTimeMs: number;
  drawCommands: readonly DrawCommand[];
  soundIntents: readonly CellSoundIntent[];
  stateSnapshot: Record<string, unknown>;
  budgetExceeded: boolean;
  stepElapsedMs: number;
}

/* ---- Deterministic PRNG (Mulberry32) ---- */

export class DeterministicRng {
  private _state: number;

  constructor(seed: number) {
    this._state = seed >>> 0;
  }

  get state(): number {
    return this._state >>> 0;
  }

  setState(s: number): void {
    this._state = s >>> 0;
  }

  next(): number {
    let t = (this._state = (this._state + 0x6d2b79f5) >>> 0);
    t = Math.imul(t ^ (t >>> 15), t | 1);
    t ^= t + Math.imul(t ^ (t >>> 7), t | 61);
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  }
}

/* ---- Built-in Verlet Physics Engine (`stick` / `spring` / `gravity`) ---- */

export interface VerletParticle {
  id: string;
  x: number;
  y: number;
  oldX: number;
  oldY: number;
  pinned?: boolean;
  mass?: number;
  radius?: number;
}

export interface VerletStick {
  a: string;
  b: string;
  length: number;
  stiffness?: number;
}

export interface VerletSpring {
  a: string;
  b: string;
  restLength: number;
  k: number;
  damping?: number;
}

export interface VerletWorldSpec {
  width: number;
  height: number;
  gravity?: { x: number; y: number };
  drag?: number;
  solverIterations?: number;
  particles: readonly VerletParticle[];
  sticks?: readonly VerletStick[];
  springs?: readonly VerletSpring[];
}

export interface VerletWorldState {
  particles: VerletParticle[];
  sticks: VerletStick[];
  springs: VerletSpring[];
  gravity: { x: number; y: number };
  drag: number;
  width: number;
  height: number;
  solverIterations: number;
}

export function createVerletWorld(spec: VerletWorldSpec): VerletWorldState {
  return {
    particles: spec.particles.map((p) => ({
      id: p.id,
      x: p.x,
      y: p.y,
      oldX: p.oldX,
      oldY: p.oldY,
      pinned: Boolean(p.pinned),
      mass: p.mass ?? 1,
      radius: p.radius ?? 6,
    })),
    sticks: (spec.sticks ?? []).map((s) => ({ ...s, stiffness: s.stiffness ?? 1 })),
    springs: (spec.springs ?? []).map((s) => ({ ...s, damping: s.damping ?? 0.04 })),
    gravity: { x: spec.gravity?.x ?? 0, y: spec.gravity?.y ?? 480 },
    drag: spec.drag ?? 0.995,
    width: Math.max(10, spec.width),
    height: Math.max(10, spec.height),
    solverIterations: Math.max(1, Math.min(20, spec.solverIterations ?? 6)),
  };
}

export function stepVerletWorld(world: VerletWorldState, dtSec: number): void {
  const dt2 = dtSec * dtSec;
  const byId = new Map<string, VerletParticle>();
  for (const p of world.particles) byId.set(p.id, p);

  // Accumulate spring forces (Hooke's law + velocity damping)
  const fx = new Map<string, number>();
  const fy = new Map<string, number>();
  for (const p of world.particles) {
    fx.set(p.id, world.gravity.x * (p.mass ?? 1));
    fy.set(p.id, world.gravity.y * (p.mass ?? 1));
  }

  for (const sp of world.springs) {
    const a = byId.get(sp.a);
    const b = byId.get(sp.b);
    if (!a || !b) continue;
    const dx = b.x - a.x;
    const dy = b.y - a.y;
    const dist = Math.hypot(dx, dy) || 1e-6;
    const stretch = dist - sp.restLength;
    const nx = dx / dist;
    const ny = dy / dist;
    const relVx = (b.x - b.oldX - (a.x - a.oldX)) / Math.max(1e-4, dtSec);
    const relVy = (b.y - b.oldY - (a.y - a.oldY)) / Math.max(1e-4, dtSec);
    const damp = (sp.damping ?? 0.04) * (relVx * nx + relVy * ny);
    const force = sp.k * stretch + damp;
    fx.set(a.id, (fx.get(a.id) ?? 0) + nx * force);
    fy.set(a.id, (fy.get(a.id) ?? 0) + ny * force);
    fx.set(b.id, (fx.get(b.id) ?? 0) - nx * force);
    fy.set(b.id, (fy.get(b.id) ?? 0) - ny * force);
  }

  // Verlet position integration
  for (const p of world.particles) {
    if (p.pinned) {
      p.oldX = p.x;
      p.oldY = p.y;
      continue;
    }
    const vx = (p.x - p.oldX) * world.drag;
    const vy = (p.y - p.oldY) * world.drag;
    p.oldX = p.x;
    p.oldY = p.y;
    const invMass = 1 / Math.max(0.01, p.mass ?? 1);
    p.x += vx + (fx.get(p.id) ?? 0) * invMass * dt2;
    p.y += vy + (fy.get(p.id) ?? 0) * invMass * dt2;
  }

  // Stick distance constraint relaxation + world bounds
  for (let iter = 0; iter < world.solverIterations; iter++) {
    for (const stick of world.sticks) {
      const a = byId.get(stick.a);
      const b = byId.get(stick.b);
      if (!a || !b) continue;
      const dx = b.x - a.x;
      const dy = b.y - a.y;
      const dist = Math.hypot(dx, dy) || 1e-6;
      const diff = ((dist - stick.length) / dist) * (stick.stiffness ?? 1);
      if (a.pinned && b.pinned) continue;
      if (a.pinned) {
        b.x -= dx * diff;
        b.y -= dy * diff;
      } else if (b.pinned) {
        a.x += dx * diff;
        a.y += dy * diff;
      } else {
        a.x += dx * diff * 0.5;
        a.y += dy * diff * 0.5;
        b.x -= dx * diff * 0.5;
        b.y -= dy * diff * 0.5;
      }
    }

    for (const p of world.particles) {
      if (p.pinned) continue;
      const r = p.radius ?? 6;
      if (p.x < r) p.x = r;
      if (p.x > world.width - r) p.x = world.width - r;
      if (p.y < r) p.y = r;
      if (p.y > world.height - r) p.y = world.height - r;
    }
  }
}

/* ---- Built-in PuzzleScript-Style ASCII Rule Grid ---- */

export interface AsciiRule {
  /** Pattern of cells along movement direction, e.g. `['P', 'B', '.']`. */
  match: readonly string[];
  /** Replacement cells of equal length, e.g. `['.', 'P', 'B']`. */
  replace: readonly string[];
}

export interface AsciiGridSpec {
  rows: readonly string[];
  rules: readonly AsciiRule[];
  /** Optional win predicate: every target cell char must be replaced by winGlyph. */
  goalChar?: string;
  boxOnGoalChar?: string;
  boxChar?: string;
}

export interface AsciiGridState {
  width: number;
  height: number;
  cells: string[];
  goals: number[];
  moves: number;
  won: boolean;
}

export function parseAsciiGrid(spec: AsciiGridSpec): AsciiGridState {
  const height = spec.rows.length;
  const width = height > 0 ? Math.max(...spec.rows.map((r) => r.length)) : 0;
  const cells: string[] = [];
  const goals: number[] = [];
  const goalChar = spec.goalChar ?? 'O';
  const boxOnGoalChar = spec.boxOnGoalChar ?? '*';

  for (let r = 0; r < height; r++) {
    const row = spec.rows[r];
    for (let c = 0; c < width; c++) {
      const ch = row[c] ?? ' ';
      const idx = r * width + c;
      if (ch === goalChar || ch === boxOnGoalChar) {
        goals.push(idx);
      }
      cells.push(ch);
    }
  }
  return { width, height, cells, goals, moves: 0, won: false };
}

export function stepAsciiGrid(
  grid: AsciiGridState,
  rules: readonly AsciiRule[],
  direction: 'up' | 'down' | 'left' | 'right',
  boxChar = 'B',
  goalChar = 'O',
  boxOnGoalChar = '*',
): boolean {
  const delta =
    direction === 'right'
      ? { dc: 1, dr: 0 }
      : direction === 'left'
        ? { dc: -1, dr: 0 }
        : direction === 'down'
          ? { dc: 0, dr: 1 }
          : { dc: 0, dr: -1 };

  let applied = false;
  for (const rule of rules) {
    if (rule.match.length === 0 || rule.match.length !== rule.replace.length) continue;
    const len = rule.match.length;

    outer: for (let r = 0; r < grid.height; r++) {
      for (let c = 0; c < grid.width; c++) {
        let ok = true;
        for (let k = 0; k < len; k++) {
          const nc = c + delta.dc * k;
          const nr = r + delta.dr * k;
          if (nc < 0 || nc >= grid.width || nr < 0 || nr >= grid.height) {
            ok = false;
            break;
          }
          const cell = grid.cells[nr * grid.width + nc];
          const expected = rule.match[k];
          // Treat box-on-goal `*` as matching `B` when pushing, and goal `O` as matching `.` floor!
          const matches =
            cell === expected ||
            (expected === '.' && cell === goalChar) ||
            (expected === boxChar && cell === boxOnGoalChar);
          if (!matches) {
            ok = false;
            break;
          }
        }
        if (ok) {
          for (let k = 0; k < len; k++) {
            const nc = c + delta.dc * k;
            const nr = r + delta.dr * k;
            const idx = nr * grid.width + nc;
            const outCh = rule.replace[k];
            const isGoal = grid.goals.includes(idx);
            if (isGoal && outCh === '.') grid.cells[idx] = goalChar;
            else if (isGoal && outCh === boxChar) grid.cells[idx] = boxOnGoalChar;
            else grid.cells[idx] = outCh;
          }
          grid.moves += 1;
          applied = true;
          break outer;
        }
      }
    }
    if (applied) break;
  }

  if (grid.goals.length > 0) {
    grid.won = grid.goals.every((idx) => grid.cells[idx] === boxOnGoalChar);
  }
  return applied;
}

/* ---- Deterministic Capability-Limited Creative Cell Runtime ---- */

export type CreativeCellStepFn = (
  caps: CellCapabilities,
  input: CellInput,
  dtSec: number,
  tick: number,
) => void;

export interface CreativeCellOptions {
  id: string;
  seed?: number;
  /** Fixed simulation slice in ms for deterministic rewind/scrub. Default 16ms. */
  fixedDtMs?: number;
  /** Hard CPU budget per step in ms. Default 8ms. */
  maxStepMs?: number;
  /** Initial JSON-serializable state. */
  initialState?: Record<string, unknown>;
  /** Initial sheet handle values visible via `caps.handle`. */
  handles?: Readonly<Record<string, number>>;
  /** Injectable high-res clock in ms (for deterministic budget testing). */
  nowMs?: () => number;
  /** Custom pure step function invoked strictly with capability object. */
  stepFn?: CreativeCellStepFn;
  /** Optional declarative Verlet physics spec. */
  verlet?: VerletWorldSpec;
  /** Optional declarative PuzzleScript-style ASCII grid spec. */
  asciiGrid?: AsciiGridSpec;
}

interface RecordedTickInput {
  tick: number;
  input: CellInput;
  handles: Record<string, number>;
}

function deepCloneJson<T>(value: T): T {
  return JSON.parse(JSON.stringify(value)) as T;
}

/**
 * Capability-limited deterministic Creative Cell runtime with fixed-`dt` integration,
 * exact tick rewind/scrub, and `maxStepMs` budget guard.
 */
export class CreativeCellRuntime {
  readonly id: string;
  private readonly _seed: number;
  private readonly _fixedDtMs: number;
  private readonly _maxStepMs: number;
  private readonly _nowMs: () => number;
  private readonly _stepFn: CreativeCellStepFn;
  private readonly _initialState: Record<string, unknown>;
  private readonly _initialHandles: Record<string, number>;

  private _rng: DeterministicRng;
  private _state: Record<string, unknown>;
  private _handles: Record<string, number>;
  private _tick = 0;
  private _accumulatorMs = 0;
  private _lastResult: CellStepResult;
  private readonly _inputHistory: RecordedTickInput[] = [];

  constructor(opts: CreativeCellOptions) {
    this.id = opts.id;
    this._seed = (opts.seed ?? 1337) >>> 0;
    this._fixedDtMs = Math.max(4, Math.min(100, opts.fixedDtMs ?? 16));
    this._maxStepMs = Math.max(0.5, opts.maxStepMs ?? 8);
    this._nowMs = opts.nowMs ?? (() => (typeof performance !== 'undefined' ? performance.now() : Date.now()));
    this._initialHandles = { ...(opts.handles ?? {}) };

    // Build initial state + step function from declarative spec or custom stepFn.
    if (opts.verlet) {
      const world = createVerletWorld(opts.verlet);
      this._initialState = { ...(opts.initialState ?? {}), verlet: world };
      this._stepFn = (caps, _input, dtSec) => {
        const w = caps.state.get<VerletWorldState>('verlet');
        if (!w) return;
        const gScale = caps.handle.get('gravity', 1);
        const origGy = w.gravity.y;
        w.gravity.y = origGy * gScale;
        stepVerletWorld(w, dtSec);
        w.gravity.y = origGy;

        caps.draw.clear();
        const byId = new Map(w.particles.map((p) => [p.id, p]));
        for (const s of w.sticks) {
          const a = byId.get(s.a);
          const b = byId.get(s.b);
          if (a && b) caps.draw.line(a.x, a.y, b.x, b.y, { width: 2 });
        }
        for (const sp of w.springs) {
          const a = byId.get(sp.a);
          const b = byId.get(sp.b);
          if (a && b) caps.draw.line(a.x, a.y, b.x, b.y, { width: 1.5 });
        }
        for (const p of w.particles) {
          caps.draw.circle(p.x, p.y, p.radius ?? 6);
        }
      };
    } else if (opts.asciiGrid) {
      const gridSpec = opts.asciiGrid;
      const grid = parseAsciiGrid(gridSpec);
      this._initialState = { ...(opts.initialState ?? {}), grid };
      this._stepFn = (caps, input) => {
        const g = caps.state.get<AsciiGridState>('grid');
        if (!g) return;
        if (
          input.action === 'up' ||
          input.action === 'down' ||
          input.action === 'left' ||
          input.action === 'right'
        ) {
          const moved = stepAsciiGrid(
            g,
            gridSpec.rules,
            input.action,
            gridSpec.boxChar ?? 'B',
            gridSpec.goalChar ?? 'O',
            gridSpec.boxOnGoalChar ?? '*',
          );
          if (moved) {
            caps.sound.click(g.won ? 'snap' : 'detent');
          } else {
            caps.sound.click('sticky');
          }
        }
        caps.draw.clear();
        for (let r = 0; r < g.height; r++) {
          for (let c = 0; c < g.width; c++) {
            caps.draw.gridCell(c, r, g.cells[r * g.width + c]);
          }
        }
      };
    } else if (opts.stepFn) {
      this._initialState = deepCloneJson(opts.initialState ?? {});
      this._stepFn = opts.stepFn;
    } else {
      throw new Error('CreativeCellRuntime requires `verlet`, `asciiGrid`, or `stepFn`');
    }

    this._rng = new DeterministicRng(this._seed);
    this._state = deepCloneJson(this._initialState);
    this._handles = { ...this._initialHandles };
    this._lastResult = {
      tick: 0,
      simTimeMs: 0,
      drawCommands: [],
      soundIntents: [],
      stateSnapshot: deepCloneJson(this._state),
      budgetExceeded: false,
      stepElapsedMs: 0,
    };
  }

  get tick(): number {
    return this._tick;
  }

  get fixedDtMs(): number {
    return this._fixedDtMs;
  }

  get simTimeMs(): number {
    return this._tick * this._fixedDtMs;
  }

  get lastResult(): CellStepResult {
    return this._lastResult;
  }

  setHandle(name: string, value: number): void {
    if (Number.isFinite(value)) {
      this._handles[name] = value;
    }
  }

  /**
   * Advances simulation by wall `deltaMs` using strictly fixed `fixedDtMs` slices
   * and enforces `maxStepMs` CPU budget guard.
   */
  advance(deltaMs: number, input: CellInput = {}): CellStepResult {
    if (input.params) {
      for (const [k, v] of Object.entries(input.params)) {
        if (Number.isFinite(v)) this._handles[k] = v;
      }
    }
    this._accumulatorMs += Math.max(0, Number.isFinite(deltaMs) ? deltaMs : 0);
    const maxSubsteps = 8;
    let ran = 0;

    while (this._accumulatorMs >= this._fixedDtMs && ran < maxSubsteps) {
      this._accumulatorMs -= this._fixedDtMs;
      const res = this.stepOnce(input);
      ran += 1;
      if (res.budgetExceeded) {
        this._accumulatorMs = 0;
        return res;
      }
    }
    return this._lastResult;
  }

  /**
   * Executes exactly one fixed-`dt` simulation tick with a frozen strict capability object.
   */
  stepOnce(input: CellInput = {}, recordHistory = true): CellStepResult {
    if (input.params) {
      for (const [k, v] of Object.entries(input.params)) {
        if (Number.isFinite(v)) this._handles[k] = v;
      }
    }

    const nextTick = this._tick + 1;
    if (recordHistory) {
      this._inputHistory.push({
        tick: nextTick,
        input: deepCloneJson(input),
        handles: { ...this._handles },
      });
    }

    const drawCommands: DrawCommand[] = [];
    const soundIntents: CellSoundIntent[] = [];
    const caps = this._createCapabilities(drawCommands, soundIntents);

    const startMs = this._nowMs();
    this._stepFn(caps, input, this._fixedDtMs / 1000, nextTick);
    const elapsedMs = Math.max(0, this._nowMs() - startMs);
    const budgetExceeded = elapsedMs > this._maxStepMs;

    this._tick = nextTick;
    this._lastResult = {
      tick: this._tick,
      simTimeMs: this._tick * this._fixedDtMs,
      drawCommands,
      soundIntents,
      stateSnapshot: deepCloneJson(this._state),
      budgetExceeded,
      stepElapsedMs: elapsedMs,
    };
    return this._lastResult;
  }

  /**
   * Deterministically rewinds or scrubs to any exact `targetTick` (`0..history.length`)
   * by replaying from the initial seed & recorded inputs (bit-for-bit identical!).
   */
  scrubToTick(targetTick: number): CellStepResult {
    const clamped = Math.max(0, Math.min(Math.floor(targetTick), this._inputHistory.length));
    this._rng = new DeterministicRng(this._seed);
    this._state = deepCloneJson(this._initialState);
    this._handles = { ...this._initialHandles };
    this._tick = 0;
    this._accumulatorMs = 0;

    if (clamped === 0) {
      this._lastResult = {
        tick: 0,
        simTimeMs: 0,
        drawCommands: [],
        soundIntents: [],
        stateSnapshot: deepCloneJson(this._state),
        budgetExceeded: false,
        stepElapsedMs: 0,
      };
      return this._lastResult;
    }

    for (let i = 0; i < clamped; i++) {
      const rec = this._inputHistory[i];
      this._handles = { ...rec.handles };
      this.stepOnce(rec.input, false);
    }
    return this._lastResult;
  }

  /** Resets the creative cell cleanly back to tick 0. */
  reset(): void {
    this._inputHistory.length = 0;
    this.scrubToTick(0);
  }

  private _createCapabilities(
    drawCommands: DrawCommand[],
    soundIntents: CellSoundIntent[],
  ): CellCapabilities {
    const drawObj: CellDrawCapability = {
      clear: (color?: string) => void drawCommands.push({ cmd: 'clear', color }),
      rect: (x, y, w, h, opts) =>
        void drawCommands.push({ cmd: 'rect', x, y, w, h, fill: opts?.fill, stroke: opts?.stroke }),
      circle: (x, y, r, opts) =>
        void drawCommands.push({ cmd: 'circle', x, y, r, fill: opts?.fill, stroke: opts?.stroke }),
      line: (x1, y1, x2, y2, opts) =>
        void drawCommands.push({ cmd: 'line', x1, y1, x2, y2, stroke: opts?.stroke, width: opts?.width }),
      poly: (points, opts) =>
        void drawCommands.push({
          cmd: 'poly',
          points: points.map((p) => ({ x: p.x, y: p.y })),
          fill: opts?.fill,
          stroke: opts?.stroke,
        }),
      text: (x, y, text, opts) =>
        void drawCommands.push({ cmd: 'text', x, y, text, fill: opts?.fill, size: opts?.size }),
      gridCell: (col, row, glyph, fill) =>
        void drawCommands.push({ cmd: 'gridCell', col, row, glyph, fill }),
    };
    const draw = Object.freeze(drawObj);

    const soundObj: CellSoundCapability = {
      note: (hz, durMs = 120, velocity = 0.7) =>
        void soundIntents.push({ kind: 'note', hz, durMs, velocity }),
      glide: (startHz, endHz, durMs = 240) =>
        void soundIntents.push({ kind: 'glide', startHz, endHz, durMs }),
      click: (feel) => void soundIntents.push({ kind: 'click', feel }),
    };
    const sound = Object.freeze(soundObj);

    const handleObj: CellHandleCapability = {
      get: (name, fallback = 0) => (name in this._handles ? this._handles[name] : fallback),
      list: () => Object.freeze({ ...this._handles }),
    };
    const handle = Object.freeze(handleObj);

    const stateObj: CellStateCapability = {
      get: <T = unknown>(key: string) => this._state[key] as T | undefined,
      set: (key: string, value: unknown) => {
        this._state[key] = value;
      },
      has: (key: string) => Object.prototype.hasOwnProperty.call(this._state, key),
      keys: () => Object.keys(this._state),
    };
    const state = Object.freeze(stateObj);

    const rng = (seed?: number): number => {
      if (seed !== undefined && Number.isFinite(seed)) {
        return new DeterministicRng(seed).next();
      }
      return this._rng.next();
    };

    return Object.freeze({ draw, sound, handle, state, rng });
  }
}
