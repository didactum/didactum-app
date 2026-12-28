/**
 * Living Sheet Distinct Interactive Primitives + Pre-Reveal Bet/Hunt Guards.
 *
 * Distinct primitives (NEVER collapsed into one float range!):
 * - `handle`  : direct-manipulation continuous/stepped handle
 * - `slider`  : calibrated range slider with ticks/unit
 * - `toggle`  : discrete multi-state or flippable-item control (e.g. flippable cups)
 * - `vector`  : 2D tip-draggable arrow on coordinate grid
 * - `token`   : discrete draggable piece across named board slots
 * - `rule`    : live constraint / win / impossibility evaluator
 *
 * Critical guarantees:
 * 1. Preserves `label` and `feel: 'heavy' | 'sticky' | 'snap' | 'detent'`.
 * 2. Mouse AND Keyboard bet-gate fix:
 *    - Pointer drag updates live on `input` (`commit=false`), commits ONCE on release (`pointerup`/`change`).
 *    - Keyboard `ArrowRight`/`ArrowLeft`/`ArrowUp`/`ArrowDown` adjusts value smoothly WITHOUT
 *      committing on the first keypress — commits strictly on `Enter`, `blur` (if dirty), or explicit Commit button.
 * 3. Pre-reveal lockouts:
 *    - Blocks `feel: 'snap'` / `feel: 'detent'` on active bet targets pre-reveal.
 *    - Never leaks post-gate ops across scrubbing (`appliedOps` boundary!).
 *    - Never drops `handle` redraws when post-gate `set` snaps `value` to truth.
 *    - Renders ghost bet + truth + connecting `gap` bracket post-reveal.
 * 4. Non-pointer parity: keyboard/voice commits omit pointer kinematics (`kinematics: undefined`).
 * 5. Zero `innerHTML`/`outerHTML`/`eval`/`new Function` — all DOM built safely via `createElement`/`createElementNS`.
 */

import { applyPseudoHapticGain, type SemanticFeel } from './audio_clock.js';

const SVG_NS = 'http://www.w3.org/2000/svg';

export type InputModality = 'pointer' | 'touch' | 'keyboard' | 'voice' | 'switch_control';

export type JitterLevel = 'low' | 'medium' | 'high';

export interface DragSample {
  tMs: number;
  value: number;
}

export interface PointerKinematics {
  dwellMs: number;
  jitter: JitterLevel;
}

export interface BaseControlSpec {
  id: string;
  param: string;
  label: string;
  feel?: SemanticFeel;
}

export interface HandleControlSpec extends BaseControlSpec {
  kind: 'handle';
  min: number;
  max: number;
  step?: number;
  value: number;
  detent?: number;
}

export interface SliderControlSpec extends BaseControlSpec {
  kind: 'slider';
  min: number;
  max: number;
  step?: number;
  value: number;
  unit?: string;
  ticks?: readonly number[];
  detent?: number;
}

export interface ToggleControlSpec extends BaseControlSpec {
  kind: 'toggle';
  /** Either discrete labeled states or N flippable items (e.g. 3 cups: `['up','up','up']`). */
  states: readonly string[];
  /** Number of independent flippable items (default 1; e.g. 3 for 3 flippable cups). */
  count?: number;
  /** Single state string (when count=1) or array of state strings (when count>1). */
  value: string | string[];
}

export interface VectorValue {
  x: number;
  y: number;
}

export interface VectorControlSpec extends BaseControlSpec {
  kind: 'vector';
  minX: number;
  maxX: number;
  minY: number;
  maxY: number;
  step?: number;
  value: VectorValue;
  detent?: VectorValue;
}

export interface TokenControlSpec extends BaseControlSpec {
  kind: 'token';
  slots: readonly string[];
  value: string;
  position?: { x: number; y: number };
}

export interface RuleEvalResult {
  satisfied: boolean;
  impossible: boolean;
  reason?: string;
}

export interface RuleControlSpec {
  kind: 'rule';
  id: string;
  param?: string;
  label: string;
  ruleKind: 'constraint' | 'win' | 'impossibility';
  feel?: SemanticFeel;
  evaluate: (values: Readonly<Record<string, ControlValue>>) => RuleEvalResult;
}

export type ControlSpec =
  | HandleControlSpec
  | SliderControlSpec
  | ToggleControlSpec
  | VectorControlSpec
  | TokenControlSpec
  | RuleControlSpec;

export type ControlValue = number | string | string[] | VectorValue | RuleEvalResult;

export interface BetRevealState {
  betId: string;
  targetControlId: string;
  learnerValue: number;
  truthValue: number;
  gap: number;
  revealed: boolean;
  modality: InputModality;
  /** Strictly `undefined` for keyboard / voice / switch_control! */
  kinematics?: PointerKinematics;
}

export type ControlGateOp =
  | { op: 'control'; spec: ControlSpec; step?: number }
  | { op: 'bet_gate'; betId: string; targetControlId: string; prompt: string; hiddenTruth: number; step?: number }
  | { op: 'set'; controlId: string; value: ControlValue; step?: number }
  | { op: 'note_text'; id: string; text: string; step?: number };

