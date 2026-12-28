/**
 * Living Sheet Learner Ink, Remix Fork, and Distilled Tier-2 Event Emitter.
 *
 * Captures:
 * - Pressure-sensitive freehand ink strokes (`LearnerInk`) with simplification (zero 60Hz spam!)
 * - Drag traces (`LearnerDrag`) buffered and distilled on settle
 * - Bet commits (`BetResolve`) with non-pointer parity (`kinematics: undefined` for keyboard/voice!)
 * - Lie taps (`LieTap`)
 * - Spontaneous post-reveal exploration (`explore`)
 * - Remix forks (`RemixFork`) strictly separated from narration `timelineMs`
 *
 * Emits ultra-compact Tier-2 behavioral signal atoms (`<= 60` tokens/turn, `internalOnly: true`),
 * mirroring `crates/sheet-log/src/signals.rs`.
 */

import {
  computePointerKinematics,
  controlConfidenceFactor,
  modalityHasPointerKinematics,
  type DragSample,
  type InputModality,
  type PointerKinematics,
} from './controls.js';

export const MAX_TURN_TOKENS = 60;

export interface InkPoint {
  x: number;
  y: number;
  /** Pressure in `[0, 1]` (defaults to 0.5 for mouse/non-pressure devices). */
  pressure: number;
  tMs: number;
}

export interface InkStroke {
  strokeId: string;
  points: InkPoint[];
  colorToken: string;
  baseWidth: number;
  modality: InputModality;
  startedAtMs: number;
  endedAtMs: number;
}

export type DistilledSignalKind = 'bet' | 'lie' | 'explore' | 'slider' | 'voice' | 'game' | 'ink' | 'fork';

const SIGNAL_PRIORITY: Readonly<Record<DistilledSignalKind, number>> = {
  bet: 0,
  lie: 1,
  explore: 2,
  slider: 3,
  voice: 4,
  game: 5,
  ink: 6,
  fork: 7,
};

export interface DistilledSignalAtom {
  kind: DistilledSignalKind;
  modality: InputModality;
  /** Strictly `undefined` for keyboard, voice, and switch_control modalities! */
  kinematics?: PointerKinematics;
  /** Anti-creepy flag: ALWAYS `true`. Prompt renderers must never quote aloud. */
  internalOnly: true;
  /** Compact Tier-2 text atom, e.g. `prediction id=peak val=1.5 truth=0 gap=1.5`. */
  compact: string;
  /** Neutral confidence weight (`1.0` whenever `kinematics` is `undefined`). */
  confidenceFactor: number;
}

export type SheetAuthoringEvent =
  | {
      type: 'LearnerInk';
      strokeId: string;
      points: ReadonlyArray<{ x: number; y: number; pressure: number }>;
      colorToken: string;
    }
  | {
      type: 'LearnerDrag';
      controlId: string;
      param: string;
      finalValue: number;
      minSeen: number;
      maxSeen: number;
      reversals: number;
      edgeHits: number;
      moves: number;
      modality: InputModality;
      kinematics?: PointerKinematics;
    }
  | {
      type: 'BetResolve';
      betId: string;
      controlId: string;
      learnerValue: number;
      truthValue: number;
      gap: number;
      modality: InputModality;
      kinematics?: PointerKinematics;
    }
  | {
      type: 'LieTap';
      lieId: string;
      targetId: string;
      tappedId: string;
      found: boolean;
      misses: number;
      modality: InputModality;
    }
  | {
      type: 'Explore';
      controlId: string;
      minSeen: number;
      maxSeen: number;
      reversals: number;
      moves: number;
      modality: InputModality;
    }
  | {
      type: 'RemixFork';
      branchId: string;
      parentRev: string;
      patch: Record<string, unknown>;
      createdAtMs: number;
    };

export interface TurnSignalBatch {
  atoms: DistilledSignalAtom[];
  tokenCount: number;
  droppedCount: number;
  internalOnly: true;
}

function cleanId(raw: string): string {
  const cleaned = raw.replace(/[^A-Za-z0-9_.:-]/g, '_');
  return cleaned || 'x';
}

function fmtNum(v: number): string {
  if (!Number.isFinite(v)) return '0';
  const r = Math.round(v * 100) / 100;
  return Object.is(r, -0) ? '0' : String(r);
}

