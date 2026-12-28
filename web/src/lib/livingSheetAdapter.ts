/**
 * Pure adapter converting streaming/RPC `liveStageOps` deltas into `<LivingSheet />` props.
 *
 * Security & correctness invariants:
 * - Pure data transformation: ZERO DOM mutation, ZERO `innerHTML`, ZERO `eval`, ZERO `new Function`.
 * - Shader specs (`@shader.*`, `field`, `shader`, `wgsl`, `glsl`, `express` with shader form)
 *   ALWAYS map to real `FieldShaderSpec` objects rendered by `FieldShaderRenderer` — NEVER
 *   downgraded to a fake text-chip card.
 * - Pre-reveal safety: hidden `lie` marks NEVER leak `why` rationales into card bodies.
 */

import type { SemanticFeel } from '../../../runtime/src/living-sheet/audio_clock.ts';
import type {
  ControlGateOp,
  ControlSpec,
  ControlValue,
  RuleEvalResult,
  VectorValue,
} from '../../../runtime/src/living-sheet/controls.ts';
import type {
  FieldShaderSpec,
  UniformBlockLayout,
  UniformFieldSpec,
  UniformFieldType,
} from '../../../runtime/src/living-sheet/shader.ts';
import { stageDeltaIdentity } from '../../../runtime/src/stageSignature.ts';
import { parseSafeSvg } from '../../../runtime/src/svgSafe.ts';
import type {
  LiveSheetOpItem,
  PinnedStudyKitArtifact,
} from '../components/LivingSheet';
import type { ExplainerDetail } from '../types';

export interface AdaptedLivingSheet {
  sheetId: string;
  title: string;
  liveOps: LiveSheetOpItem[];
  controlOps: ControlGateOp[];
  fields: FieldShaderSpec[];
  durationMs: number;
  maxBeat: number;
  hasBetGate: boolean;
  /** True only when the sheet explicitly carries narration/beat cues or multi-step playback. */
  hasTimeline: boolean;
}

const DEFAULT_DURATION_MS = 12_000;
const DEFAULT_MAX_BEAT = 4;
const VALID_FEELS = new Set<SemanticFeel>(['heavy', 'sticky', 'snap', 'detent']);
const VALID_UNIFORM_TYPES = new Set<UniformFieldType>([
  'f32',
  'i32',
  'u32',
  'vec2',
  'vec3',
  'vec4',
]);

function isRecord(v: unknown): v is Record<string, unknown> {
  return Boolean(v && typeof v === 'object' && !Array.isArray(v));
}

function asString(v: unknown): string | undefined {
  return typeof v === 'string' && v.trim() !== '' ? v : undefined;
}

const SVG_CACHE_MAX = 64;
const svgCache = new Map<string, string | null>();

/** `raw` with everything outside the allowlist removed, or null when nothing safe can be drawn. */
function safeSvgMarkup(raw: string): string | null {
  // Without a DOM nothing can draw the markup either; every webview has one.
  if (typeof DOMParser !== 'function') return raw;
  let clean = svgCache.get(raw);
  if (clean === undefined) {
    // Cached because the adapter runs again on every delta.
    const root = parseSafeSvg(raw);
    clean = root ? new XMLSerializer().serializeToString(root) : null;
    if (svgCache.size >= SVG_CACHE_MAX) svgCache.delete(svgCache.keys().next().value!);
    svgCache.set(raw, clean);
  }
  return clean;
}

function asFiniteNumber(v: unknown): number | undefined {
  return typeof v === 'number' && Number.isFinite(v) ? v : undefined;
}

function parseFeel(v: unknown): SemanticFeel | undefined {
  return typeof v === 'string' && VALID_FEELS.has(v as SemanticFeel)
    ? (v as SemanticFeel)
    : undefined;
}

function parseTruthClass(raw: unknown): 'class_a' | 'class_b' | undefined {
  if (typeof raw !== 'string') return undefined;
  const norm = raw.trim().toLowerCase();
  if (norm === 'class_a' || norm === 'class-a' || norm === 'a') return 'class_a';
  if (norm === 'class_b' || norm === 'class-b' || norm === 'b') return 'class_b';
  return undefined;
}

function parseCoords(op: Record<string, unknown>): { x?: number; y?: number } {
  const directX = asFiniteNumber(op.x);
  const directY = asFiniteNumber(op.y);
  if (directX !== undefined || directY !== undefined) {
    return { x: directX, y: directY };
  }
  const place = isRecord(op.place) ? op.place : undefined;
  if (place && place.at === 'local') {
    return { x: asFiniteNumber(place.x), y: asFiniteNumber(place.y) };
  }
  return {};
}