export interface ControlChangeEvent {
  controlId: string;
  param: string;
  kind: ControlSpec['kind'];
  value: ControlValue;
  commit: boolean;
  modality: InputModality;
  /** Strictly `undefined` for keyboard/voice/switch_control (non-pointer parity). */
  kinematics?: PointerKinematics;
  betReveal?: BetRevealState;
}

export interface ControlReplaySnapshot {
  step: number;
  controls: Record<string, ControlValue>;
  activeBetTarget: string | null;
  activeBetPrompt: string | null;
  revealedBets: Record<string, BetRevealState>;
  notes: Record<string, string>;
}

function clamp(v: number, min: number, max: number): number {
  return Math.max(min, Math.min(max, v));
}

function roundToStep(value: number, min: number, max: number, step?: number): number {
  const clamped = clamp(value, min, max);
  if (!step || !Number.isFinite(step) || step <= 0) {
    return Math.round(clamped * 1000) / 1000;
  }
  const snapped = min + Math.round((clamped - min) / step) * step;
  return Math.round(clamp(snapped, min, max) * 1000) / 1000;
}

function formatNum(v: number): string {
  if (!Number.isFinite(v)) return '0';
  const r = Math.round(v * 100) / 100;
  return Object.is(r, -0) ? '0' : String(r);
}

export function modalityHasPointerKinematics(modality: InputModality): boolean {
  return modality === 'pointer' || modality === 'touch';
}

export function computePointerKinematics(samples: readonly DragSample[]): PointerKinematics {
  if (samples.length === 0) {
    return { dwellMs: 0, jitter: 'low' };
  }
  const first = samples[0];
  const last = samples[samples.length - 1];
  const dwellMs = Math.max(0, Math.round(last.tMs - first.tMs));
  if (samples.length < 3) {
    return { dwellMs, jitter: 'low' };
  }
  let reversals = 0;
  let prevDir = 0;
  for (let i = 1; i < samples.length; i++) {
    const dv = samples[i].value - samples[i - 1].value;
    if (Math.abs(dv) < 1e-4) continue;
    const dir = dv > 0 ? 1 : -1;
    if (prevDir !== 0 && dir !== prevDir) reversals += 1;
    prevDir = dir;
  }
  const jitter: JitterLevel = reversals >= 4 ? 'high' : reversals >= 2 ? 'medium' : 'low';
  return { dwellMs, jitter };
}

/**
 * Neutral confidence factor preserving symmetric non-pointer parity:
 * `undefined` kinematics (keyboard/voice/switch_control) ALWAYS returns `1.0`.
 */
export function controlConfidenceFactor(kinematics?: PointerKinematics): number {
  if (!kinematics) return 1.0;
  if (kinematics.jitter === 'high') return 0.8;
  if (kinematics.jitter === 'medium') return 0.9;
  return 1.0;
}

function htmlEl<K extends keyof HTMLElementTagNameMap>(
  tag: K,
  attrs?: Record<string, string>,
  text?: string,
): HTMLElementTagNameMap[K] {
  const el = document.createElement(tag);
  if (attrs) {
    for (const [k, v] of Object.entries(attrs)) {
      el.setAttribute(k, v);
    }
  }
  if (text !== undefined) {
    el.textContent = text;
  }
  return el;
}

function svgEl<K extends keyof SVGElementTagNameMap>(
  tag: K,
  attrs?: Record<string, string>,
  text?: string,
): SVGElementTagNameMap[K] {
  const el = document.createElementNS(SVG_NS, tag);
  if (attrs) {
    for (const [k, v] of Object.entries(attrs)) {
      el.setAttribute(k, v);
    }
  }
  if (text !== undefined) {
    el.textContent = text;
  }
  return el;
}

interface InternalBetGate {
  betId: string;
  targetControlId: string;
  prompt: string;
  hiddenTruth: number;
  resolved: boolean;
}

/**
 * Controller managing all distinct interactive primitives, pre-reveal bet lockouts,
 * `_applied` vs post-gate op boundary (non-leaking scrubbing), guaranteed snap redraws,
 * and ghost-bet + truth + gap bracket rendering.
 */
/** The words the controls show, in the learner's language. */
export interface ControlLabels {
  lock: string;
  prediction: string;
  answer: string;
}

export class ControlSurface {
  private readonly _labels: ControlLabels;

  constructor(labels: ControlLabels = { lock: 'Lock prediction', prediction: 'Prediction', answer: 'Answer' }) {
    this._labels = labels;
  }

  private readonly _specs = new Map<string, ControlSpec>();
  private readonly _values = new Map<string, ControlValue>();
  private readonly _notes = new Map<string, string>();
  private readonly _bets = new Map<string, InternalBetGate>();
  private readonly _reveals = new Map<string, BetRevealState>();
  private readonly _listeners = new Set<(ev: ControlChangeEvent) => void>();

  /** Strictly applied ops up to the active gate boundary (NEVER includes post-gate queued ops!). */
  private readonly _applied: ControlGateOp[] = [];
  /** Post-gate ops held strictly behind the active unresolved bet gate. */
  private readonly _postGateQueue: ControlGateOp[] = [];

  /** Per-control DOM redraw hooks so post-gate `set` snaps ALWAYS force a full redraw. */
  private readonly _redrawHooks = new Map<string, () => void>();
  private readonly _redrawCounts = new Map<string, number>();