/** Rough whitespace + punctuation token estimator matching Tier-2 budget accounting. */
export function estimateTokens(text: string): number {
  const parts = text.trim().split(/\s+/).filter(Boolean);
  return parts.reduce((sum, p) => sum + Math.max(1, Math.ceil(p.length / 6)), 0);
}

/**
 * Simplifies raw 60 Hz ink points using perpendicular distance threshold (Ramer-Douglas-Peucker)
 * while preserving endpoints and pressure contour.
 */
export function simplifyInkPoints(points: readonly InkPoint[], epsilon = 1.5): InkPoint[] {
  if (points.length <= 2) return points.map((p) => ({ ...p }));

  const first = points[0];
  const last = points[points.length - 1];
  const dx = last.x - first.x;
  const dy = last.y - first.y;
  const lenSq = dx * dx + dy * dy;

  let maxDist = -1;
  let splitIdx = 0;

  for (let i = 1; i < points.length - 1; i++) {
    const p = points[i];
    let dist: number;
    if (lenSq < 1e-6) {
      dist = Math.hypot(p.x - first.x, p.y - first.y);
    } else {
      const t = Math.max(0, Math.min(1, ((p.x - first.x) * dx + (p.y - first.y) * dy) / lenSq));
      const projX = first.x + t * dx;
      const projY = first.y + t * dy;
      dist = Math.hypot(p.x - projX, p.y - projY);
    }
    if (dist > maxDist) {
      maxDist = dist;
      splitIdx = i;
    }
  }

  if (maxDist > epsilon) {
    const left = simplifyInkPoints(points.slice(0, splitIdx + 1), epsilon);
    const right = simplifyInkPoints(points.slice(splitIdx), epsilon);
    return [...left.slice(0, -1), ...right];
  }
  return [{ ...first }, { ...last }];
}

interface DragSeriesStats {
  minSeen: number;
  maxSeen: number;
  reversals: number;
  edgeHits: number;
  moves: number;
}

function analyzeDragSeries(
  samples: readonly DragSample[],
  minBound: number,
  maxBound: number,
): DragSeriesStats {
  if (samples.length === 0) {
    return { minSeen: minBound, maxSeen: minBound, reversals: 0, edgeHits: 0, moves: 0 };
  }
  let minSeen = Infinity;
  let maxSeen = -Infinity;
  let reversals = 0;
  let edgeHits = 0;
  let moves = 0;
  let prevDir = 0;
  const eps = Math.max(1e-4, Math.abs(maxBound - minBound) * 0.01);

  for (let i = 0; i < samples.length; i++) {
    const v = samples[i].value;
    if (v < minSeen) minSeen = v;
    if (v > maxSeen) maxSeen = v;
    if (Math.abs(v - minBound) <= eps || Math.abs(v - maxBound) <= eps) {
      if (i === 0 || (Math.abs(samples[i - 1].value - minBound) > eps && Math.abs(samples[i - 1].value - maxBound) > eps)) {
        edgeHits += 1;
      }
    }
    if (i > 0) {
      const dv = v - samples[i - 1].value;
      if (Math.abs(dv) > 1e-4) {
        moves += 1;
        const dir = dv > 0 ? 1 : -1;
        if (prevDir !== 0 && dir !== prevDir) reversals += 1;
        prevDir = dir;
      }
    }
  }
  return { minSeen, maxSeen, reversals, edgeHits, moves };
}

/**
 * Authoring & Distilled Signal Engine for the Living Sheet.
 * Buffers high-frequency raw pointer/ink events internally and emits ONLY clean,
 * compact distilled events and Tier-2 signal atoms (ZERO 60 Hz spam!).
 */
export class SheetAuthoringEngine {
  private readonly _strokes = new Map<string, InkStroke>();
  private _activeStroke: InkStroke | null = null;
  private _strokeSeq = 0;
  private _eraseCount = 0;

  /** Raw 60 Hz drag sample buffers keyed by controlId (never emitted raw!). */
  private readonly _dragBuffers = new Map<
    string,
    { param: string; min: number; max: number; modality: InputModality; samples: DragSample[]; postReveal: boolean }
  >();

  private readonly _revealedControls = new Set<string>();
  private readonly _lieTaps = new Map<string, { targetId: string; taps: string[]; revealed: boolean }>();