function parseParamsMap(raw: unknown): Record<string, number> | undefined {
  if (Array.isArray(raw)) {
    const out: Record<string, number> = {};
    let count = 0;
    for (const entry of raw) {
      if (Array.isArray(entry) && typeof entry[0] === 'string' && typeof entry[1] === 'number' && Number.isFinite(entry[1])) {
        out[entry[0]] = entry[1];
        count += 1;
      }
    }
    return count > 0 ? out : undefined;
  }
  if (isRecord(raw)) {
    const out: Record<string, number> = {};
    let count = 0;
    for (const [k, v] of Object.entries(raw)) {
      if (typeof v === 'number' && Number.isFinite(v)) {
        out[k] = v;
        count += 1;
      }
    }
    return count > 0 ? out : undefined;
  }
  return undefined;
}

function parseDomain(raw: unknown): FieldShaderSpec['domain'] | undefined {
  if (!isRecord(raw)) return undefined;
  const minX = asFiniteNumber(raw.minX);
  const maxX = asFiniteNumber(raw.maxX);
  const minY = asFiniteNumber(raw.minY);
  const maxY = asFiniteNumber(raw.maxY);
  if (minX === undefined || maxX === undefined || minY === undefined || maxY === undefined) {
    return undefined;
  }
  return { minX, maxX, minY, maxY };
}

function parseUniformBlocks(raw: unknown): UniformBlockLayout[] | undefined {
  if (!Array.isArray(raw)) return undefined;
  const blocks: UniformBlockLayout[] = [];
  for (const item of raw) {
    if (!isRecord(item)) continue;
    const name = asString(item.name);
    const binding = asFiniteNumber(item.binding);
    const byteSize = asFiniteNumber(item.byteSize);
    if (!name || binding === undefined || byteSize === undefined || !Array.isArray(item.fields)) continue;
    const fields: UniformFieldSpec[] = [];
    for (const f of item.fields) {
      if (!isRecord(f)) continue;
      const fname = asString(f.name);
      const offset = asFiniteNumber(f.offset);
      const size = asFiniteNumber(f.size);
      const type = typeof f.type === 'string' && VALID_UNIFORM_TYPES.has(f.type as UniformFieldType)
        ? (f.type as UniformFieldType)
        : undefined;
      if (!fname || offset === undefined || size === undefined || !type) continue;
      fields.push({ name: fname, offset, size, type });
    }
    blocks.push({
      name,
      binding,
      group: asFiniteNumber(item.group),
      byteSize,
      fields,
    });
  }
  return blocks.length > 0 ? blocks : undefined;
}

function isShaderForm(form?: string): boolean {
  if (!form) return false;
  const norm = form.trim().toLowerCase();
  return norm === 'shader' || norm === 'field' || norm.startsWith('@shader') || norm.startsWith('shader.');
}