  onChange(fn: (ev: ControlChangeEvent) => void): () => void {
    this._listeners.add(fn);
    return () => {
      this._listeners.delete(fn);
    };
  }

  get appliedCount(): number {
    return this._applied.length;
  }

  get queuedPostGateCount(): number {
    return this._postGateQueue.length;
  }

  getSpec(controlId: string): ControlSpec | undefined {
    return this._specs.get(controlId);
  }

  listSpecs(): ControlSpec[] {
    return [...this._specs.values()];
  }

  getValue(controlId: string): ControlValue | undefined {
    return this._values.get(controlId);
  }

  getAllValues(): Record<string, ControlValue> {
    const out: Record<string, ControlValue> = {};
    for (const [id, spec] of this._specs.entries()) {
      const val = this._values.get(id);
      if (val !== undefined) {
        out[id] = val;
        if ('param' in spec && spec.param && spec.param !== id) {
          out[spec.param] = val;
        }
      }
    }
    return out;
  }

  getReveal(controlId: string): BetRevealState | undefined {
    return this._reveals.get(controlId);
  }

  getRedrawCount(controlId: string): number {
    return this._redrawCounts.get(controlId) ?? 0;
  }

  getActiveBetForControl(controlId: string): { betId: string; prompt: string } | null {
    for (const bet of this._bets.values()) {
      if (!bet.resolved && bet.targetControlId === controlId) {
        return { betId: bet.betId, prompt: bet.prompt };
      }
    }
    return null;
  }

  hasUnresolvedGate(): boolean {
    for (const bet of this._bets.values()) {
      if (!bet.resolved) return true;
    }
    return false;
  }

  /**
   * Returns the effective `feel` for a control.
   * Pre-reveal lockout: ALWAYS blocks `'snap'` and `'detent'` on an active unresolved bet target
   * so the learner cannot feel the hidden answer before committing!
   */
  getEffectiveFeel(controlId: string): SemanticFeel | undefined {
    const spec = this._specs.get(controlId);
    if (!spec?.feel) return undefined;
    const activeBet = this.getActiveBetForControl(controlId);
    if (activeBet && (spec.feel === 'snap' || spec.feel === 'detent')) {
      return undefined;
    }
    return spec.feel;
  }

  /**
   * Registers a control spec directly (convenience wrapper over `applyOp`).
   */
  registerControl(spec: ControlSpec): void {
    this.applyOp({ op: 'control', spec });
  }

  /**
   * Applies an incoming Living Sheet op. If an unresolved bet gate is active,
   * post-gate ops are strictly quarantined in `_postGateQueue` and NEVER pushed to `_applied`
   * until the learner commits their bet!
   */
  applyOp(op: ControlGateOp): boolean {
    if (this.hasUnresolvedGate()) {
      this._postGateQueue.push(op);
      return false;
    }
    this._applyNow(op);
    return true;
  }

  /**
   * Scrubs/replays strictly within the `_applied` boundary — NEVER leaks post-gate ops
   * or `hiddenTruth` for unresolved bet gates!
   */
  replayAtStep(maxStep: number): ControlReplaySnapshot {
    const controls: Record<string, ControlValue> = {};
    const notes: Record<string, string> = {};
    let activeBetTarget: string | null = null;
    let activeBetPrompt: string | null = null;

    for (const op of this._applied) {
      const opStep = op.step ?? 0;
      if (opStep > maxStep) continue;
      if (op.op === 'control') {
        if (op.spec.kind === 'rule') {
          controls[op.spec.id] = op.spec.evaluate(controls);
        } else {
          controls[op.spec.id] = this._cloneValue(op.spec.value);
        }
      } else if (op.op === 'set') {
        controls[op.controlId] = this._cloneValue(op.value);
      } else if (op.op === 'note_text') {
        notes[op.id] = op.text;
      } else if (op.op === 'bet_gate') {
        // Notice: `hiddenTruth` is NEVER exposed in replay snapshots!
        const rev = this._reveals.get(op.targetControlId);
        if (!rev || !rev.revealed) {
          activeBetTarget = op.targetControlId;
          activeBetPrompt = op.prompt;
        }
      }
    }

    const revealedBets: Record<string, BetRevealState> = {};
    for (const [k, v] of this._reveals.entries()) {
      if (v.revealed) revealedBets[k] = { ...v };
    }

    return {
      step: maxStep,
      controls,
      activeBetTarget,
      activeBetPrompt,
      revealedBets,
      notes,
    };
  }