  private readonly _pendingAtoms: DistilledSignalAtom[] = [];
  private readonly _eventListeners = new Set<(ev: SheetAuthoringEvent) => void>();
  private readonly _atomListeners = new Set<(atom: DistilledSignalAtom) => void>();

  onEvent(fn: (ev: SheetAuthoringEvent) => void): () => void {
    this._eventListeners.add(fn);
    return () => {
      this._eventListeners.delete(fn);
    };
  }

  onDistilledAtom(fn: (atom: DistilledSignalAtom) => void): () => void {
    this._atomListeners.add(fn);
    return () => {
      this._atomListeners.delete(fn);
    };
  }

  get strokes(): InkStroke[] {
    return [...this._strokes.values()].map((s) => ({
      ...s,
      points: s.points.map((p) => ({ ...p })),
    }));
  }

  get eraseCount(): number {
    return this._eraseCount;
  }

  /* ---- Pressure-sensitive Freehand Ink (`LearnerInk`) ---- */

  beginInkStroke(opts: {
    x: number;
    y: number;
    pressure?: number;
    tMs?: number;
    colorToken?: string;
    baseWidth?: number;
    modality?: InputModality;
  }): string {
    this._strokeSeq += 1;
    const strokeId = `ink-${this._strokeSeq}`;
    const tMs = opts.tMs ?? Date.now();
    const pressure = Math.max(0.05, Math.min(1, opts.pressure ?? 0.5));
    this._activeStroke = {
      strokeId,
      points: [{ x: opts.x, y: opts.y, pressure, tMs }],
      colorToken: opts.colorToken ?? 'var(--accent)',
      baseWidth: Math.max(1, opts.baseWidth ?? 2.5),
      modality: opts.modality ?? 'pointer',
      startedAtMs: tMs,
      endedAtMs: tMs,
    };
    return strokeId;
  }

  /** Appends a 60 Hz ink sample internally — emits ZERO events while drawing. */
  appendInkPoint(x: number, y: number, pressure = 0.5, tMs = Date.now()): void {
    if (!this._activeStroke) return;
    this._activeStroke.points.push({
      x,
      y,
      pressure: Math.max(0.05, Math.min(1, pressure)),
      tMs,
    });
    this._activeStroke.endedAtMs = tMs;
  }

  /** Finalizes stroke, simplifies points, and emits one `LearnerInk` event + distilled atom. */
  endInkStroke(epsilon = 1.5): InkStroke | null {
    const raw = this._activeStroke;
    if (!raw) return null;
    this._activeStroke = null;
    const simplified = simplifyInkPoints(raw.points, epsilon);
    const finalized: InkStroke = {
      ...raw,
      points: simplified,
    };
    this._strokes.set(finalized.strokeId, finalized);

    this._emitEvent({
      type: 'LearnerInk',
      strokeId: finalized.strokeId,
      points: finalized.points.map((p) => ({ x: p.x, y: p.y, pressure: p.pressure })),
      colorToken: finalized.colorToken,
    });

    const totalPoints = [...this._strokes.values()].reduce((s, st) => s + st.points.length, 0);
    this._pushAtom({
      kind: 'ink',
      modality: finalized.modality,
      kinematics: undefined,
      internalOnly: true,
      confidenceFactor: 1.0,
      compact: `ink id=${cleanId(finalized.strokeId)} strokes=${this._strokes.size} erases=${this._eraseCount} pts=${totalPoints}`,
    });

    return { ...finalized, points: finalized.points.map((p) => ({ ...p })) };
  }

  eraseInkStroke(strokeId: string): boolean {
    if (!this._strokes.delete(strokeId)) return false;
    this._eraseCount += 1;
    return true;
  }

  /* ---- Drag Traces (`LearnerDrag`) & Post-Reveal Exploration (`explore`) ---- */

  /** Buffers a raw 60 Hz drag sample silently (ZERO 60 Hz event spam!). */
  recordDragSample(opts: {
    controlId: string;
    param: string;
    value: number;
    min: number;
    max: number;
    tMs?: number;
    modality: InputModality;
  }): void {
    let buf = this._dragBuffers.get(opts.controlId);
    if (!buf) {
      buf = {
        param: opts.param,
        min: opts.min,
        max: opts.max,
        modality: opts.modality,
        samples: [],
        postReveal: this._revealedControls.has(opts.controlId),
      };
      this._dragBuffers.set(opts.controlId, buf);
    }
    buf.modality = opts.modality;
    buf.samples.push({ tMs: opts.tMs ?? Date.now(), value: opts.value });
  }