function looksLikeWgslSource(source?: string): boolean {
  if (!source) return false;
  return /@(?:fragment|vertex|compute|group|binding|shader)\b/.test(source) || /\bfn\s+(?:fs_main|vs_main|main)\s*\(/.test(source);
}

function isShaderOp(op: Record<string, unknown>, opName: string): boolean {
  const norm = opName.toLowerCase();
  // Stage emits `{ op: "form", form: "shader.wave" }` as a block-switch marker before the
  // actual `{ op: "field", id: "wave.field", expr: ... }` op. Never mint a duplicate empty field!
  if (norm === 'form') {
    return false;
  }
  if (norm === 'field' || norm === 'shader' || norm.startsWith('@shader') || norm.startsWith('shader.')) {
    return true;
  }
  const kind = asString(op.kind)?.toLowerCase();
  if (kind === 'field' || kind === 'shader' || (kind && kind.startsWith('@shader'))) {
    return true;
  }
  if (isShaderForm(asString(op.form))) {
    return true;
  }
  if (asString(op.wgsl) || asString(op.glsl) || Array.isArray(op.uniformBlocks)) {
    return true;
  }
  if (norm === 'express' && looksLikeWgslSource(asString(op.source))) {
    return true;
  }
  return false;
}

/**
 * Strips raw machine/developer labels (`SVG (180x180)`, `Mermaid: flowchart LR`, raw LaTeX,
 * `math.eq1`, `wave.field`) so learner-facing headings only show genuine human titles.
 */
function humanizeVisualLabel(rawLabel: string | undefined, id: string, svgKind?: 'math' | 'diagram' | 'plot' | 'svg'): string {
  const trimmed = (rawLabel ?? '').trim();
  if (!trimmed) return '';
  if (trimmed === id) return '';
  if (svgKind === 'math' && (trimmed.includes('\\') || /^[a-zA-Z0-9_^+\-*/=().\s{}]+$/.test(trimmed) && /[=^\\_]/.test(trimmed))) {
    return '';
  }
  if (
    /^(?:SVG\s*\(\d+\s*[x×]\s*\d+\)|Mermaid:\s*[\w\s-]+|Vega-Lite|field-\d+|wave\.field|math\.eq\d+|mermaid\.diagram|svg\.graphic|plot\.\w+)$/i.test(
      trimmed,
    )
  ) {
    return '';
  }
  return trimmed;
}

function inferSvgKind(id: string, rawLabel: string | undefined, rawSvg: string): 'math' | 'diagram' | 'plot' | 'svg' {
  const lowId = id.toLowerCase();
  const lowLabel = (rawLabel ?? '').toLowerCase();
  if (lowId.startsWith('math.') || lowLabel.includes('\\frac') || lowLabel.includes('\\sqrt') || lowLabel.includes('\\sum') || rawSvg.includes('ratex')) {
    return 'math';
  }
  if (lowId.startsWith('mermaid.') || lowLabel.startsWith('mermaid:')) {
    return 'diagram';
  }
  if (lowId.startsWith('plot.')) {
    return 'plot';
  }
  return 'svg';
}

function buildFieldSpec(op: Record<string, unknown>, fallbackId: string): FieldShaderSpec {
  const id = asString(op.id) ?? asString(op.target) ?? fallbackId;
  const source = asString(op.source);
  const wgsl = asString(op.wgsl) ?? (looksLikeWgslSource(source) ? source : undefined);
  const glsl = asString(op.glsl);
  const expr = asString(op.expr) ?? (!wgsl && !glsl && source && !source.includes('\n') ? source : undefined);
  const uniformBlocks = parseUniformBlocks(op.uniformBlocks ?? op.uniform_blocks);
  const params = parseParamsMap(op.params);
  const domain = parseDomain(op.domain);

  return {
    id,
    ...(wgsl ? { wgsl } : {}),
    ...(glsl ? { glsl } : {}),
    ...(expr ? { expr } : {}),
    ...(uniformBlocks ? { uniformBlocks } : {}),
    ...(params ? { params } : {}),
    ...(domain ? { domain } : {}),
  };
}

function buildSafeRuleEvaluator(op: Record<string, unknown>): (values: Readonly<Record<string, ControlValue>>) => RuleEvalResult {
  if (typeof op.evaluate === 'function') {
    return op.evaluate as (values: Readonly<Record<string, ControlValue>>) => RuleEvalResult;
  }
  const targetId = asString(op.targetId) ?? asString(op.target) ?? asString(op.param);
  const expectedEquals = op.equals;
  const minVal = asFiniteNumber(op.min);
  const maxVal = asFiniteNumber(op.max);
  const forceImpossible = op.impossible === true;
  const reason = asString(op.reason);

  return (values) => {
    if (forceImpossible) {
      return { satisfied: false, impossible: true, reason: reason ?? 'Invariant cannot be satisfied.' };
    }
    if (!targetId || !(targetId in values)) {
      return { satisfied: false, impossible: false, reason };
    }
    const current = values[targetId];
    if (expectedEquals !== undefined) {
      const ok = Array.isArray(expectedEquals) && Array.isArray(current)
        ? expectedEquals.length === current.length && expectedEquals.every((v, idx) => v === current[idx])
        : current === expectedEquals;
      return { satisfied: ok, impossible: false, reason: ok ? undefined : reason };
    }
    if (typeof current === 'number') {
      const aboveMin = minVal === undefined || current >= minVal;
      const belowMax = maxVal === undefined || current <= maxVal;
      const ok = aboveMin && belowMax;
      return { satisfied: ok, impossible: false, reason: ok ? undefined : reason };
    }
    return { satisfied: Boolean(current), impossible: false, reason };
  };
}

function buildControlSpec(op: Record<string, unknown>, kindHint: string, fallbackId: string): ControlSpec | null {
  const kind = (asString(op.kind) ?? kindHint).toLowerCase();
  const id = asString(op.id) ?? fallbackId;
  const param = asString(op.param) ?? id;
  const label = asString(op.label) ?? id;
  const feel = parseFeel(op.feel);

  if (kind === 'handle') {
    const min = asFiniteNumber(op.min) ?? 0;
    const max = asFiniteNumber(op.max) ?? 10;
    const value = asFiniteNumber(op.value) ?? asFiniteNumber(op.start) ?? min;
    const step = asFiniteNumber(op.step);
    const detent = asFiniteNumber(op.detent);
    return {
      kind: 'handle',
      id,
      param,
      label,
      min,
      max,
      value,
      ...(step !== undefined ? { step } : {}),
      ...(detent !== undefined ? { detent } : {}),
      ...(feel ? { feel } : {}),
    };
  }

  if (kind === 'slider') {
    const min = asFiniteNumber(op.min) ?? 0;
    const max = asFiniteNumber(op.max) ?? 100;
    const value = asFiniteNumber(op.value) ?? asFiniteNumber(op.start) ?? min;
    const step = asFiniteNumber(op.step);
    const detent = asFiniteNumber(op.detent);
    const unit = asString(op.unit);
    const ticks = Array.isArray(op.ticks)
      ? op.ticks.filter((n): n is number => typeof n === 'number' && Number.isFinite(n))
      : undefined;
    return {
      kind: 'slider',
      id,
      param,
      label,
      min,
      max,
      value,
      ...(step !== undefined ? { step } : {}),
      ...(unit ? { unit } : {}),
      ...(ticks && ticks.length ? { ticks } : {}),
      ...(detent !== undefined ? { detent } : {}),
      ...(feel ? { feel } : {}),
    };
  }

  if (kind === 'toggle') {
    const states = Array.isArray(op.states)
      ? op.states.filter((s): s is string => typeof s === 'string' && s.length > 0)
      : ['off', 'on'];
    const safeStates = states.length > 0 ? states : ['off', 'on'];
    const count = asFiniteNumber(op.count);
    let value: string | string[];
    if (Array.isArray(op.value)) {
      value = op.value.map((v) => String(v));
    } else if (typeof op.value === 'string') {
      value = op.value;
    } else if (count && count > 1) {
      value = Array.from({ length: Math.round(count) }, () => safeStates[0]!);
    } else {
      value = safeStates[0]!;
    }
    return {
      kind: 'toggle',
      id,
      param,
      label,
      states: safeStates,
      ...(count && count > 1 ? { count: Math.round(count) } : {}),
      value,
      ...(feel ? { feel } : {}),
    };
  }

  if (kind === 'vector') {
    const minX = asFiniteNumber(op.minX) ?? -5;
    const maxX = asFiniteNumber(op.maxX) ?? 5;
    const minY = asFiniteNumber(op.minY) ?? -5;
    const maxY = asFiniteNumber(op.maxY) ?? 5;
    const step = asFiniteNumber(op.step);
    const rawVal = isRecord(op.value) ? op.value : undefined;
    const value: VectorValue = {
      x: asFiniteNumber(rawVal?.x) ?? asFiniteNumber(op.x) ?? 0,
      y: asFiniteNumber(rawVal?.y) ?? asFiniteNumber(op.y) ?? 0,
    };
    const rawDetent = isRecord(op.detent) ? op.detent : undefined;
    const detent =
      rawDetent && asFiniteNumber(rawDetent.x) !== undefined && asFiniteNumber(rawDetent.y) !== undefined
        ? { x: rawDetent.x as number, y: rawDetent.y as number }
        : undefined;
    return {
      kind: 'vector',
      id,
      param,
      label,
      minX,
      maxX,
      minY,
      maxY,
      value,
      ...(step !== undefined ? { step } : {}),
      ...(detent ? { detent } : {}),
      ...(feel ? { feel } : {}),
    };
  }

  if (kind === 'token') {
    const slots = Array.isArray(op.slots)
      ? op.slots.filter((s): s is string => typeof s === 'string' && s.length > 0)
      : ['slot-1', 'slot-2'];
    const safeSlots = slots.length > 0 ? slots : ['slot-1'];
    const value = asString(op.value) ?? safeSlots[0]!;
    const pos = isRecord(op.position) && asFiniteNumber(op.position.x) !== undefined && asFiniteNumber(op.position.y) !== undefined
      ? { x: op.position.x as number, y: op.position.y as number }
      : undefined;
    return {
      kind: 'token',
      id,
      param,
      label,
      slots: safeSlots,
      value,
      ...(pos ? { position: pos } : {}),
      ...(feel ? { feel } : {}),
    };
  }

  if (kind === 'rule') {
    const rawRuleKind = asString(op.ruleKind ?? op.rule_kind);
    const ruleKind =
      rawRuleKind === 'win' || rawRuleKind === 'impossibility' ? rawRuleKind : 'constraint';
    return {
      kind: 'rule',
      id,
      param,
      label,
      ruleKind,
      ...(feel ? { feel } : {}),
      evaluate: buildSafeRuleEvaluator(op),
    };
  }

  return null;
}

/** The gate op a board is written with now, then the names saved boards still use. */
const PREDICTION_GATES = new Set(['prediction_gate', 'prediction', 'bet_gate', 'bet']);
const PREDICTION_WAITS = new Set(['prediction', 'predict', 'guess', 'bet']);
const CONTROL_KINDS = new Set(['handle', 'slider', 'toggle', 'vector', 'token', 'rule']);

function extractOpsFromDelta(delta: Record<string, unknown>): Record<string, unknown>[] {
  if (Array.isArray(delta.ops)) {
    return delta.ops.filter(isRecord);
  }
  if (typeof delta.op === 'string' || typeof delta.type === 'string') {
    return [delta];
  }
  return [];
}

/**
 * Purely converts an ordered list of `liveStageOps` deltas into `LivingSheetProps` fields.
 */
export function adaptLiveStageOps(
  deltas: readonly Record<string, unknown>[],
  defaults?: { sheetId?: string; title?: string },
): AdaptedLivingSheet {
  let sheetId = defaults?.sheetId ?? 'live-sheet';
  let title = defaults?.title ?? 'Living Sheet';
  let durationMs = DEFAULT_DURATION_MS;
  let explicitDuration = false;
  let maxCueMs = 0;
  let maxBeat = 0;
  let hasBetGate = false;

  const liveOpOrder: string[] = [];
  const liveOpMap = new Map<string, LiveSheetOpItem>();
  const fieldOrder: string[] = [];
  const fieldMap = new Map<string, FieldShaderSpec>();
  const controlOps: ControlGateOp[] = [];
  const controlIds = new Set<string>();
  let lastNumericControlId: string | null = null;
  let autoCounter = 0;

  const upsertLiveOp = (item: LiveSheetOpItem, merge: boolean) => {
    const existing = liveOpMap.get(item.id);
    if (existing && merge) {
      liveOpMap.set(item.id, {
        ...existing,
        ...(item.label ? { label: item.label } : {}),
        ...(item.altLabel ? { altLabel: item.altLabel } : {}),
        ...(item.svgKind ? { svgKind: item.svgKind } : {}),
        ...(item.body !== undefined ? { body: item.body } : {}),
        ...(item.svgDataUri !== undefined ? { svgDataUri: item.svgDataUri } : {}),
        ...(item.width !== undefined ? { width: item.width } : {}),
        ...(item.height !== undefined ? { height: item.height } : {}),
        ...(item.truthClass ? { truthClass: item.truthClass } : {}),
        ...(item.x !== undefined ? { x: item.x } : {}),
        ...(item.y !== undefined ? { y: item.y } : {}),
      });
      return;
    }
    if (!existing) liveOpOrder.push(item.id);
    liveOpMap.set(item.id, item);
  };

  const upsertField = (spec: FieldShaderSpec, merge: boolean) => {
    const existing = fieldMap.get(spec.id);
    if (existing && merge) {
      fieldMap.set(spec.id, {
        ...existing,
        ...spec,
        params: spec.params ? { ...(existing.params ?? {}), ...spec.params } : existing.params,
      });
      return;
    }
    if (!existing) fieldOrder.push(spec.id);
    fieldMap.set(spec.id, spec);
  };

  const removeById = (id: string) => {
    if (liveOpMap.delete(id)) {
      const idx = liveOpOrder.indexOf(id);
      if (idx >= 0) liveOpOrder.splice(idx, 1);
    }
    if (fieldMap.delete(id)) {
      const idx = fieldOrder.indexOf(id);
      if (idx >= 0) fieldOrder.splice(idx, 1);
    }
  };

  let activeStageId: string | null = null;
  const seenSeq = new Map<string, string>();

  const clearDrawn = () => {
    liveOpOrder.length = 0;
    liveOpMap.clear();
    fieldOrder.length = 0;
    fieldMap.clear();
    controlOps.length = 0;
    controlIds.clear();
    lastNumericControlId = null;
    hasBetGate = false;
  };

  const resetAll = () => {
    clearDrawn();
    maxBeat = 0;
    maxCueMs = 0;
    durationMs = DEFAULT_DURATION_MS;
    explicitDuration = false;
    seenSeq.clear();
  };

  for (const delta of deltas) {
    if (!isRecord(delta)) continue;

    if (delta.refused === true) {
      resetAll();
      activeStageId = null;
      continue;
    }

    const dSheet = asString(delta.sheetId) ?? asString(delta.stageId) ?? asString(delta.stage_id);
    const ops = extractOpsFromDelta(delta);
    const seq = asFiniteNumber(delta.seq);
    const frame = asString(delta.frame) ?? '';
    const sidForKey = dSheet ?? activeStageId ?? '';
    const ident = stageDeltaIdentity(sidForKey, seq, frame, ops);
    if (ident) {
      const prevSig = seenSeq.get(ident.seqKey);
      if (prevSig !== undefined) {
        if (prevSig === ident.opsSig) continue;
        resetAll();
      } else if (dSheet && activeStageId && dSheet !== activeStageId) {
        resetAll();
      }
      seenSeq.set(ident.seqKey, ident.opsSig);
    } else if (dSheet && activeStageId && dSheet !== activeStageId) {
      resetAll();
    }

    if (dSheet) {
      activeStageId = dSheet;
      sheetId = dSheet;
    }
    const dTitle = asString(delta.title);
    if (dTitle) title = dTitle;
    const dDur = asFiniteNumber(delta.durationMs ?? delta.duration_ms);
    if (dDur !== undefined && dDur > 0) {
      durationMs = Math.max(durationMs, dDur);
      explicitDuration = true;
    }
    const dMaxBeat = asFiniteNumber(delta.maxBeat ?? delta.max_beat);
    if (dMaxBeat !== undefined && dMaxBeat > maxBeat) {
      maxBeat = Math.round(dMaxBeat);
    }

    for (const op of ops) {
      const opName = (asString(op.op) ?? asString(op.type) ?? '').trim();
      const norm = opName.toLowerCase();
      const step = asFiniteNumber(op.step);

      if (norm === 'clear') {
        clearDrawn();
        continue;
      }

      if (norm === 'scene') {
        // A later scene in the same stage may clear what is drawn while preserving seen seqs and beats.
        if (liveOpOrder.length > 0 || fieldOrder.length > 0 || controlOps.length > 0) {
          clearDrawn();
        }
        const sceneTitle = asString(op.title);
        if (sceneTitle) title = sceneTitle;
        const sceneId = asString(op.sheetId) ?? asString(op.id);
        if (sceneId) sheetId = sceneId;
        continue;
      }

      if (norm === 'drop' || norm === 'stage.remove' || norm === 'remove') {
        const targetId = asString(op.id) ?? asString(op.target);
        if (targetId) removeById(targetId);
        continue;
      }

      // 1. Shader fields — ALWAYS produce a real FieldShaderSpec, NEVER a text-chip fallback.
      if (isShaderOp(op, opName)) {
        const fallbackId = `field-${++autoCounter}`;
        const spec = buildFieldSpec(op, fallbackId);
        upsertField(spec, norm === 'stage.update' || norm === 'stage.patch');
        continue;
      }

      // 2. Direct ControlGateOp forms (`control`, `prediction_gate` and its saved alias `bet_gate`, `set`, `note_text`).
      if (norm === 'control' && isRecord(op.spec)) {
        const specKind = asString(op.spec.kind) ?? '';
        const spec = buildControlSpec(op.spec, specKind, `ctrl-${++autoCounter}`);
        if (spec) {
          controlOps.push({ op: 'control', spec, ...(step !== undefined ? { step } : {}) });
          controlIds.add(spec.id);
          if (spec.kind === 'handle' || spec.kind === 'slider') lastNumericControlId = spec.id;
        }
        continue;
      }

      if (PREDICTION_GATES.has(norm)) {
        const targetControlId =
          asString(op.targetControlId) ??
          asString(op.target_control_id) ??
          asString(op.target) ??
          asString(op.controlId) ??
          lastNumericControlId;
        const hiddenTruth =
          asFiniteNumber(op.hiddenTruth) ??
          asFiniteNumber(op.hidden_truth) ??
          asFiniteNumber(op.truth) ??
          asFiniteNumber(op.answer);
        hasBetGate = true;
        if (targetControlId && hiddenTruth !== undefined) {
          controlOps.push({
            op: 'bet_gate',
            betId: asString(op.betId) ?? asString(op.bet_id) ?? asString(op.id) ?? `bet-${++autoCounter}`,
            targetControlId,
            prompt: asString(op.prompt) ?? 'Make your prediction',
            hiddenTruth,
            ...(step !== undefined ? { step } : {}),
          });
        }
        continue;
      }

      if (norm === 'set') {
        const controlId = asString(op.controlId) ?? asString(op.control_id) ?? asString(op.id);
        if (controlId && op.value !== undefined) {
          controlOps.push({
            op: 'set',
            controlId,
            value: op.value as ControlValue,
            ...(step !== undefined ? { step } : {}),
          });
        }
        continue;
      }

      if (norm === 'note_text') {
        const id = asString(op.id) ?? `note-${++autoCounter}`;
        const text = asString(op.text) ?? '';
        controlOps.push({ op: 'note_text', id, text, ...(step !== undefined ? { step } : {}) });
        continue;
      }

      // 3. Flat interactive control primitives (`handle`, `slider`, `toggle`, `vector`, `token`, `rule`).
      const explicitKind = asString(op.kind)?.toLowerCase();
      if (CONTROL_KINDS.has(norm) || (explicitKind && CONTROL_KINDS.has(explicitKind) && (norm === 'stage.add' || norm === 'put' || norm === 'express'))) {
        const kindHint = CONTROL_KINDS.has(norm) ? norm : explicitKind!;
        const spec = buildControlSpec(op, kindHint, `${kindHint}-${++autoCounter}`);
        if (spec) {
          controlOps.push({ op: 'control', spec, ...(step !== undefined ? { step } : {}) });
          controlIds.add(spec.id);
          if (spec.kind === 'handle' || spec.kind === 'slider') lastNumericControlId = spec.id;
        }
        continue;
      }

      // 4. Beats, gates, audio/haptic cues, and narration timeline timing.
      if (norm === 'beat' || norm === 'gate') {
        const n = asFiniteNumber(op.n) ?? asFiniteNumber(op.beat);
        if (n !== undefined && n > maxBeat) maxBeat = Math.round(n);
        const wait = asString(op.wait)?.toLowerCase();
        const predicts = wait !== undefined && PREDICTION_WAITS.has(wait);
        if (predicts || wait === 'lie') {
          hasBetGate = true;
          const targetControlId =
            asString(op.targetControlId) ??
            asString(op.target) ??
            asString(op.controlId) ??
            lastNumericControlId;
          const hiddenTruth =
            asFiniteNumber(op.hiddenTruth) ??
            asFiniteNumber(op.answer) ??
            asFiniteNumber(op.truth);
          if (predicts && targetControlId && hiddenTruth !== undefined) {
            controlOps.push({
              op: 'bet_gate',
              betId: asString(op.betId) ?? `bet-beat-${n ?? ++autoCounter}`,
              targetControlId,
              prompt: asString(op.prompt) ?? 'Make your prediction',
              hiddenTruth,
            });
          }
        }
        continue;
      }

      if (norm === 'note') {
        const atMs = asFiniteNumber(op.atMs ?? op.at_ms) ?? 0;
        const durMs = asFiniteNumber(op.durMs ?? op.dur_ms) ?? 200;
        maxCueMs = Math.max(maxCueMs, atMs + durMs);
        continue;
      }

      if (norm === 'pulse') {
        const atMs = asFiniteNumber(op.atMs ?? op.at_ms) ?? 0;
        maxCueMs = Math.max(maxCueMs, atMs + 300);
        continue;
      }

      if (norm === 'say') {
        if (isRecord(op.marks)) {
          for (const mark of Object.values(op.marks)) {
            if (typeof mark === 'number' && Number.isFinite(mark)) {
              maxCueMs = Math.max(maxCueMs, mark);
            } else if (isRecord(mark)) {
              const end = asFiniteNumber(mark.endMs) ?? asFiniteNumber(mark.startMs);
              if (end !== undefined) maxCueMs = Math.max(maxCueMs, end);
            }
          }
        }
        continue;
      }

      // 5. Patch/update existing field or control before falling back to liveOp card.
      if (norm === 'stage.update' || norm === 'stage.patch') {
        const targetId = asString(op.id) ?? asString(op.target);
        if (targetId && fieldMap.has(targetId)) {
          upsertField(buildFieldSpec({ ...op, id: targetId }, targetId), true);
          continue;
        }
        if (targetId && controlIds.has(targetId) && op.value !== undefined) {
          controlOps.push({ op: 'set', controlId: targetId, value: op.value as ControlValue });
          continue;
        }
        if (targetId) {
          const coords = parseCoords(op);
          const truthClass = parseTruthClass(op.truthClass ?? op.truth_class);
          upsertLiveOp(
            {
              id: targetId,
              label: asString(op.label) ?? asString(op.title) ?? liveOpMap.get(targetId)?.label ?? targetId,
              ...(asString(op.body) !== undefined || asString(op.text) !== undefined || asString(op.source) !== undefined
                ? { body: asString(op.body) ?? asString(op.text) ?? asString(op.source) }
                : {}),
              ...(truthClass ? { truthClass } : {}),
              ...coords,
            },
            true,
          );
        }
        continue;
      }

      // 6. Standard live ops (`put`, `stage.add`, `text`, `link`, `mark`, `express`).
      if (norm === 'put' || norm === 'stage.add') {
        const id = asString(op.id) ?? `op-${++autoCounter}`;
        const label = asString(op.label) ?? asString(op.title) ?? id;
        const body = asString(op.body) ?? asString(op.text) ?? asString(op.description);
        const truthClass = parseTruthClass(op.truthClass ?? op.truth_class);
        const coords = parseCoords(op);
        upsertLiveOp({ id, label, ...(body ? { body } : {}), ...(truthClass ? { truthClass } : {}), ...coords }, false);
        continue;
      }

      if (norm === 'text') {
        const id = asString(op.id) ?? `text-${++autoCounter}`;
        const body = asString(op.text) ?? asString(op.body) ?? '';
        const label = asString(op.label) ?? asString(op.title) ?? 'Note';
        const truthClass = parseTruthClass(op.truthClass ?? op.truth_class);
        const coords = parseCoords(op);
        upsertLiveOp({ id, label, body, ...(truthClass ? { truthClass } : {}), ...coords }, false);
        continue;
      }

      if (norm === 'svg') {
        const id = asString(op.id) ?? `svg-${++autoCounter}`;
        const rawLabel = asString(op.label) ?? asString(op.title);
        const w = asFiniteNumber(op.width);
        const h = asFiniteNumber(op.height);
        const rawSvg = typeof op.svg === 'string' ? op.svg.trim() : '';
        const svgKind = inferSvgKind(id, rawLabel, rawSvg);
        const label = humanizeVisualLabel(rawLabel, id, svgKind);
        const altLabel =
          label ||
          (svgKind === 'math'
            ? 'Mathematical equation'
            : svgKind === 'diagram'
              ? 'Diagram'
              : svgKind === 'plot'
                ? 'Chart'
                : 'Vector graphic');
        const safeSvg = rawSvg.startsWith('<svg') ? safeSvgMarkup(rawSvg) : null;
        const svgDataUri = safeSvg ? `data:image/svg+xml;charset=utf-8,${encodeURIComponent(safeSvg)}` : undefined;
        const dims = w !== undefined && h !== undefined ? `${Math.round(w)}×${Math.round(h)} vector graphic` : 'Vector graphic';
        const body = asString(op.body) ?? asString(op.text) ?? (svgDataUri ? undefined : dims);
        const truthClass = parseTruthClass(op.truthClass ?? op.truth_class);
        const coords = parseCoords(op);
        upsertLiveOp(
          {
            id,
            label,
            altLabel,
            svgKind,
            ...(body ? { body } : {}),
            ...(svgDataUri ? { svgDataUri } : {}),
            ...(w !== undefined && w > 0 ? { width: Math.round(w) } : {}),
            ...(h !== undefined && h > 0 ? { height: Math.round(h) } : {}),
            ...(truthClass ? { truthClass } : {}),
            ...coords,
          },
          false,
        );
        continue;
      }

      if (norm === 'link') {
        const from = asString(op.from);
        const to = asString(op.to);
        if (from && to) {
          const id = asString(op.id) ?? `link-${from}-${to}`;
          // Name the two ends as their cards do, never by wire id.
          const endName = (end: string) => {
            const card = liveOpMap.get(end);
            return (card?.label === 'Note' ? card.body : card?.label) || end;
          };
          const body = `${endName(from)} → ${endName(to)}`;
          const label = asString(op.label) ?? body;
          const truthClass = parseTruthClass(op.truthClass ?? op.truth_class);
          upsertLiveOp({ id, label, ...(label === body ? {} : { body }), ...(truthClass ? { truthClass } : {}) }, false);
        }
        continue;
      }

      if (norm === 'mark') {
        const targetId = asString(op.target) ?? asString(op.id);
        const markKind = asString(op.mark);
        if (targetId && markKind) {
          const isHiddenLie = markKind === 'lie' && op.hidden !== false;
          if (isHiddenLie) {
            hasBetGate = true;
            // Pre-reveal invariant: NEVER leak `op.why` before learner commits!
            continue;
          }
          const existing = liveOpMap.get(targetId);
          const why = asString(op.why);
          if (existing && why) {
            upsertLiveOp({ ...existing, body: existing.body ? `${existing.body} · ${why}` : why }, true);
          }
        }
        continue;
      }

      if (norm === 'express') {
        const id = asString(op.id) ?? `express-${++autoCounter}`;
        const form = asString(op.form);
        const label = asString(op.label) ?? asString(op.title) ?? (form ? `${form}: ${id}` : id);
        const body = asString(op.body) ?? asString(op.source) ?? asString(op.text);
        const truthClass = parseTruthClass(op.truthClass ?? op.truth_class);
        const coords = parseCoords(op);
        upsertLiveOp({ id, label, ...(body ? { body } : {}), ...(truthClass ? { truthClass } : {}), ...coords }, false);
      }
    }
  }

  const finalDurationMs = explicitDuration
    ? Math.max(durationMs, maxCueMs)
    : Math.max(DEFAULT_DURATION_MS, maxCueMs);
  const hasTimeline = explicitDuration || maxCueMs > 0;

  return {
    sheetId,
    title,
    liveOps: liveOpOrder.map((id) => liveOpMap.get(id)!),
    controlOps,
    fields: fieldOrder.map((id) => fieldMap.get(id)!),
    durationMs: finalDurationMs,
    maxBeat: maxBeat > 0 ? maxBeat : DEFAULT_MAX_BEAT,
    hasBetGate,
    hasTimeline,
  };
}

function mapExplainerKind(kind?: string): PinnedStudyKitArtifact['kind'] {
  if (
    kind === 'quiz' ||
    kind === 'flashcards' ||
    kind === 'cheatsheet' ||
    kind === 'board' ||
    kind === 'slideshow' ||
    kind === 'notebook' ||
    kind === 'test'
  ) {
    return kind;
  }
  return 'explainer';
}

/**
 * Converts an active legacy Study Kit explainer into a read-only `PinnedStudyKitArtifact`
 * so legacy lessons coexist cleanly alongside incoming live Living Sheet ops without hiding them.
 */
export function buildPinnedExplainerArtifact(
  detail: ExplainerDetail | null,
  target: { idOrSlug: string; version?: number } | null,
): PinnedStudyKitArtifact[] {
  if (!target && !detail) return [];
  if (detail) {
    const parts: string[] = [];
    if (typeof detail.masteryScore === 'number' && Number.isFinite(detail.masteryScore)) {
      parts.push(`Mastery ${Math.round(detail.masteryScore * 100)}%`);
    }
    if (detail.dueCards > 0) {
      parts.push(`${detail.dueCards} due`);
    }
    if (detail.currentVersion > 0) {
      parts.push(`v${target?.version ?? detail.currentVersion}`);
    }
    return [
      {
        id: `legacy-explainer:${detail.id}`,
        kind: mapExplainerKind(detail.kind),
        title: detail.title,
        summary: parts.length > 0 ? parts.join(' · ') : 'Legacy Study Kit lesson pinned beside live ops.',
        sourceLabel: detail.subjectName ?? 'Study Kit',
      },
    ];
  }
  return [
    {
      id: `legacy-explainer:${target!.idOrSlug}`,
      kind: 'explainer',
      title: target!.idOrSlug,
      summary: target!.version ? `Legacy Study Kit lesson · v${target!.version}` : 'Legacy Study Kit lesson',
      sourceLabel: 'Study Kit',
    },
  ];
}