  /**
   * Updates a control value with optional pseudo-haptics (honoring pre-reveal lockout)
   * and optional bet commit.
   */
  updateControl(
    controlId: string,
    rawValue: ControlValue,
    opts: {
      commit: boolean;
      modality: InputModality;
      fromPointerDelta?: boolean;
      samples?: readonly DragSample[];
    },
  ): ControlValue {
    const spec = this._specs.get(controlId);
    if (!spec || spec.kind === 'rule') return rawValue;

    const effectiveFeel = this.getEffectiveFeel(controlId);
    let nextValue: ControlValue = rawValue;

    if (spec.kind === 'handle' || spec.kind === 'slider') {
      const prev = typeof this._values.get(controlId) === 'number' ? (this._values.get(controlId) as number) : spec.value;
      let numeric = typeof rawValue === 'number' ? rawValue : prev;
      const detentLockedOut = this.getActiveBetForControl(controlId) !== null;
      if (opts.fromPointerDelta && effectiveFeel) {
        const span = Math.max(1e-6, spec.max - spec.min);
        const nearDetent =
          !detentLockedOut &&
          spec.detent !== undefined &&
          Math.abs(numeric - spec.detent) < span * 0.08;
        const shapedDelta = applyPseudoHapticGain(numeric - prev, effectiveFeel, nearDetent);
        numeric = prev + shapedDelta;
        if (nearDetent && spec.detent !== undefined && (effectiveFeel === 'snap' || effectiveFeel === 'detent')) {
          numeric = spec.detent;
        }
      }
      nextValue = roundToStep(numeric, spec.min, spec.max, spec.step);
    } else if (spec.kind === 'vector') {
      const prev = (this._values.get(controlId) as VectorValue | undefined) ?? spec.value;
      const incoming = (rawValue && typeof rawValue === 'object' && 'x' in rawValue && 'y' in rawValue)
        ? (rawValue as VectorValue)
        : prev;
      let vx = incoming.x;
      let vy = incoming.y;
      const detentLockedOut = this.getActiveBetForControl(controlId) !== null;
      if (opts.fromPointerDelta && effectiveFeel) {
        const span = Math.max(1e-6, spec.maxX - spec.minX);
        const nearDetent =
          !detentLockedOut &&
          spec.detent !== undefined &&
          Math.hypot(vx - spec.detent.x, vy - spec.detent.y) < span * 0.08;
        vx = prev.x + applyPseudoHapticGain(vx - prev.x, effectiveFeel, nearDetent);
        vy = prev.y + applyPseudoHapticGain(vy - prev.y, effectiveFeel, nearDetent);
        if (nearDetent && spec.detent && (effectiveFeel === 'snap' || effectiveFeel === 'detent')) {
          vx = spec.detent.x;
          vy = spec.detent.y;
        }
      }
      nextValue = {
        x: roundToStep(vx, spec.minX, spec.maxX, spec.step),
        y: roundToStep(vy, spec.minY, spec.maxY, spec.step),
      };
    } else if (spec.kind === 'toggle') {
      const count = Math.max(1, spec.count ?? 1);
      if (count > 1) {
        const arr = Array.isArray(rawValue) ? rawValue : [String(rawValue)];
        nextValue = arr.map((s) => (spec.states.includes(s) ? s : spec.states[0]));
      } else {
        const s = String(rawValue);
        nextValue = spec.states.includes(s) ? s : spec.states[0];
      }
    } else if (spec.kind === 'token') {
      const s = String(rawValue);
      nextValue = spec.slots.includes(s) ? s : spec.slots[0];
    }

    this._values.set(controlId, this._cloneValue(nextValue));
    this._reevaluateRules();

    // Non-pointer parity: keyboard/voice/switch_control ALWAYS omit kinematics (`undefined`).
    const kinematics =
      modalityHasPointerKinematics(opts.modality)
        ? computePointerKinematics(opts.samples ?? [])
        : undefined;

    let betReveal: BetRevealState | undefined;
    if (opts.commit) {
      betReveal = this._tryResolveBet(controlId, nextValue, opts.modality, kinematics);
    }

    this._triggerRedraw(controlId);

    const event: ControlChangeEvent = {
      controlId,
      param: spec.param,
      kind: spec.kind,
      value: this._cloneValue(nextValue),
      commit: opts.commit,
      modality: opts.modality,
      kinematics,
      betReveal,
    };
    for (const fn of this._listeners) fn(event);
    return nextValue;
  }

  /**
   * Flips a single discrete item inside a `toggle` control (e.g. one of 3 flippable cups).
   */
  flipToggleItem(controlId: string, itemIndex: number, modality: InputModality, commit = true): ControlValue {
    const spec = this._specs.get(controlId);
    if (!spec || spec.kind !== 'toggle' || spec.states.length === 0) return '';
    const count = Math.max(1, spec.count ?? 1);
    const cur = this._values.get(controlId);
    if (count === 1) {
      const idx = Math.max(0, spec.states.indexOf(String(cur)));
      const next = spec.states[(idx + 1) % spec.states.length];
      return this.updateControl(controlId, next, { commit, modality });
    }
    const arr = Array.isArray(cur) ? [...cur] : new Array<string>(count).fill(spec.states[0]);
    const targetIdx = clamp(itemIndex, 0, count - 1);
    const stateIdx = Math.max(0, spec.states.indexOf(arr[targetIdx]));
    arr[targetIdx] = spec.states[(stateIdx + 1) % spec.states.length];
    return this.updateControl(controlId, arr, { commit, modality });
  }