  /**
   * Flushes a buffered drag trace on settle into ONE distilled `LearnerDrag` or `Explore` event
   * and ONE compact Tier-2 atom.
   */
  flushDrag(controlId: string): DistilledSignalAtom | null {
    const buf = this._dragBuffers.get(controlId);
    if (!buf || buf.samples.length === 0) return null;
    this._dragBuffers.delete(controlId);

    const stats = analyzeDragSeries(buf.samples, buf.min, buf.max);
    const finalValue = buf.samples[buf.samples.length - 1].value;
    // Non-pointer parity: keyboard/voice/switch_control strictly omit kinematics!
    const kinematics = modalityHasPointerKinematics(buf.modality)
      ? computePointerKinematics(buf.samples)
      : undefined;

    if (buf.postReveal) {
      this._emitEvent({
        type: 'Explore',
        controlId,
        minSeen: stats.minSeen,
        maxSeen: stats.maxSeen,
        reversals: stats.reversals,
        moves: stats.moves,
        modality: buf.modality,
      });
      const atom: DistilledSignalAtom = {
        kind: 'explore',
        modality: buf.modality,
        kinematics,
        internalOnly: true,
        confidenceFactor: controlConfidenceFactor(kinematics),
        compact: `explore id=${cleanId(controlId)} range=${fmtNum(stats.minSeen)}..${fmtNum(stats.maxSeen)} reversals=${stats.reversals} moves=${stats.moves}`,
      };
      this._pushAtom(atom);
      return atom;
    }

    this._emitEvent({
      type: 'LearnerDrag',
      controlId,
      param: buf.param,
      finalValue,
      minSeen: stats.minSeen,
      maxSeen: stats.maxSeen,
      reversals: stats.reversals,
      edgeHits: stats.edgeHits,
      moves: stats.moves,
      modality: buf.modality,
      kinematics,
    });

    const atom: DistilledSignalAtom = {
      kind: 'slider',
      modality: buf.modality,
      kinematics,
      internalOnly: true,
      confidenceFactor: controlConfidenceFactor(kinematics),
      compact: `slider id=${cleanId(controlId)} range=${fmtNum(stats.minSeen)}..${fmtNum(stats.maxSeen)} reversals=${stats.reversals} edge_hit=${stats.edgeHits} moves=${stats.moves}`,
    };
    this._pushAtom(atom);
    return atom;
  }

  /* ---- Bet Commits (`BetResolve`) ---- */

  recordBetResolve(opts: {
    betId: string;
    controlId: string;
    learnerValue: number;
    truthValue: number;
    modality: InputModality;
    samples?: readonly DragSample[];
    dwellMs?: number;
  }): DistilledSignalAtom {
    // Drain any buffered drag samples for this control so we don't emit a redundant slider atom.
    const buffered = this._dragBuffers.get(opts.controlId);
    this._dragBuffers.delete(opts.controlId);
    this._revealedControls.add(opts.controlId);

    const samples = opts.samples ?? buffered?.samples ?? [];
    const gap = Math.abs(opts.learnerValue - opts.truthValue);

    // Strictly enforce symmetric non-pointer parity!
    const kinematics: PointerKinematics | undefined = modalityHasPointerKinematics(opts.modality)
      ? {
          dwellMs: opts.dwellMs ?? computePointerKinematics(samples).dwellMs,
          jitter: computePointerKinematics(samples).jitter,
        }
      : undefined;

    this._emitEvent({
      type: 'BetResolve',
      betId: opts.betId,
      controlId: opts.controlId,
      learnerValue: opts.learnerValue,
      truthValue: opts.truthValue,
      gap,
      modality: opts.modality,
      kinematics,
    });

    let compact = `prediction id=${cleanId(opts.controlId)} val=${fmtNum(opts.learnerValue)} truth=${fmtNum(opts.truthValue)} gap=${fmtNum(gap)}`;
    if (kinematics) {
      compact += ` dwell=${fmtNum(kinematics.dwellMs / 1000)}s jitter=${kinematics.jitter === 'medium' ? 'med' : kinematics.jitter}`;
    }

    const atom: DistilledSignalAtom = {
      kind: 'bet',
      modality: opts.modality,
      kinematics,
      internalOnly: true,
      confidenceFactor: controlConfidenceFactor(kinematics),
      compact,
    };
    this._pushAtom(atom);
    return atom;
  }