  /**
   * Builds an accessible, safe DOM widget for any distinct control primitive
   * (100% `createElement`/`createElementNS`, zero `innerHTML`).
   */
  mountControl(controlId: string): HTMLElement {
    const spec = this._specs.get(controlId);
    if (!spec) {
      throw new Error(`Unknown control "${controlId}"`);
    }

    const card = htmlEl('div', {
      class: `ls-control ls-control-${spec.kind}`,
      'data-control-id': spec.id,
      'data-control-kind': spec.kind,
    });
    if (spec.feel) {
      card.setAttribute('data-feel', spec.feel);
    }

    const header = htmlEl('div', { class: 'ls-control-head' });
    const labelEl = htmlEl('span', { class: 'ls-control-label' }, spec.label);
    const readoutEl = htmlEl('span', { class: 'ls-control-readout', 'data-role': 'readout' }, '');
    header.append(labelEl, readoutEl);
    card.append(header);

    if (spec.kind === 'handle' || spec.kind === 'slider') {
      this._buildRangeWidget(card, spec, readoutEl);
    } else if (spec.kind === 'toggle') {
      this._buildToggleWidget(card, spec, readoutEl);
    } else if (spec.kind === 'vector') {
      this._buildVectorWidget(card, spec, readoutEl);
    } else if (spec.kind === 'token') {
      this._buildTokenWidget(card, spec, readoutEl);
    } else if (spec.kind === 'rule') {
      this._buildRuleWidget(card, spec, readoutEl);
    }

    // Trigger initial paint
    this._triggerRedraw(controlId);
    return card;
  }

  private _buildRangeWidget(
    card: HTMLElement,
    spec: HandleControlSpec | SliderControlSpec,
    readoutEl: HTMLElement,
  ): void {
    const trackWrap = htmlEl('div', { class: 'ls-range-wrap' });
    const input = htmlEl('input', {
      type: 'range',
      class: 'ls-range-input',
      min: String(spec.min),
      max: String(spec.max),
      step: String(spec.step ?? (spec.max - spec.min) / 100),
      value: String(spec.value),
      'aria-label': spec.label,
    });

    const revealLayer = htmlEl('div', { class: 'ls-bet-reveal-layer', hidden: '' });
    const ghostEl = htmlEl('span', { class: 'ls-bet-ghost', 'data-role': 'bet-ghost' });
    const truthEl = htmlEl('span', { class: 'ls-bet-truth', 'data-role': 'bet-truth' });
    const gapEl = htmlEl('span', { class: 'ls-bet-gap', 'data-role': 'bet-gap' });
    revealLayer.append(gapEl, ghostEl, truthEl);

    const commitBtn = htmlEl(
      'button',
      {
        type: 'button',
        class: 'ls-commit-btn',
        'data-role': 'commit-bet',
        hidden: '',
      },
      this._labels.lock,
    );

    let pointerActive = false;
    let keyboardAdjusting = false;
    let dirty = false;
    let dragSamples: DragSample[] = [];
    const now = () => (typeof performance !== 'undefined' ? performance.now() : Date.now());

    input.addEventListener('pointerdown', () => {
      pointerActive = true;
      keyboardAdjusting = false;
      dragSamples = [{ tMs: now(), value: Number(input.value) }];
    });

    input.addEventListener('keydown', (ev: KeyboardEvent) => {
      const k = ev.key;
      if (
        k === 'ArrowRight' ||
        k === 'ArrowLeft' ||
        k === 'ArrowUp' ||
        k === 'ArrowDown' ||
        k === 'Home' ||
        k === 'End' ||
        k === 'PageUp' ||
        k === 'PageDown'
      ) {
        // Guard: NEVER commit on first (or any) arrow keypress!
        keyboardAdjusting = true;
        pointerActive = false;
        dirty = true;
        const step = spec.step ?? Math.max(0.01, (spec.max - spec.min) / 20);
        const cur = Number(input.value);
        let next = cur;
        if (k === 'ArrowRight' || k === 'ArrowUp') next = cur + step;
        else if (k === 'ArrowLeft' || k === 'ArrowDown') next = cur - step;
        else if (k === 'PageUp') next = cur + step * 5;
        else if (k === 'PageDown') next = cur - step * 5;
        else if (k === 'Home') next = spec.min;
        else if (k === 'End') next = spec.max;
        ev.preventDefault();
        const rounded = roundToStep(next, spec.min, spec.max, spec.step);
        input.value = String(rounded);
        this.updateControl(spec.id, rounded, { commit: false, modality: 'keyboard' });
        return;
      }

      if (k === 'Enter') {
        ev.preventDefault();
        keyboardAdjusting = false;
        dirty = false;
        this.updateControl(spec.id, Number(input.value), {
          commit: true,
          modality: 'keyboard',
        });
      }
    });

    input.addEventListener('input', () => {
      const val = Number(input.value);
      dirty = true;
      if (keyboardAdjusting) {
        this.updateControl(spec.id, val, { commit: false, modality: 'keyboard' });
        return;
      }
      dragSamples.push({ tMs: now(), value: val });
      this.updateControl(spec.id, val, {
        commit: false,
        modality: 'pointer',
        fromPointerDelta: pointerActive,
        samples: dragSamples,
      });
    });

    const commitPointer = () => {
      if (keyboardAdjusting) {
        // Suppress browser's native `change` event fired alongside keyboard arrow keys!
        return;
      }
      if (!dirty && !pointerActive) return;
      const val = Number(input.value);
      const samples = [...dragSamples, { tMs: now(), value: val }];
      pointerActive = false;
      dirty = false;
      dragSamples = [];
      this.updateControl(spec.id, val, {
        commit: true,
        modality: 'pointer',
        samples,
      });
    };

    input.addEventListener('pointerup', commitPointer);
    input.addEventListener('change', commitPointer);

    input.addEventListener('blur', () => {
      if (keyboardAdjusting && dirty) {
        keyboardAdjusting = false;
        dirty = false;
        this.updateControl(spec.id, Number(input.value), {
          commit: true,
          modality: 'keyboard',
        });
      }
    });

    commitBtn.addEventListener('click', (ev: MouseEvent) => {
      const viaKeyboard = ev.detail === 0 || keyboardAdjusting;
      keyboardAdjusting = false;
      pointerActive = false;
      dirty = false;
      this.updateControl(spec.id, Number(input.value), {
        commit: true,
        modality: viaKeyboard ? 'keyboard' : 'pointer',
        samples: viaKeyboard ? undefined : dragSamples,
      });
      dragSamples = [];
    });

    trackWrap.append(input, revealLayer);
    card.append(trackWrap);

    if (spec.kind === 'slider' && spec.ticks && spec.ticks.length > 0) {
      const tickRow = htmlEl('div', { class: 'ls-slider-ticks', 'data-role': 'ticks' });
      for (const tick of spec.ticks) {
        tickRow.append(htmlEl('span', { class: 'ls-slider-tick' }, formatNum(tick)));
      }
      card.append(tickRow);
    }

    card.append(commitBtn);

    const redraw = () => {
      const current = this._values.get(spec.id);
      const val = typeof current === 'number' ? current : spec.value;
      // ALWAYS synchronize DOM input value, attributes, and readout (never drop post-gate snap redraws!).
      input.value = String(val);
      input.setAttribute('aria-valuenow', String(val));
      input.setAttribute('data-value', String(val));
      const unit = spec.kind === 'slider' && spec.unit ? ` ${spec.unit}` : '';
      readoutEl.textContent = `${formatNum(val)}${unit}`;

      const effFeel = this.getEffectiveFeel(spec.id);
      if (effFeel) card.setAttribute('data-effective-feel', effFeel);
      else card.removeAttribute('data-effective-feel');

      const activeBet = this.getActiveBetForControl(spec.id);
      if (activeBet) {
        commitBtn.removeAttribute('hidden');
        card.setAttribute('data-bet-pending', activeBet.betId);
      } else {
        commitBtn.setAttribute('hidden', '');
        card.removeAttribute('data-bet-pending');
      }

      const reveal = this._reveals.get(spec.id);
      if (reveal && reveal.revealed) {
        const span = Math.max(1e-6, spec.max - spec.min);
        const betPct = clamp(((reveal.learnerValue - spec.min) / span) * 100, 0, 100);
        const truthPct = clamp(((reveal.truthValue - spec.min) / span) * 100, 0, 100);
        const loPct = Math.min(betPct, truthPct);
        const widthPct = Math.abs(truthPct - betPct);

        revealLayer.removeAttribute('hidden');
        ghostEl.style.left = `${betPct.toFixed(2)}%`;
        ghostEl.setAttribute('data-bet-value', formatNum(reveal.learnerValue));
        ghostEl.textContent = `${this._labels.prediction} ${formatNum(reveal.learnerValue)}`;

        truthEl.style.left = `${truthPct.toFixed(2)}%`;
        truthEl.setAttribute('data-truth-value', formatNum(reveal.truthValue));
        truthEl.textContent = `${this._labels.answer} ${formatNum(reveal.truthValue)}`;

        gapEl.style.left = `${loPct.toFixed(2)}%`;
        gapEl.style.width = `${widthPct.toFixed(2)}%`;
        gapEl.setAttribute('data-gap', formatNum(reveal.gap));
        gapEl.textContent = `Δ ${formatNum(reveal.gap)}`;
      } else {
        revealLayer.setAttribute('hidden', '');
      }
    };

    this._redrawHooks.set(spec.id, redraw);
  }

  private _buildToggleWidget(
    card: HTMLElement,
    spec: ToggleControlSpec,
    readoutEl: HTMLElement,
  ): void {
    const count = Math.max(1, spec.count ?? 1);
    const group = htmlEl('div', {
      class: 'ls-toggle-group',
      role: 'group',
      'aria-label': spec.label,
    });
    const buttons: HTMLButtonElement[] = [];

    for (let i = 0; i < count; i++) {
      const btn = htmlEl('button', {
        type: 'button',
        class: 'ls-toggle-item',
        'data-index': String(i),
      });
      btn.addEventListener('click', (ev: MouseEvent) => {
        const modality: InputModality = ev.detail === 0 ? 'keyboard' : 'pointer';
        this.flipToggleItem(spec.id, i, modality, true);
      });
      buttons.push(btn);
      group.append(btn);
    }
    card.append(group);

    this._redrawHooks.set(spec.id, () => {
      const val = this._values.get(spec.id) ?? spec.value;
      const arr = Array.isArray(val) ? val : [String(val)];
      for (let i = 0; i < buttons.length; i++) {
        const state = arr[i] ?? spec.states[0];
        buttons[i].textContent = count > 1 ? `#${i + 1}: ${state}` : state;
        buttons[i].setAttribute('data-state', state);
        buttons[i].setAttribute('aria-pressed', String(state !== spec.states[0]));
      }
      readoutEl.textContent = arr.join(' · ');
    });
  }