  /* ---- Lie Taps (`LieTap`) ---- */

  recordLieTap(opts: {
    lieId: string;
    targetId: string;
    tappedId: string;
    modality: InputModality;
  }): DistilledSignalAtom {
    let rec = this._lieTaps.get(opts.lieId);
    if (!rec) {
      rec = { targetId: opts.targetId, taps: [], revealed: false };
      this._lieTaps.set(opts.lieId, rec);
    }
    rec.taps.push(opts.tappedId);
    const found = opts.tappedId === opts.targetId;
    if (found) {
      rec.revealed = true;
      this._revealedControls.add(opts.targetId);
    }
    const misses = rec.taps.filter((t) => t !== opts.targetId).length;

    this._emitEvent({
      type: 'LieTap',
      lieId: opts.lieId,
      targetId: opts.targetId,
      tappedId: opts.tappedId,
      found,
      misses,
      modality: opts.modality,
    });

    const tapsList = rec.taps.slice(-6).map(cleanId).join(',');
    const atom: DistilledSignalAtom = {
      kind: 'lie',
      modality: opts.modality,
      kinematics: undefined,
      internalOnly: true,
      confidenceFactor: 1.0,
      compact: `lie target=${cleanId(opts.targetId)} misses=${misses} taps=[${tapsList}] revealed=${rec.revealed}`,
    };
    this._pushAtom(atom);
    return atom;
  }

  /* ---- Remix Fork (`RemixFork`) ---- */

  recordRemixFork(opts: {
    branchId: string;
    parentRev: string;
    patch?: Record<string, unknown>;
    modality?: InputModality;
    nowMs?: number;
  }): DistilledSignalAtom {
    const createdAtMs = opts.nowMs ?? Date.now();
    const patch = { ...(opts.patch ?? {}) };
    this._emitEvent({
      type: 'RemixFork',
      branchId: opts.branchId,
      parentRev: opts.parentRev,
      patch,
      createdAtMs,
    });
    const keys = Object.keys(patch).slice(0, 4).map(cleanId).join(',');
    const atom: DistilledSignalAtom = {
      kind: 'fork',
      modality: opts.modality ?? 'pointer',
      kinematics: undefined,
      internalOnly: true,
      confidenceFactor: 1.0,
      compact: `fork branch=${cleanId(opts.branchId)} from=${cleanId(opts.parentRev)}${keys ? ` keys=[${keys}]` : ''}`,
    };
    this._pushAtom(atom);
    return atom;
  }

  /**
   * Flushes pending distilled Tier-2 atoms into a single turn batch strictly capped
   * at `MAX_TURN_TOKENS` (`60` tokens/turn), prioritized pedagogically (`bet > lie > explore > slider > ...`).
   */
  flushTurnBatch(maxTokens = MAX_TURN_TOKENS): TurnSignalBatch {
    const ordered = this._pendingAtoms
      .splice(0)
      .sort((a, b) => SIGNAL_PRIORITY[a.kind] - SIGNAL_PRIORITY[b.kind]);

    const kept: DistilledSignalAtom[] = [];
    let tokenCount = 0;
    let droppedCount = 0;

    for (const atom of ordered) {
      const cost = estimateTokens(atom.compact);
      if (tokenCount + cost <= maxTokens) {
        kept.push(atom);
        tokenCount += cost;
      } else {
        droppedCount += 1;
      }
    }

    return {
      atoms: kept,
      tokenCount,
      droppedCount,
      internalOnly: true,
    };
  }

  private _emitEvent(ev: SheetAuthoringEvent): void {
    for (const fn of this._eventListeners) fn(ev);
  }

  private _pushAtom(atom: DistilledSignalAtom): void {
    this._pendingAtoms.push(atom);
    for (const fn of this._atomListeners) fn(atom);
  }
}