  private _buildVectorWidget(
    card: HTMLElement,
    spec: VectorControlSpec,
    readoutEl: HTMLElement,
  ): void {
    const SIZE = 160;
    const svg = svgEl('svg', {
      class: 'ls-vector-grid',
      viewBox: `0 0 ${SIZE} ${SIZE}`,
      width: String(SIZE),
      height: String(SIZE),
      tabindex: '0',
      role: 'application',
      'aria-label': `${spec.label} 2D vector`,
    });
    const axisX = svgEl('line', {
      x1: '0',
      y1: String(SIZE / 2),
      x2: String(SIZE),
      y2: String(SIZE / 2),
      class: 'ls-vector-axis',
    });
    const axisY = svgEl('line', {
      x1: String(SIZE / 2),
      y1: '0',
      x2: String(SIZE / 2),
      y2: String(SIZE),
      class: 'ls-vector-axis',
    });
    const shaft = svgEl('line', {
      x1: String(SIZE / 2),
      y1: String(SIZE / 2),
      x2: String(SIZE / 2),
      y2: String(SIZE / 2),
      class: 'ls-vector-shaft',
      'data-role': 'vector-shaft',
    });
    const tip = svgEl('circle', {
      cx: String(SIZE / 2),
      cy: String(SIZE / 2),
      r: '7',
      class: 'ls-vector-tip',
      'data-role': 'vector-tip',
    });
    svg.append(axisX, axisY, shaft, tip);
    card.append(svg);

    const spanX = spec.maxX - spec.minX || 1;
    const spanY = spec.maxY - spec.minY || 1;
    const toSvg = (v: VectorValue) => ({
      sx: ((v.x - spec.minX) / spanX) * SIZE,
      sy: (1 - (v.y - spec.minY) / spanY) * SIZE,
    });
    const fromClient = (clientX: number, clientY: number): VectorValue => {
      const rect = svg.getBoundingClientRect();
      const w = rect.width || SIZE;
      const h = rect.height || SIZE;
      const nx = clamp((clientX - rect.left) / w, 0, 1);
      const ny = clamp(1 - (clientY - rect.top) / h, 0, 1);
      return {
        x: spec.minX + nx * spanX,
        y: spec.minY + ny * spanY,
      };
    };

    let dragging = false;
    let keyboardDirty = false;
    svg.addEventListener('pointerdown', (ev: PointerEvent) => {
      dragging = true;
      const next = fromClient(ev.clientX, ev.clientY);
      this.updateControl(spec.id, next, { commit: false, modality: 'pointer', fromPointerDelta: true });
    });
    svg.addEventListener('pointermove', (ev: PointerEvent) => {
      if (!dragging) return;
      const next = fromClient(ev.clientX, ev.clientY);
      this.updateControl(spec.id, next, { commit: false, modality: 'pointer', fromPointerDelta: true });
    });
    svg.addEventListener('pointerup', (ev: PointerEvent) => {
      if (!dragging) return;
      dragging = false;
      const next = fromClient(ev.clientX, ev.clientY);
      this.updateControl(spec.id, next, { commit: true, modality: 'pointer' });
    });
    svg.addEventListener('keydown', (ev: KeyboardEvent) => {
      const cur = (this._values.get(spec.id) as VectorValue | undefined) ?? spec.value;
      const step = spec.step ?? Math.max(0.1, spanX / 20);
      if (ev.key === 'ArrowRight' || ev.key === 'ArrowLeft' || ev.key === 'ArrowUp' || ev.key === 'ArrowDown') {
        ev.preventDefault();
        keyboardDirty = true;
        const dx = ev.key === 'ArrowRight' ? step : ev.key === 'ArrowLeft' ? -step : 0;
        const dy = ev.key === 'ArrowUp' ? step : ev.key === 'ArrowDown' ? -step : 0;
        this.updateControl(
          spec.id,
          { x: cur.x + dx, y: cur.y + dy },
          { commit: false, modality: 'keyboard' },
        );
      } else if (ev.key === 'Enter') {
        ev.preventDefault();
        keyboardDirty = false;
        this.updateControl(spec.id, cur, { commit: true, modality: 'keyboard' });
      }
    });
    svg.addEventListener('blur', () => {
      if (keyboardDirty) {
        keyboardDirty = false;
        const cur = (this._values.get(spec.id) as VectorValue | undefined) ?? spec.value;
        this.updateControl(spec.id, cur, { commit: true, modality: 'keyboard' });
      }
    });

    this._redrawHooks.set(spec.id, () => {
      const cur = (this._values.get(spec.id) as VectorValue | undefined) ?? spec.value;
      const origin = toSvg({ x: clamp(0, spec.minX, spec.maxX), y: clamp(0, spec.minY, spec.maxY) });
      const pt = toSvg(cur);
      shaft.setAttribute('x1', origin.sx.toFixed(1));
      shaft.setAttribute('y1', origin.sy.toFixed(1));
      shaft.setAttribute('x2', pt.sx.toFixed(1));
      shaft.setAttribute('y2', pt.sy.toFixed(1));
      tip.setAttribute('cx', pt.sx.toFixed(1));
      tip.setAttribute('cy', pt.sy.toFixed(1));
      readoutEl.textContent = `(${formatNum(cur.x)}, ${formatNum(cur.y)})`;
    });
  }

  private _buildTokenWidget(
    card: HTMLElement,
    spec: TokenControlSpec,
    readoutEl: HTMLElement,
  ): void {
    const board = htmlEl('div', {
      class: 'ls-token-board',
      role: 'radiogroup',
      'aria-label': spec.label,
    });
    const slotBtns: HTMLButtonElement[] = [];

    for (const slot of spec.slots) {
      const btn = htmlEl(
        'button',
        {
          type: 'button',
          class: 'ls-token-slot',
          role: 'radio',
          'data-slot': slot,
        },
        slot,
      );
      btn.addEventListener('click', (ev: MouseEvent) => {
        const modality: InputModality = ev.detail === 0 ? 'keyboard' : 'pointer';
        this.updateControl(spec.id, slot, { commit: true, modality });
      });
      slotBtns.push(btn);
      board.append(btn);
    }
    card.append(board);

    this._redrawHooks.set(spec.id, () => {
      const cur = String(this._values.get(spec.id) ?? spec.value);
      for (const btn of slotBtns) {
        const active = btn.getAttribute('data-slot') === cur;
        btn.setAttribute('aria-checked', String(active));
        btn.setAttribute('data-occupied', String(active));
      }
      readoutEl.textContent = cur;
    });
  }

  private _buildRuleWidget(
    card: HTMLElement,
    spec: RuleControlSpec,
    readoutEl: HTMLElement,
  ): void {
    const badge = htmlEl('div', { class: 'ls-rule-status', 'data-role': 'rule-status' }, '');
    card.append(badge);

    this._redrawHooks.set(spec.id, () => {
      const res = (this._values.get(spec.id) as RuleEvalResult | undefined) ?? {
        satisfied: false,
        impossible: false,
      };
      const state = res.impossible ? 'impossible' : res.satisfied ? 'satisfied' : 'pending';
      card.setAttribute('data-rule-state', state);
      badge.textContent = res.reason ?? state;
      readoutEl.textContent = state;
    });
  }

  private _applyNow(op: ControlGateOp): void {
    this._applied.push(op);

    if (op.op === 'control') {
      this._specs.set(op.spec.id, op.spec);
      if (op.spec.kind === 'rule') {
        const res = op.spec.evaluate(this.getAllValues());
        this._values.set(op.spec.id, res);
      } else {
        this._values.set(op.spec.id, this._cloneValue(op.spec.value));
      }
      this._reevaluateRules();
      this._triggerRedraw(op.spec.id);
    } else if (op.op === 'bet_gate') {
      this._bets.set(op.betId, {
        betId: op.betId,
        targetControlId: op.targetControlId,
        prompt: op.prompt,
        hiddenTruth: op.hiddenTruth,
        resolved: false,
      });
      this._triggerRedraw(op.targetControlId);
    } else if (op.op === 'set') {
      this._values.set(op.controlId, this._cloneValue(op.value));
      this._reevaluateRules();
      // Guaranteed redraw even when post-gate `set` snaps `value` to truth!
      this._triggerRedraw(op.controlId);
    } else if (op.op === 'note_text') {
      this._notes.set(op.id, op.text);
    }
  }

  private _tryResolveBet(
    controlId: string,
    learnerRaw: ControlValue,
    modality: InputModality,
    kinematics?: PointerKinematics,
  ): BetRevealState | undefined {
    let matched: InternalBetGate | null = null;
    for (const bet of this._bets.values()) {
      if (!bet.resolved && bet.targetControlId === controlId) {
        matched = bet;
        break;
      }
    }
    if (!matched) return undefined;

    matched.resolved = true;
    const learnerValue = typeof learnerRaw === 'number' ? learnerRaw : Number(learnerRaw) || 0;
    const truthValue = matched.hiddenTruth;
    const gap = Math.round(Math.abs(learnerValue - truthValue) * 1000) / 1000;

    const reveal: BetRevealState = {
      betId: matched.betId,
      targetControlId: controlId,
      learnerValue,
      truthValue,
      gap,
      revealed: true,
      modality,
      kinematics,
    };
    this._reveals.set(controlId, reveal);

    // Flush queued post-gate ops into `_applied` until the next gate (if any).
    while (this._postGateQueue.length > 0 && !this.hasUnresolvedGate()) {
      const next = this._postGateQueue.shift()!;
      this._applyNow(next);
    }
    // Always redraw target control so ghost bet + truth + gap bracket & any snapped `set` value render!
    this._triggerRedraw(controlId);
    return reveal;
  }

  private _reevaluateRules(): void {
    const snapshot = this.getAllValues();
    for (const spec of this._specs.values()) {
      if (spec.kind === 'rule') {
        const res = spec.evaluate(snapshot);
        this._values.set(spec.id, res);
        this._triggerRedraw(spec.id);
      }
    }
  }

  private _triggerRedraw(controlId: string): void {
    const hook = this._redrawHooks.get(controlId);
    if (hook) {
      hook();
    }
    this._redrawCounts.set(controlId, (this._redrawCounts.get(controlId) ?? 0) + 1);
  }

  private _cloneValue(v: ControlValue): ControlValue {
    if (Array.isArray(v)) return [...v];
    if (v && typeof v === 'object') return { ...v };
    return v;
  }
}
