/**
 * Sandboxed zero-dependency Canvas2D runtime for `didactum-kinetic` scenes.
 * Pure analytic motion evaluation (f(t)), golden-angle & polar spatial combinators,
 * algorithmic bar-chart transitions, trails, blend/glow/grain, reactive bindings,
 * feedback-isolated synth triggers, and prefers-reduced-motion support.
 *
 * Strictly zero `eval`, zero `new Function`, zero `innerHTML`, zero external URLs.
 */

import {
  AudioMasterClock,
  clampAudioVisualDrift,
  type AudioBands,
  type AudioContextLike,
} from './audio_clock.js';

export const GOLDEN_ANGLE_DEG = 137.507764;
export const MAX_KINETIC_INSTANCES = 1200;
export const MAX_KINETIC_TRAIL_GHOSTS = 400;
export const MAX_KINETIC_SLIDERS = 8;

export const SAFE_BLEND_MODES = new Set<GlobalCompositeOperation>([
  'source-over',
  'screen',
  'multiply',
  'overlay',
  'lighten',
  'darken',
  'difference',
]);

export type KineticShapeKind =
  | 'circle'
  | 'ellipse'
  | 'rect'
  | 'ring'
  | 'star'
  | 'polygon'
  | 'petal'
  | 'arc'
  | 'line'
  | 'wave'
  | 'text';

export type KineticLayoutKind = 'fan' | 'ring' | 'spiral' | 'row' | 'grid';

export type KineticMotionKind =
  | 'spin'
  | 'pulse'
  | 'sway'
  | 'orbit'
  | 'fade'
  | 'flash'
  | 'bounce'
  | 'drift'
  | 'shift_color';

export type KineticEaseKind = 'linear' | 'sine' | 'in_out' | 'bounce';

export type KineticReactAction =
  | 'pulse'
  | 'spin'
  | 'sway'
  | 'scale'
  | 'drift'
  | 'flash'
  | 'bounce'
  | 'angle'
  | 'spacing'
  | 'count';

export interface KineticSliderSpec {
  id: string;
  label: string;
  min: number;
  max: number;
  value: number;
  step?: number;
}

export interface KineticShapeSpec {
  id: string;
  kind: KineticShapeKind;
  x?: number;
  y?: number;
  r?: number;
  rx?: number;
  ry?: number;
  w?: number;
  h?: number;
  sides?: number;
  points?: number;
  inner?: number;
  thickness?: number;
  sw?: number;
  startAngle?: number;
  endAngle?: number;
  rotation?: number;
  amp?: number;
  freq?: number;
  length?: number;
  text?: string;
  fontSize?: number;
  fill?: string;
  gradFrom?: string;
  gradTo?: string;
  stroke?: string;
  glow?: number;
  opacity?: number;
  blend?: string;
}

export interface KineticRepeatSpec {
  id: string;
  source: string | KineticShapeSpec;
  count: number;
  layout: KineticLayoutKind;
  x?: number;
  y?: number;
  radius?: number;
  spacing?: number;
  gap?: number;
  cols?: number;
  spread?: number;
  startAngle?: number;
  angleDeg?: number;
  angle?: number;
  facingOut?: boolean;
  hueFrom?: number;
  hueTo?: number;
  scaleStep?: number;
}

export interface KineticBarsSpec {
  id: string;
  values: number[];
  steps?: number[][];
  highlight?: number[];
  activeIndices?: number[][];
  x?: number;
  y?: number;
  w?: number;
  h?: number;
  gap?: number;
  color?: string;
  activeColor?: string;
  hueFrom?: number;
  hueTo?: number;
  stepDurationSec?: number;
}

export interface KineticMotionSpec {
  target: string;
  kind: KineticMotionKind;
  every?: number | string;
  beats?: number;
  to?: number;
  from?: number;
  by?: number;
  radius?: number;
  dx?: number;
  dy?: number;
  phase?: number;
  ease?: KineticEaseKind;
  stagger?: number | 'one_by_one' | 'oneByOne';
  oneByOne?: boolean;
  trail?: number;
  gap?: number;
}

export interface KineticReactSpec {
  target: string;
  on: string;
  do: KineticReactAction;
  amount?: number;
  sound?: string;
}

export interface KineticSpec {
  version?: number;
  view?: [number, number];
  bg?: string;
  bpm?: number;
  grain?: boolean | 'on' | 'off';
  readout?: boolean | string;
  sliders?: Array<Record<string, unknown> | KineticSliderSpec>;
  shapes?: Array<Record<string, unknown> | KineticShapeSpec>;
  nodes?: Array<Record<string, unknown>>;
  repeats?: Array<Record<string, unknown> | KineticRepeatSpec>;
  bars?: Array<Record<string, unknown> | KineticBarsSpec>;
  sequences?: Array<Record<string, unknown>>;
  motions?: Array<Record<string, unknown> | KineticMotionSpec>;
  reacts?: Array<Record<string, unknown> | KineticReactSpec>;
}

export interface NormalizedKineticSpec {
  version: number;
  view: [number, number];
  bg: string;
  bpm: number;
  grain: boolean;
  readout?: boolean | string;
  sliders: KineticSliderSpec[];
  shapes: KineticShapeSpec[];
  repeats: KineticRepeatSpec[];
  bars: KineticBarsSpec[];
  motions: KineticMotionSpec[];
  reacts: KineticReactSpec[];
}

export interface KineticInstance {
  index: number;
  x: number;
  y: number;
  rotationRad: number;
  scale: number;
  colorOverride?: string;
}

export interface KineticTransform {
  dx: number;
  dy: number;
  rotationRad: number;
  scaleX: number;
  scaleY: number;
  opacity: number;
  hueShiftDeg: number;
}

export interface KineticInteractEvent {
  kind: 'slider' | 'click' | 'hover' | 'key';
  id: string;
  value?: number;
  target?: string;
}

export interface KineticMountOptions {
  audioClock?: AudioMasterClock;
  muted?: boolean;
  reducedMotion?: boolean;
  onInteract?: (ev: KineticInteractEvent) => void;
  /** Initial playhead time in seconds (defaults to crisp keyframe under reduced motion). */
  initialTimeSec?: number;
}

export interface KineticController {
  update: (spec: KineticSpec) => void;
  destroy: () => void;
  renderFrame: (timeSec: number) => void;
  setPaused: (paused: boolean) => void;
  isPaused: () => boolean;
  refresh: () => void;
}

const DEFAULT_VIEW: [number, number] = [480, 270];
const DEFAULT_BG = '#15251f';
const THEME_BG_TOKEN = 'theme';
const SAFE_COLOR_RE = /^(#[0-9a-fA-F]{3,8}|rgba?\([0-9.,%\s/]+\)|hsla?\([0-9.,%\s/a-z]+\)|[a-zA-Z]{3,24})$/;
const ANGLE_SLIDER_RE = /angle|deg|theta|divergence/i;
const SPACING_SLIDER_RE = /spacing|spread|space/i;
const VALID_SHAPES = new Set<KineticShapeKind>([
  'circle',
  'ellipse',
  'rect',
  'ring',
  'star',
  'polygon',
  'petal',
  'arc',
  'line',
  'wave',
  'text',
]);
const VALID_LAYOUTS = new Set<KineticLayoutKind>(['fan', 'ring', 'spiral', 'row', 'grid']);
const VALID_MOTIONS = new Set<KineticMotionKind>([
  'spin',
  'pulse',
  'sway',
  'orbit',
  'fade',
  'flash',
  'bounce',
  'drift',
  'shift_color',
]);
const VALID_EASES = new Set<KineticEaseKind>(['linear', 'sine', 'in_out', 'bounce']);
const VALID_ACTIONS = new Set<KineticReactAction>([
  'pulse',
  'spin',
  'sway',
  'scale',
  'drift',
  'flash',
  'bounce',
  'angle',
  'spacing',
  'count',
]);

function clamp(v: number, lo: number, hi: number): number {
  return Math.max(lo, Math.min(hi, v));
}

function finNum(raw: unknown, fallback: number): number {
  const n = typeof raw === 'number' ? raw : typeof raw === 'string' && raw.trim() !== '' ? Number(raw) : NaN;
  return Number.isFinite(n) ? n : fallback;
}

function optNum(raw: unknown): number | undefined {
  const n = typeof raw === 'number' ? raw : typeof raw === 'string' && raw.trim() !== '' ? Number(raw) : NaN;
  return Number.isFinite(n) ? n : undefined;
}

function safeColor(raw: unknown, fallback?: string): string | undefined {
  if (typeof raw !== 'string') return fallback;
  const trimmed = raw.trim();
  if (!trimmed || trimmed.toLowerCase().includes('url(')) return fallback;
  return SAFE_COLOR_RE.test(trimmed) ? trimmed : fallback;
}

function normalizeBgToken(raw: unknown): string {
  if (typeof raw !== 'string') return THEME_BG_TOKEN;
  const trimmed = raw.trim();
  if (!trimmed || trimmed.toLowerCase() === 'theme' || trimmed.toLowerCase() === 'auto') {
    return THEME_BG_TOKEN;
  }
  return safeColor(trimmed, THEME_BG_TOKEN) ?? THEME_BG_TOKEN;
}

function findOpaqueAncestorBg(el: HTMLElement | null): string | null {
  if (typeof getComputedStyle !== 'function') return null;
  let cur: HTMLElement | null = el?.parentElement ?? null;
  for (let depth = 0; cur && depth < 6; depth += 1) {
    const bg = getComputedStyle(cur).backgroundColor?.trim();
    if (bg && bg !== 'transparent' && bg !== 'rgba(0, 0, 0, 0)') {
      const m = /^rgba\(\s*\d+\s*,\s*\d+\s*,\s*\d+\s*,\s*([0-9.]+)\s*\)$/i.exec(bg);
      if (!m || Number(m[1]) >= 0.4) return bg;
    }
    cur = cur.parentElement;
  }
  return null;
}

function resolveContainerBg(container: HTMLElement, rawBg: string): string {
  const trimmed = rawBg.trim().toLowerCase();
  if (!trimmed || trimmed === 'theme' || trimmed === 'auto') {
    const ancestorBg = findOpaqueAncestorBg(container);
    if (ancestorBg) return ancestorBg;
    if (typeof getComputedStyle === 'function') {
      const styles = getComputedStyle(container);
      const surf = styles.getPropertyValue('--dk-surface').trim();
      if (surf) return surf;
      const bg = styles.getPropertyValue('--dk-bg').trim();
      if (bg) return bg;
    }
    return DEFAULT_BG;
  }
  return rawBg;
}

function parseColorRgb(color: string): [number, number, number] | null {
  const s = color.trim();
  const short = /^#([0-9a-fA-F]{3})$/.exec(s);
  if (short) {
    const h = short[1]!;
    return [parseInt(h[0]! + h[0]!, 16), parseInt(h[1]! + h[1]!, 16), parseInt(h[2]! + h[2]!, 16)];
  }
  const long = /^#([0-9a-fA-F]{6})([0-9a-fA-F]{2})?$/.exec(s);
  if (long) {
    const h = long[1]!;
    return [parseInt(h.slice(0, 2), 16), parseInt(h.slice(2, 4), 16), parseInt(h.slice(4, 6), 16)];
  }
  const rgb = /^rgba?\(\s*([\d.]+)\s*,\s*([\d.]+)\s*,\s*([\d.]+)/i.exec(s);
  if (rgb) {
    return [
      clamp(Math.round(Number(rgb[1])), 0, 255),
      clamp(Math.round(Number(rgb[2])), 0, 255),
      clamp(Math.round(Number(rgb[3])), 0, 255),
    ];
  }
  const hsl = /^hsla?\(\s*[\d.]+\s*,\s*[\d.]+%\s*,\s*([\d.]+)%/i.exec(s);
  if (hsl) {
    const lum = clamp(Math.round((Number(hsl[1]) / 100) * 255), 0, 255);
    return [lum, lum, lum];
  }
  return null;
}

function isLightColor(color: string): boolean {
  const rgb = parseColorRgb(color);
  if (!rgb) return false;
  return (0.299 * rgb[0] + 0.587 * rgb[1] + 0.114 * rgb[2]) / 255 > 0.58;
}

/** Formats a concise phyllotaxis divergence-angle readout label. */
export function describeSpiralAngle(deg: number): string {
  const val = Number.isFinite(deg) ? deg : GOLDEN_ANGLE_DEG;
  const kind = Math.abs(val - GOLDEN_ANGLE_DEG) <= 0.15 ? 'Golden angle' : 'Radial spokes';
  return `${val.toFixed(1)}° · ${kind}`;
}

function safeBlend(raw: unknown): GlobalCompositeOperation {
  if (typeof raw === 'string') {
    const clean = raw.trim().toLowerCase() as GlobalCompositeOperation;
    if (SAFE_BLEND_MODES.has(clean)) return clean;
  }
  return 'source-over';
}

function parseDurationSec(every: number | string | undefined, beats: number | undefined, bpm: number): number {
  const safeBpm = clamp(finNum(bpm, 120), 20, 320);
  if (typeof beats === 'number' && Number.isFinite(beats) && beats > 0) {
    return clamp((beats * 60) / safeBpm, 0.1, 120);
  }
  if (typeof every === 'number' && Number.isFinite(every) && every > 0) {
    return clamp(every, 0.1, 120);
  }
  if (typeof every === 'string') {
    const trimmed = every.trim().toLowerCase();
    const beatMatch = /^(\d+(?:\.\d+)?)\s*beats?$/.exec(trimmed);
    if (beatMatch) {
      return clamp((Number(beatMatch[1]) * 60) / safeBpm, 0.1, 120);
    }
    const secMatch = /^(\d+(?:\.\d+)?)\s*s?$/.exec(trimmed);
    if (secMatch) {
      return clamp(Number(secMatch[1]), 0.1, 120);
    }
  }
  return 4;
}

function normalizeShape(raw: Record<string, unknown>, idx: number): KineticShapeSpec {
  const kindRaw = String(raw.kind ?? raw.shape ?? raw.type ?? 'circle').trim().toLowerCase() as KineticShapeKind;
  const kind: KineticShapeKind = VALID_SHAPES.has(kindRaw) ? kindRaw : 'circle';
  return {
    id: String(raw.id ?? `shape-${idx}`),
    kind,
    x: optNum(raw.x),
    y: optNum(raw.y),
    r: optNum(raw.r ?? raw.radius),
    rx: optNum(raw.rx),
    ry: optNum(raw.ry),
    w: optNum(raw.w ?? raw.width),
    h: optNum(raw.h ?? raw.height),
    sides: optNum(raw.sides),
    points: optNum(raw.points),
    inner: optNum(raw.inner ?? raw.innerR ?? raw.inner_r),
    thickness: optNum(raw.thickness),
    sw: optNum(raw.sw ?? raw.strokeWidth ?? raw.stroke_width),
    startAngle: optNum(raw.startAngle ?? raw.start_angle ?? raw.fromDeg ?? raw.from_deg),
    endAngle: optNum(raw.endAngle ?? raw.end_angle ?? raw.toDeg ?? raw.to_deg),
    rotation: optNum(raw.rotation ?? raw.angle),
    amp: optNum(raw.amp ?? raw.amplitude),
    freq: optNum(raw.freq ?? raw.frequency ?? raw.waves),
    length: optNum(raw.length),
    text: typeof raw.text === 'string' ? raw.text : undefined,
    fontSize: optNum(raw.fontSize ?? raw.font_size),
    fill: safeColor(raw.fill ?? raw.color),
    gradFrom: safeColor(raw.gradFrom ?? raw.grad_from),
    gradTo: safeColor(raw.gradTo ?? raw.grad_to),
    stroke: safeColor(raw.stroke),
    glow: optNum(raw.glow),
    opacity: optNum(raw.opacity),
    blend: safeBlend(raw.blend),
  };
}

/** Normalizes either compact spec form (`shapes`/`repeats`/`bars`) or Rust IR form (`nodes`/`sequences`). */
export function normalizeKineticSpec(raw: KineticSpec | unknown): NormalizedKineticSpec {
  const obj = raw && typeof raw === 'object' ? (raw as Record<string, unknown>) : {};
  const rawView = Array.isArray(obj.view) && obj.view.length === 2 ? obj.view : DEFAULT_VIEW;
  const view: [number, number] = [
    clamp(finNum(rawView[0], DEFAULT_VIEW[0]), 64, 4096),
    clamp(finNum(rawView[1], DEFAULT_VIEW[1]), 64, 4096),
  ];
  const bpm = clamp(finNum(obj.bpm, 120), 20, 320);
  const grain = obj.grain === true || obj.grain === 'on';

  const sliders: KineticSliderSpec[] = [];
  if (Array.isArray(obj.sliders)) {
    for (let i = 0; i < Math.min(MAX_KINETIC_SLIDERS, obj.sliders.length); i++) {
      const s = obj.sliders[i] as Record<string, unknown>;
      if (!s || typeof s !== 'object') continue;
      const id = String(s.id ?? s.name ?? `p${i}`);
      const min = finNum(s.min, 0);
      const max = finNum(s.max, 100);
      const lo = Math.min(min, max);
      const hi = Math.max(min, max === min ? min + 1 : max);
      const value = clamp(finNum(s.value ?? s.default, lo), lo, hi);
      sliders.push({
        id,
        label: String(s.label ?? id),
        min: lo,
        max: hi,
        value,
        step: optNum(s.step),
      });
    }
  }

  const shapes: KineticShapeSpec[] = [];
  const repeats: KineticRepeatSpec[] = [];
  const bars: KineticBarsSpec[] = [];

  if (Array.isArray(obj.shapes)) {
    for (let i = 0; i < obj.shapes.length; i++) {
      const s = obj.shapes[i] as Record<string, unknown>;
      if (s && typeof s === 'object') shapes.push(normalizeShape(s, shapes.length));
    }
  }
  if (Array.isArray(obj.repeats)) {
    for (let i = 0; i < obj.repeats.length; i++) {
      const r = obj.repeats[i] as Record<string, unknown>;
      if (!r || typeof r !== 'object') continue;
      const layoutRaw = String(r.layout ?? 'ring').trim().toLowerCase() as KineticLayoutKind;
      const sourceRaw = r.source;
      const source: string | KineticShapeSpec =
        sourceRaw && typeof sourceRaw === 'object'
          ? normalizeShape(sourceRaw as Record<string, unknown>, i)
          : String(sourceRaw ?? '');
      repeats.push({
        id: String(r.id ?? `repeat-${i}`),
        source,
        count: clamp(Math.round(finNum(r.count, 6)), 1, MAX_KINETIC_INSTANCES),
        layout: VALID_LAYOUTS.has(layoutRaw) ? layoutRaw : 'ring',
        x: optNum(r.x),
        y: optNum(r.y),
        radius: optNum(r.radius),
        spacing: optNum(r.spacing),
        gap: optNum(r.gap),
        cols: optNum(r.cols),
        spread: optNum(r.spread),
        startAngle: optNum(r.startAngle ?? r.start_angle),
        angleDeg: optNum(r.angleDeg ?? r.angle_deg ?? r.angle ?? r.divergence),
        facingOut: Boolean(r.facingOut ?? r.facing_out),
        hueFrom: optNum(r.hueFrom ?? r.hue_from),
        hueTo: optNum(r.hueTo ?? r.hue_to),
        scaleStep: optNum(r.scaleStep ?? r.scale_step),
      });
    }
  }
  if (Array.isArray(obj.bars)) {
    for (let i = 0; i < obj.bars.length; i++) {
      const b = obj.bars[i] as Record<string, unknown>;
      if (!b || typeof b !== 'object') continue;
      const values = Array.isArray(b.values) ? b.values.map((v) => finNum(v, 0)) : [];
      const steps = Array.isArray(b.steps)
        ? b.steps
            .filter((row): row is unknown[] => Array.isArray(row))
            .map((row) => row.map((v) => finNum(v, 0)))
        : undefined;
      bars.push({
        id: String(b.id ?? `bars-${i}`),
        values,
        steps,
        highlight: Array.isArray(b.highlight) ? b.highlight.map((v) => Math.round(finNum(v, -1))) : undefined,
        activeIndices: Array.isArray(b.activeIndices)
          ? b.activeIndices.filter((row): row is unknown[] => Array.isArray(row)).map((r) => r.map((v) => Math.round(finNum(v, -1))))
          : undefined,
        x: optNum(b.x),
        y: optNum(b.y),
        w: optNum(b.w ?? b.width),
        h: optNum(b.h ?? b.height),
        gap: optNum(b.gap),
        color: safeColor(b.color ?? b.fill),
        activeColor: safeColor(b.activeColor ?? b.active_color),
        hueFrom: optNum(b.hueFrom ?? b.hue_from),
        hueTo: optNum(b.hueTo ?? b.hue_to),
        stepDurationSec: optNum(b.stepDurationSec ?? b.step_duration_sec ?? b.every),
      });
    }
  }

  // Also absorb unified `nodes` array emitted by Rust compiler (`crates/stage/src/forms/kinetic.rs`).
  if (Array.isArray(obj.nodes)) {
    for (let i = 0; i < obj.nodes.length; i++) {
      const n = obj.nodes[i] as Record<string, unknown>;
      if (!n || typeof n !== 'object') continue;
      const nodeType = String(n.nodeType ?? n.node_type ?? n.kind ?? n.type ?? '').toLowerCase();
      if (nodeType === 'repeat' || n.layout) {
        const layoutRaw = String(n.layout ?? 'ring').toLowerCase() as KineticLayoutKind;
        repeats.push({
          id: String(n.id ?? `node-repeat-${i}`),
          source:
            n.source && typeof n.source === 'object'
              ? normalizeShape(n.source as Record<string, unknown>, i)
              : String(n.source ?? ''),
          count: clamp(Math.round(finNum(n.count, 6)), 1, MAX_KINETIC_INSTANCES),
          layout: VALID_LAYOUTS.has(layoutRaw) ? layoutRaw : 'ring',
          x: optNum(n.x),
          y: optNum(n.y),
          radius: optNum(n.radius),
          spacing: optNum(n.spacing),
          gap: optNum(n.gap),
          cols: optNum(n.cols),
          spread: optNum(n.spread),
          startAngle: optNum(n.startAngle ?? n.start_angle),
          angleDeg: optNum(n.angleDeg ?? n.angle_deg ?? n.angle ?? n.divergence),
          facingOut: Boolean(n.facingOut ?? n.facing_out),
          hueFrom: optNum(n.hueFrom ?? n.hue_from),
          hueTo: optNum(n.hueTo ?? n.hue_to),
          scaleStep: optNum(n.scaleStep ?? n.scale_step),
        });
      } else if (nodeType === 'bars' || Array.isArray(n.values)) {
        bars.push({
          id: String(n.id ?? `node-bars-${i}`),
          values: Array.isArray(n.values) ? n.values.map((v) => finNum(v, 0)) : [],
          steps: Array.isArray(n.steps)
            ? n.steps.filter((row): row is unknown[] => Array.isArray(row)).map((row) => row.map((v) => finNum(v, 0)))
            : undefined,
          x: optNum(n.x),
          y: optNum(n.y),
          w: optNum(n.w ?? n.width),
          h: optNum(n.h ?? n.height),
          gap: optNum(n.gap),
          color: safeColor(n.color ?? n.fill),
          activeColor: safeColor(n.activeColor ?? n.active_color),
          stepDurationSec: optNum(n.stepDurationSec ?? n.step_duration_sec ?? n.every),
        });
      } else {
        shapes.push(normalizeShape(n, shapes.length));
      }
    }
  }

  // Merge standalone `sequences` entries into matching `bars` by id.
  if (Array.isArray(obj.sequences)) {
    for (const seqRaw of obj.sequences) {
      if (!seqRaw || typeof seqRaw !== 'object') continue;
      const seq = seqRaw as Record<string, unknown>;
      const targetId = String(seq.target ?? seq.id ?? '');
      const match = bars.find((b) => b.id === targetId);
      if (match && Array.isArray(seq.steps)) {
        match.steps = seq.steps
          .filter((row): row is unknown[] => Array.isArray(row))
          .map((row) => row.map((v) => finNum(v, 0)));
      }
    }
  }

  const motions: KineticMotionSpec[] = [];
  if (Array.isArray(obj.motions)) {
    for (const mRaw of obj.motions) {
      if (!mRaw || typeof mRaw !== 'object') continue;
      const m = mRaw as Record<string, unknown>;
      const kindRaw = String(m.kind ?? m.type ?? m.motion ?? 'pulse').trim().toLowerCase() as KineticMotionKind;
      const easeRaw = String(m.ease ?? 'sine').trim().toLowerCase() as KineticEaseKind;
      const staggerRaw = m.stagger;
      const stagger: KineticMotionSpec['stagger'] =
        staggerRaw === 'one_by_one' || staggerRaw === 'oneByOne'
          ? staggerRaw
          : optNum(staggerRaw);
      motions.push({
        target: String(m.target ?? m.id ?? ''),
        kind: VALID_MOTIONS.has(kindRaw) ? kindRaw : 'pulse',
        every: typeof m.every === 'number' || typeof m.every === 'string' ? m.every : undefined,
        beats: optNum(m.beats),
        to: optNum(m.to),
        from: optNum(m.from),
        by: optNum(m.by),
        radius: optNum(m.radius),
        dx: optNum(m.dx),
        dy: optNum(m.dy),
        phase: optNum(m.phase),
        ease: VALID_EASES.has(easeRaw) ? easeRaw : 'sine',
        stagger,
        oneByOne: Boolean(m.oneByOne ?? m.one_by_one),
        trail: optNum(m.trail),
        gap: optNum(m.gap ?? m.trailGap ?? m.trail_gap),
      });
    }
  }

  const reacts: KineticReactSpec[] = [];
  if (Array.isArray(obj.reacts)) {
    for (const rRaw of obj.reacts) {
      if (!rRaw || typeof rRaw !== 'object') continue;
      const r = rRaw as Record<string, unknown>;
      let onStr = String(r.on ?? r.trigger ?? '').trim().toLowerCase();
      if (!onStr) continue;
      // Align with Rust compiler's split camelCase fields (`on: "key"|"slider"|"audio"` + `key`/`slider`/`band`).
      if (onStr === 'key' && typeof r.key === 'string' && r.key.trim()) {
        onStr = `key:${r.key.trim().toLowerCase()}`;
      } else if (onStr === 'slider' && typeof r.slider === 'string' && r.slider.trim()) {
        onStr = `slider:${r.slider.trim().toLowerCase()}`;
      } else if (onStr === 'audio' && typeof r.band === 'string' && r.band.trim()) {
        onStr = `audio:${r.band.trim().toLowerCase()}`;
      }
      const doRaw = String(r.do ?? r.doKind ?? r.do_kind ?? r.action ?? 'pulse').trim().toLowerCase() as KineticReactAction;
      reacts.push({
        target: String(r.target ?? r.id ?? ''),
        on: onStr,
        do: VALID_ACTIONS.has(doRaw) ? doRaw : 'pulse',
        amount: optNum(r.amount),
        sound: typeof r.sound === 'string' && r.sound.trim() ? r.sound.trim().toLowerCase() : undefined,
      });
    }
  }

  const readout: NormalizedKineticSpec['readout'] =
    typeof obj.readout === 'boolean'
      ? obj.readout
      : typeof obj.readout === 'string' && obj.readout.trim()
        ? obj.readout.trim()
        : undefined;

  return {
    version: Math.max(1, Math.round(finNum(obj.version, 1))),
    view,
    bg: normalizeBgToken(obj.bg),
    bpm,
    grain,
    readout,
    sliders,
    shapes,
    repeats,
    bars,
    motions,
    reacts,
  };
}

/** Returns true when a kinetic spec declares any sound or audio-reactive bindings. */
export function hasKineticAudio(raw: KineticSpec | unknown): boolean {
  const spec = normalizeKineticSpec(raw);
  return spec.reacts.some((r) => Boolean(r.sound) || r.on.startsWith('audio:'));
}

/** Easing evaluator on normalized cycle phase `u` in [0, 1]. */
export function applyEasing(ease: KineticEaseKind | undefined, u: number): number {
  const t = clamp(Number.isFinite(u) ? u : 0, 0, 1);
  switch (ease) {
    case 'linear':
      return t;
    case 'in_out':
      return t < 0.5 ? 2 * t * t : 1 - Math.pow(-2 * t + 2, 2) / 2;
    case 'bounce': {
      const n1 = 7.5625;
      const d1 = 2.75;
      let x = t;
      if (x < 1 / d1) return n1 * x * x;
      if (x < 2 / d1) return n1 * (x -= 1.5 / d1) * x + 0.75;
      if (x < 2.5 / d1) return n1 * (x -= 2.25 / d1) * x + 0.9375;
      return n1 * (x -= 2.625 / d1) * x + 0.984375;
    }
    case 'sine':
    default:
      return 0.5 - 0.5 * Math.cos(Math.PI * t);
  }
}

/** Computes spatial repeat instances (`fan`, `ring`, `spiral` golden-angle, `row`, `grid`). */
export function computeRepeatInstances(repeat: KineticRepeatSpec): KineticInstance[] {
  const count = clamp(Math.round(repeat.count), 1, MAX_KINETIC_INSTANCES);
  const cx = repeat.x ?? 0;
  const cy = repeat.y ?? 0;
  const radius = repeat.radius ?? 80;
  const spacing = repeat.spacing ?? repeat.gap ?? 0;
  const startRad = ((repeat.startAngle ?? 0) * Math.PI) / 180;
  const hasHueRamp = repeat.hueFrom !== undefined && repeat.hueTo !== undefined;
  const scaleStep = repeat.scaleStep ?? 0;

  const out: KineticInstance[] = [];
  for (let i = 0; i < count; i++) {
    let x = cx;
    let y = cy;
    let rotationRad = 0;

    switch (repeat.layout) {
      case 'spiral': {
        const stepDeg = repeat.angleDeg ?? repeat.angle ?? GOLDEN_ANGLE_DEG;
        const theta = (i * stepDeg * Math.PI) / 180 + startRad;
        const scaleS = spacing > 0 ? spacing : radius / Math.sqrt(Math.max(1, count - 1));
        const r = scaleS * Math.sqrt(i);
        x = cx + r * Math.cos(theta);
        y = cy + r * Math.sin(theta);
        if (repeat.facingOut) rotationRad = theta;
        break;
      }
      case 'ring': {
        const theta = startRad + (i / count) * Math.PI * 2;
        x = cx + radius * Math.cos(theta);
        y = cy + radius * Math.sin(theta);
        if (repeat.facingOut) rotationRad = theta;
        break;
      }
      case 'fan': {
        const spreadRad = ((repeat.spread ?? 140) * Math.PI) / 180;
        const centerAngle = repeat.startAngle !== undefined ? startRad : -Math.PI / 2;
        const offset = count === 1 ? 0 : (i / (count - 1) - 0.5) * spreadRad;
        const theta = centerAngle + offset;
        x = cx + radius * Math.cos(theta);
        y = cy + radius * Math.sin(theta);
        if (repeat.facingOut) rotationRad = theta + Math.PI / 2;
        break;
      }
      case 'row': {
        const step = spacing > 0 ? spacing : 32;
        x = cx + (i - (count - 1) / 2) * step;
        y = cy;
        break;
      }
      case 'grid': {
        const cols = Math.max(1, Math.round(repeat.cols ?? Math.ceil(Math.sqrt(count))));
        const rows = Math.ceil(count / cols);
        const step = spacing > 0 ? spacing : 32;
        const col = i % cols;
        const row = Math.floor(i / cols);
        x = cx + (col - (cols - 1) / 2) * step;
        y = cy + (row - (rows - 1) / 2) * step;
        break;
      }
    }

    const u = count <= 1 ? 0 : i / (count - 1);
    const colorOverride = hasHueRamp
      ? `hsl(${(repeat.hueFrom! + (repeat.hueTo! - repeat.hueFrom!) * u).toFixed(1)}, 78%, 60%)`
      : undefined;
    const scale = Math.max(0.05, 1 + i * scaleStep);

    out.push({ index: i, x, y, rotationRad, scale, colorOverride });
  }
  return out;
}

export function identityTransform(): KineticTransform {
  return { dx: 0, dy: 0, rotationRad: 0, scaleX: 1, scaleY: 1, opacity: 1, hueShiftDeg: 0 };
}

/** Pure analytic motion evaluation as a deterministic function of `timeSec`. */
export function evaluateMotionAt(
  motion: KineticMotionSpec,
  timeSec: number,
  instanceIndex = 0,
  instanceCount = 1,
  bpm = 120,
): KineticTransform {
  const period = parseDurationSec(motion.every, motion.beats, bpm);
  const oneByOne = Boolean(motion.oneByOne || motion.stagger === 'one_by_one' || motion.stagger === 'oneByOne');
  const staggerOffset = oneByOne
    ? (instanceIndex / Math.max(1, instanceCount)) * period
    : typeof motion.stagger === 'number' && Number.isFinite(motion.stagger)
      ? instanceIndex * motion.stagger
      : 0;
  const phaseOffset = Number.isFinite(motion.phase) ? motion.phase! : 0;
  const t = timeSec - staggerOffset + phaseOffset;
  const cycleCount = Math.floor(t / period);
  const frac = ((t % period) + period) % period / period;
  const e = applyEasing(motion.ease, frac);

  const out = identityTransform();
  switch (motion.kind) {
    case 'spin': {
      const degPerCycle = motion.by ?? 360;
      const radPerCycle = (degPerCycle * Math.PI) / 180;
      out.rotationRad = cycleCount * radPerCycle + (motion.ease === 'linear' || !motion.ease ? frac : e) * radPerCycle;
      break;
    }
    case 'pulse': {
      const peak = motion.to ?? 1.18;
      const wave = 0.5 - 0.5 * Math.cos(Math.PI * 2 * frac);
      const shaped = motion.ease === 'linear' ? wave : applyEasing(motion.ease, wave);
      const s = Math.max(0.05, 1 + (peak - 1) * shaped);
      out.scaleX = s;
      out.scaleY = s;
      break;
    }
    case 'sway': {
      const deg = motion.by ?? 18;
      out.rotationRad = ((deg * Math.PI) / 180) * Math.sin(Math.PI * 2 * frac);
      break;
    }
    case 'orbit': {
      const r = motion.radius ?? 40;
      const angle = Math.PI * 2 * (motion.ease === 'linear' || !motion.ease ? frac : e);
      out.dx = r * Math.cos(angle);
      out.dy = r * Math.sin(angle);
      break;
    }
    case 'fade': {
      const lo = clamp(motion.from ?? 0.2, 0, 1);
      const hi = clamp(motion.to ?? 1.0, 0, 1);
      const wave = 0.5 + 0.5 * Math.sin(Math.PI * 2 * frac - Math.PI / 2);
      out.opacity = clamp(lo + (hi - lo) * wave, 0, 1);
      break;
    }
    case 'flash': {
      const burst = Math.pow(Math.max(0, 1 - frac * 3.5), 2);
      out.opacity = clamp(0.45 + 0.55 * burst, 0, 1);
      const s = 1 + 0.14 * burst;
      out.scaleX = s;
      out.scaleY = s;
      break;
    }
    case 'bounce': {
      const height = motion.dy ?? 28;
      const hop = Math.abs(Math.sin(Math.PI * frac));
      const shaped = motion.ease === 'bounce' ? applyEasing('bounce', 1 - hop) : hop;
      out.dy = -shaped * height;
      const squash = 1 - Math.max(0, 1 - hop * 5) * 0.12;
      out.scaleX = 1 / Math.max(0.7, squash);
      out.scaleY = squash;
      break;
    }
    case 'drift': {
      const ampX = motion.dx ?? 24;
      const ampY = motion.dy ?? 12;
      out.dx = ampX * Math.sin(Math.PI * 2 * frac);
      out.dy = ampY * Math.cos(Math.PI * 2 * frac);
      break;
    }
    case 'shift_color': {
      out.hueShiftDeg = (motion.by ?? 180) * frac;
      break;
    }
  }
  return out;
}

/** Composes two transform deltas multiplicatively (scale/opacity) and additively (offset/rotation/hue). */
export function combineTransforms(a: KineticTransform, b: KineticTransform): KineticTransform {
  return {
    dx: a.dx + b.dx,
    dy: a.dy + b.dy,
    rotationRad: a.rotationRad + b.rotationRad,
    scaleX: a.scaleX * b.scaleX,
    scaleY: a.scaleY * b.scaleY,
    opacity: clamp(a.opacity * b.opacity, 0, 1),
    hueShiftDeg: a.hueShiftDeg + b.hueShiftDeg,
  };
}

/** Maps a reactive binding + normalized intensity `magnitude` onto a transform delta. */
export function applyReactToTransform(react: KineticReactSpec, magnitude: number): KineticTransform {
  const out = identityTransform();
  const m = Number.isFinite(magnitude) ? magnitude : 0;
  if (Math.abs(m) < 1e-6) return out;
  const amt = react.amount ?? (react.do === 'spin' ? 45 : react.do === 'sway' ? 22 : react.do === 'drift' ? 20 : 0.3);
  switch (react.do) {
    case 'pulse':
    case 'scale': {
      const s = Math.max(0.08, 1 + amt * m);
      out.scaleX = s;
      out.scaleY = s;
      break;
    }
    case 'spin':
      out.rotationRad = ((amt * m) * Math.PI) / 180;
      break;
    case 'sway':
      out.rotationRad = ((amt * m) * Math.PI) / 180;
      break;
    case 'drift':
      out.dx = amt * m;
      break;
    case 'bounce':
      out.dy = -Math.abs(amt * 60 * m);
      break;
    case 'flash': {
      const s = Math.max(0.5, 1 + 0.16 * Math.abs(m));
      out.scaleX = s;
      out.scaleY = s;
      out.opacity = clamp(0.65 + 0.35 * Math.min(1, Math.abs(m)), 0, 1);
      break;
    }
    case 'angle':
    case 'spacing':
    case 'count':
      break;
  }
  return out;
}

/** Evaluates smoothly interpolated algorithmic bar values at `timeSec`. */
export function evaluateBarsFrame(bars: KineticBarsSpec, timeSec: number): { values: number[]; active: Set<number> } {
  const steps = bars.steps && bars.steps.length > 0 ? bars.steps : [bars.values];
  if (steps.length === 1) {
    return { values: [...(steps[0] ?? [])], active: new Set(bars.highlight ?? []) };
  }
  const stepDur = clamp(bars.stepDurationSec ?? 0.65, 0.1, 10);
  const totalDur = steps.length * stepDur;
  const wrapped = ((timeSec % totalDur) + totalDur) % totalDur;
  const idx = Math.min(steps.length - 1, Math.floor(wrapped / stepDur));
  const nextIdx = (idx + 1) % steps.length;
  const localT = (wrapped - idx * stepDur) / stepDur;
  const blend = applyEasing('in_out', localT);

  const a = steps[idx] ?? [];
  const b = steps[nextIdx] ?? a;
  const len = Math.max(a.length, b.length);
  const values: number[] = [];
  const active = new Set<number>(bars.activeIndices?.[idx] ?? []);
  for (let i = 0; i < len; i++) {
    const va = a[i] ?? 0;
    const vb = b[i] ?? va;
    if (Math.abs(va - vb) > 1e-4) active.add(i);
    values.push(va + (vb - va) * blend);
  }
  return { values, active };
}

function createGrainCanvas(): HTMLCanvasElement | null {
  if (typeof document === 'undefined') return null;
  const tile = document.createElement('canvas');
  tile.width = 96;
  tile.height = 96;
  const ctx = tile.getContext?.('2d');
  if (!ctx || typeof ctx.createImageData !== 'function') return null;
  const img = ctx.createImageData(96, 96);
  // Deterministic xorshift32 film grain (zero Math.random).
  let state = 0x6d2b79f5;
  for (let i = 0; i < img.data.length; i += 4) {
    state ^= state << 13;
    state ^= state >>> 17;
    state ^= state << 5;
    const lum = (state >>> 24) & 0xff;
    img.data[i] = lum;
    img.data[i + 1] = lum;
    img.data[i + 2] = lum;
    img.data[i + 3] = 255;
  }
  ctx.putImageData(img, 0, 0);
  return tile;
}

function shapeRadius(shape: KineticShapeSpec): number {
  if (shape.r !== undefined) return Math.max(2, shape.r);
  if (shape.rx !== undefined || shape.ry !== undefined) return Math.max(shape.rx ?? 18, shape.ry ?? 18);
  if (shape.w !== undefined || shape.h !== undefined) return Math.max(shape.w ?? 32, shape.h ?? 32) / 2;
  if (shape.length !== undefined) return Math.max(8, shape.length / 2);
  return 22;
}

function resolveFill(
  ctx: CanvasRenderingContext2D,
  shape: KineticShapeSpec,
  halfW: number,
  halfH: number,
  colorOverride?: string,
): string | CanvasGradient | undefined {
  if (colorOverride) return colorOverride;
  if (shape.gradFrom && shape.gradTo && typeof ctx.createLinearGradient === 'function') {
    const grad = ctx.createLinearGradient(-halfW, -halfH, halfW, halfH);
    grad.addColorStop(0, shape.gradFrom);
    grad.addColorStop(1, shape.gradTo);
    return grad;
  }
  return shape.fill;
}

function drawShapePrimitive(
  ctx: CanvasRenderingContext2D,
  shape: KineticShapeSpec,
  transform: KineticTransform,
  baseX: number,
  baseY: number,
  baseRot: number,
  baseScale: number,
  colorOverride: string | undefined,
  alphaScale: number,
  lightBg = false,
): void {
  const opacity = clamp((shape.opacity ?? 1) * transform.opacity * alphaScale, 0, 1);
  if (opacity <= 0.005) return;

  ctx.save();
  ctx.translate(baseX + transform.dx, baseY + transform.dy);
  ctx.rotate(baseRot + ((shape.rotation ?? 0) * Math.PI) / 180 + transform.rotationRad);
  ctx.scale(baseScale * transform.scaleX, baseScale * transform.scaleY);
  ctx.globalAlpha *= opacity;
  ctx.globalCompositeOperation = safeBlend(shape.blend);

  if (Math.abs(transform.hueShiftDeg) > 0.5 && 'filter' in ctx) {
    ctx.filter = `hue-rotate(${transform.hueShiftDeg.toFixed(1)}deg)`;
  }

  const r = Math.max(1, shape.r ?? 22);
  const halfW = shape.kind === 'rect' ? (shape.w ?? 44) / 2 : shape.kind === 'ellipse' ? (shape.rx ?? r * 1.4) : r;
  const halfH = shape.kind === 'rect' ? (shape.h ?? 30) / 2 : shape.kind === 'ellipse' ? (shape.ry ?? r * 0.8) : r;
  const fill = resolveFill(ctx, shape, halfW, halfH, colorOverride);
  const stroke = shape.stroke ?? (shape.kind === 'line' || shape.kind === 'wave' || shape.kind === 'arc' || shape.kind === 'ring' ? '#38bdf8' : undefined);
  const lineWidth = Math.max(0.5, shape.sw ?? shape.thickness ?? 2);

  if (shape.glow && shape.glow > 0) {
    ctx.shadowBlur = clamp(shape.glow, 0, 48);
    ctx.shadowColor = typeof fill === 'string' ? fill : shape.gradFrom ?? stroke ?? '#38bdf8';
  }

  const applyPaint = (strokeDefault = false) => {
    if (fill && !strokeDefault) {
      ctx.fillStyle = fill;
      ctx.fill();
    }
    if (stroke) {
      ctx.strokeStyle = stroke;
      ctx.lineWidth = lineWidth;
      ctx.stroke();
    }
  };

  switch (shape.kind) {
    case 'circle': {
      ctx.beginPath();
      ctx.arc(0, 0, r, 0, Math.PI * 2);
      if (!fill && !stroke) {
        ctx.fillStyle = '#38bdf8';
        ctx.fill();
      } else {
        applyPaint();
      }
      break;
    }
    case 'ellipse': {
      ctx.beginPath();
      ctx.ellipse(0, 0, Math.max(1, shape.rx ?? r * 1.4), Math.max(1, shape.ry ?? r * 0.8), 0, 0, Math.PI * 2);
      applyPaint();
      break;
    }
    case 'rect': {
      const w = Math.max(1, shape.w ?? 48);
      const h = Math.max(1, shape.h ?? 32);
      ctx.beginPath();
      ctx.rect(-w / 2, -h / 2, w, h);
      applyPaint();
      break;
    }
    case 'ring': {
      const inner = clamp(shape.inner ?? Math.max(2, r - (shape.thickness ?? 6)), 0, Math.max(1, r - 0.5));
      ctx.beginPath();
      ctx.arc(0, 0, r, 0, Math.PI * 2);
      if (fill) {
        ctx.arc(0, 0, inner, 0, Math.PI * 2, true);
        ctx.fillStyle = fill;
        ctx.fill('evenodd');
      } else {
        ctx.strokeStyle = stroke ?? '#38bdf8';
        ctx.lineWidth = Math.max(1, r - inner);
        ctx.stroke();
      }
      if (stroke && fill) {
        ctx.strokeStyle = stroke;
        ctx.lineWidth = lineWidth;
        ctx.stroke();
      }
      break;
    }
    case 'star': {
      const spikes = clamp(Math.round(shape.points ?? shape.sides ?? 5), 3, 24);
      const innerR = shape.inner ?? r * 0.45;
      ctx.beginPath();
      for (let i = 0; i < spikes * 2; i++) {
        const rad = i % 2 === 0 ? r : innerR;
        const theta = (i * Math.PI) / spikes - Math.PI / 2;
        const px = rad * Math.cos(theta);
        const py = rad * Math.sin(theta);
        if (i === 0) ctx.moveTo(px, py);
        else ctx.lineTo(px, py);
      }
      ctx.closePath();
      applyPaint();
      break;
    }
    case 'polygon': {
      const sides = clamp(Math.round(shape.sides ?? 6), 3, 32);
      ctx.beginPath();
      for (let i = 0; i < sides; i++) {
        const theta = (i * Math.PI * 2) / sides - Math.PI / 2;
        const px = r * Math.cos(theta);
        const py = r * Math.sin(theta);
        if (i === 0) ctx.moveTo(px, py);
        else ctx.lineTo(px, py);
      }
      ctx.closePath();
      applyPaint();
      break;
    }
    case 'petal': {
      const pw = shape.w ?? r * 0.6;
      const ph = shape.h ?? r * 1.4;
      ctx.beginPath();
      ctx.moveTo(0, ph * 0.4);
      ctx.bezierCurveTo(pw, ph * 0.05, pw * 0.85, -ph * 0.75, 0, -ph);
      ctx.bezierCurveTo(-pw * 0.85, -ph * 0.75, -pw, ph * 0.05, 0, ph * 0.4);
      ctx.closePath();
      applyPaint();
      break;
    }
    case 'arc': {
      const start = ((shape.startAngle ?? 0) * Math.PI) / 180;
      const end = ((shape.endAngle ?? 240) * Math.PI) / 180;
      ctx.beginPath();
      ctx.arc(0, 0, r, start, end);
      ctx.strokeStyle = stroke ?? (typeof fill === 'string' ? fill : '#38bdf8');
      ctx.lineWidth = lineWidth;
      ctx.lineCap = 'round';
      ctx.stroke();
      break;
    }
    case 'line': {
      const half = (shape.length ?? shape.w ?? 80) / 2;
      ctx.beginPath();
      ctx.moveTo(-half, 0);
      ctx.lineTo(half, 0);
      ctx.strokeStyle = stroke ?? (typeof fill === 'string' ? fill : lightBg ? '#334155' : '#e2e8f0');
      ctx.lineWidth = lineWidth;
      ctx.lineCap = 'round';
      ctx.stroke();
      break;
    }
    case 'wave': {
      const len = shape.length ?? shape.w ?? 200;
      const amp = shape.amp ?? 18;
      const freq = clamp(shape.freq ?? 2.5, 0.25, 24);
      const segments = 48;
      ctx.beginPath();
      for (let i = 0; i <= segments; i++) {
        const u = i / segments;
        const px = (u - 0.5) * len;
        const py = Math.sin(u * Math.PI * 2 * freq) * amp;
        if (i === 0) ctx.moveTo(px, py);
        else ctx.lineTo(px, py);
      }
      ctx.strokeStyle = stroke ?? (typeof fill === 'string' ? fill : '#38bdf8');
      ctx.lineWidth = lineWidth;
      ctx.lineCap = 'round';
      ctx.stroke();
      break;
    }
    case 'text': {
      const content = shape.text ?? '';
      if (!content) break;
      const fontSize = clamp(shape.fontSize ?? 18, 8, 96);
      ctx.font = `600 ${fontSize}px system-ui, -apple-system, sans-serif`;
      ctx.textAlign = 'center';
      ctx.textBaseline = 'middle';
      ctx.fillStyle = fill ?? stroke ?? (lightBg ? '#0f172a' : '#f8fafc');
      ctx.fillText(content, 0, 0);
      break;
    }
  }

  ctx.restore();
}

function detectReducedMotion(explicit?: boolean): boolean {
  if (explicit !== undefined) return explicit;
  if (typeof window === 'undefined' || typeof window.matchMedia !== 'function') return false;
  try {
    return window.matchMedia('(prefers-reduced-motion: reduce)').matches;
  } catch {
    return false;
  }
}

/**
 * Mounts a sandboxed, full-bleed responsive Canvas2D player for `didactum-kinetic`.
 */
export function mountKinetic(
  container: HTMLElement,
  rawSpec: KineticSpec,
  opts: KineticMountOptions = {},
): KineticController {
  let spec = normalizeKineticSpec(rawSpec);
  const ownsClock = !opts.audioClock;
  let ownedCtx: AudioContextLike | null = null;
  const clock =
    opts.audioClock ??
    new AudioMasterClock({
      muted: opts.muted,
      audioContext: () => {
        if (ownedCtx) return ownedCtx;
        if (typeof window === 'undefined') return null;
        const Ctor =
          (window as unknown as { AudioContext?: new () => AudioContextLike; webkitAudioContext?: new () => AudioContextLike })
            .AudioContext ??
          (window as unknown as { webkitAudioContext?: new () => AudioContextLike }).webkitAudioContext;
        if (!Ctor) return null;
        try {
          ownedCtx = new Ctor();
          return ownedCtx;
        } catch {
          return null;
        }
      },
    });
  const unlockAudio = () => {
    try {
      ownedCtx?.resume?.();
    } catch {
      // Ignore suspended-context errors in restricted hosts.
    }
  };
  const reducedMotion = detectReducedMotion(opts.reducedMotion);

  const canvas = document.createElement('canvas');
  canvas.className = 'stage-kinetic-canvas';
  canvas.setAttribute('role', 'img');
  canvas.setAttribute('aria-label', 'Interactive kinetic visual');
  canvas.tabIndex = 0;

  const readoutEl = document.createElement('div');
  readoutEl.className = 'stage-kinetic-readout';
  readoutEl.setAttribute('aria-live', 'polite');
  readoutEl.hidden = true;

  const controlsEl = document.createElement('div');
  controlsEl.className = 'stage-kinetic-controls';
  container.replaceChildren(canvas, readoutEl, controlsEl);

  const ctx = canvas.getContext('2d');
  const grainCanvas = createGrainCanvas();
  let grainPattern: CanvasPattern | null = null;

  const sliderValues = new Map<string, number>();
  const lastSliderSoundMs = new Map<string, number>();
  const clickPulses = new Map<string, number>(); // target -> trigger timeSec
  let hoveredTarget: string | null = null;
  let lastBeatIdx = -1;
  let currentTimeSec = opts.initialTimeSec ?? (reducedMotion ? 0.35 : 0);
  let lastWallMs = 0;
  let rafId: number | null = null;
  let playing = !reducedMotion;
  let playBtnEl: HTMLButtonElement | null = null;
  let destroyed = false;
  let viewportW = spec.view[0];
  let viewportH = spec.view[1];
  let lastScale = 1;
  let lastOffsetX = 0;
  let lastOffsetY = 0;
  let hitTargets: Array<{ id: string; x: number; y: number; r: number }> = [];
  let audioBands: AudioBands = { low: 0, mid: 0, high: 0, beat: false, peak: 0 };

  const syncSliderDefaults = () => {
    for (const s of spec.sliders) {
      if (!sliderValues.has(s.id)) sliderValues.set(s.id, s.value);
      else sliderValues.set(s.id, clamp(sliderValues.get(s.id)!, s.min, s.max));
    }
  };

  const formatSliderVal = (s: KineticSliderSpec, val: number): string => {
    if (s.step !== undefined && s.step > 0 && s.step < 1) {
      const dec = clamp(Math.ceil(-Math.log10(s.step)), 1, 2);
      return val.toFixed(dec);
    }
    return Number.isInteger(val) ? String(val) : val.toFixed(1);
  };

  const syncPlayBtn = () => {
    if (!playBtnEl) return;
    playBtnEl.textContent = playing ? 'Pause' : 'Play';
    playBtnEl.setAttribute('aria-pressed', String(playing));
  };

  const buildControls = () => {
    controlsEl.replaceChildren();
    playBtnEl = null;
    let hasContent = false;

    // Render compact inline slider pills ONLY when sliders.length > 0.
    for (const s of spec.sliders) {
      hasContent = true;
      const pill = document.createElement('label');
      pill.className = 'stage-kinetic-pill';
      pill.setAttribute('data-slider-id', s.id);
      const name = document.createElement('span');
      name.className = 'stage-kinetic-pill-name';
      name.textContent = s.label;
      const input = document.createElement('input');
      input.type = 'range';
      input.min = String(s.min);
      input.max = String(s.max);
      input.step = String(s.step ?? ((s.max - s.min) / 100 || 0.01));
      const curVal = sliderValues.get(s.id) ?? s.value;
      input.value = String(curVal);
      input.setAttribute('aria-label', s.label);
      const out = document.createElement('span');
      out.className = 'stage-kinetic-pill-val';
      out.textContent = formatSliderVal(s, curVal);
      input.addEventListener('input', () => {
        const next = clamp(finNum(input.value, s.value), s.min, s.max);
        sliderValues.set(s.id, next);
        out.textContent = formatSliderVal(s, next);
        const sKey = `slider:${s.id.toLowerCase()}`;
        const nowMs = typeof performance !== 'undefined' ? performance.now() : Date.now();
        const prevMs = lastSliderSoundMs.get(s.id) ?? -Infinity;
        if (nowMs - prevMs >= 75) {
          let fired = false;
          for (const r of spec.reacts) {
            if (r.on === sKey && r.sound) {
              unlockAudio();
              fireTriggerSound(r);
              fired = true;
            }
          }
          if (fired) lastSliderSoundMs.set(s.id, nowMs);
        }
        opts.onInteract?.({ kind: 'slider', id: s.id, value: next });
        renderFrame(currentTimeSec);
      });
      pill.append(name, input, out);
      controlsEl.append(pill);
    }

    // Minimal Play/Step controls when prefers-reduced-motion: reduce is active.
    if (reducedMotion) {
      hasContent = true;
      const playBtn = document.createElement('button');
      playBtn.type = 'button';
      playBtn.className = 'stage-kinetic-btn';
      playBtnEl = playBtn;
      syncPlayBtn();
      playBtn.addEventListener('click', () => {
        setPaused(playing);
      });

      const stepBtn = document.createElement('button');
      stepBtn.type = 'button';
      stepBtn.className = 'stage-kinetic-btn';
      stepBtn.textContent = 'Step';
      stepBtn.addEventListener('click', () => {
        currentTimeSec += 0.25;
        renderFrame(currentTimeSec);
      });

      controlsEl.append(playBtn, stepBtn);
    }

    controlsEl.hidden = !hasContent;
  };

  const resizeCanvas = () => {
    const rect = container.getBoundingClientRect?.() ?? { width: 0, height: 0 };
    const cssW = Math.max(120, Math.round(rect.width || container.clientWidth || spec.view[0]));
    const cssH = Math.max(120, Math.round(rect.height || container.clientHeight || spec.view[1]));
    const dpr = clamp(typeof window !== 'undefined' ? window.devicePixelRatio || 1 : 1, 1, 3);
    viewportW = cssW;
    viewportH = cssH;
    canvas.width = Math.round(cssW * dpr);
    canvas.height = Math.round(cssH * dpr);
    canvas.style.width = '100%';
    canvas.style.height = '100%';
    if (ctx && typeof ctx.setTransform === 'function') {
      ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
    }
    const [vw, vh] = spec.view;
    lastScale = Math.min(cssW / vw, cssH / vh);
    lastOffsetX = cssW / 2;
    lastOffsetY = cssH / 2;
    renderFrame(currentTimeSec);
  };

  const computeReactTransform = (target: string, timeSec: number): KineticTransform => {
    let acc = identityTransform();
    for (const r of spec.reacts) {
      if (r.target !== target && r.target !== '*') continue;
      let mag = 0;
      if (r.on === 'click' || r.on.startsWith('key:')) {
        const triggerKey = r.on === 'click' ? target : `${r.on}:${target}`;
        const hitAt = clickPulses.get(triggerKey);
        if (hitAt !== undefined) {
          const dt = timeSec - hitAt;
          if (dt >= 0 && dt < 0.7) mag = Math.exp(-dt * 5.2);
        }
      } else if (r.on === 'hover') {
        if (hoveredTarget === target) mag = 1;
      } else if (r.on === 'beat') {
        const beatSec = 60 / spec.bpm;
        const frac = (((timeSec % beatSec) + beatSec) % beatSec) / beatSec;
        mag = Math.pow(Math.max(0, 1 - frac * 2.5), 2);
      } else if (r.on.startsWith('slider:')) {
        const sName = r.on.slice('slider:'.length);
        const sDef = spec.sliders.find((s) => s.id.toLowerCase() === sName);
        if (sDef) {
          const val = sliderValues.get(sDef.id) ?? sDef.value;
          const span = sDef.max - sDef.min || 1;
          mag = (val - sDef.min) / span;
        }
      } else if (r.on.startsWith('audio:')) {
        const band = r.on.slice('audio:'.length);
        if (band === 'low') mag = audioBands.low;
        else if (band === 'mid') mag = audioBands.mid;
        else if (band === 'high') mag = audioBands.high;
        else if (band === 'volume' || band === 'peak') mag = audioBands.peak;
        else if (band === 'pitch') mag = clamp(audioBands.mid * 0.6 + audioBands.high * 0.8, 0, 1);
      }
      if (Math.abs(mag) > 1e-5) {
        acc = combineTransforms(acc, applyReactToTransform(r, mag));
      }
    }
    return acc;
  };

  const evaluateNodeTransform = (target: string, t: number, idx: number, count: number): KineticTransform => {
    let acc = identityTransform();
    for (const m of spec.motions) {
      if (m.target === target || m.target === '*') {
        acc = combineTransforms(acc, evaluateMotionAt(m, t, idx, count, spec.bpm));
      }
    }
    return combineTransforms(acc, computeReactTransform(target, t));
  };

  const fireTriggerSound = (r: KineticReactSpec) => {
    if (!r.sound) return;
    // Feedback-loop isolation: kinetic effect sounds ALWAYS bypass the FFT analyser.
    clock.playKineticSound(r.sound, true);
  };

  const renderFrame = (timeSec: number): void => {
    if (destroyed) return;
    currentTimeSec = Number.isFinite(timeSec) ? timeSec : 0;
    audioBands = clock.getAudioBands();

    const beatIdx = Math.floor((currentTimeSec * spec.bpm) / 60);
    if (beatIdx !== lastBeatIdx) {
      const initialized = lastBeatIdx >= 0;
      lastBeatIdx = beatIdx;
      if (initialized && playing) {
        for (const r of spec.reacts) {
          if (r.on === 'beat') fireTriggerSound(r);
          else if (r.on === 'audio:low' && audioBands.beat) fireTriggerSound(r);
        }
      }
    }

    if (!ctx) return;

    const resolvedBg = resolveContainerBg(container, spec.bg);
    const lightBg = isLightColor(resolvedBg);
    const isThemeBg = spec.bg === THEME_BG_TOKEN;

    const [vw, vh] = spec.view;
    ctx.save();
    ctx.fillStyle = resolvedBg;
    ctx.fillRect(0, 0, viewportW, viewportH);

    const scale = Math.min(viewportW / vw, viewportH / vh);
    lastScale = scale;
    lastOffsetX = viewportW / 2;
    lastOffsetY = viewportH / 2;

    ctx.translate(lastOffsetX, lastOffsetY);
    ctx.scale(scale, scale);

    hitTargets = [];
    const shapeById = new Map<string, KineticShapeSpec>();
    for (const s of spec.shapes) shapeById.set(s.id, s);

    const repeatSourceIds = new Set<string>();
    for (const rep of spec.repeats) {
      if (typeof rep.source === 'string' && shapeById.has(rep.source)) {
        repeatSourceIds.add(rep.source);
      }
    }

    // Resolve live slider-driven repeat parameters (`angle`, `spacing`, `count`) + name forgiveness.
    const resolveRepeatParams = (rep: KineticRepeatSpec): {
      effective: KineticRepeatSpec;
      hasActiveAngleSlider: boolean;
    } => {
      let nextAngle = rep.angleDeg ?? rep.angle;
      let nextSpacing = rep.spacing;
      let nextCount = rep.count;
      let hasActiveAngleSlider = false;

      const applySliderParam = (
        sDef: KineticSliderSpec,
        action: 'angle' | 'spacing' | 'count',
        amount?: number,
      ) => {
        const val = sliderValues.get(sDef.id) ?? sDef.value;
        const span = sDef.max - sDef.min || 1;
        const norm = (val - sDef.min) / span;
        const useScaled = amount !== undefined && sDef.min >= 0 && sDef.max <= 1;
        if (action === 'angle') {
          hasActiveAngleSlider = true;
          nextAngle = useScaled ? (rep.angleDeg ?? rep.angle ?? GOLDEN_ANGLE_DEG) + amount * norm : val;
        } else if (action === 'spacing') {
          nextSpacing = clamp(
            useScaled ? (rep.spacing ?? 10) + amount * norm : val,
            0.5,
            400,
          );
        } else if (action === 'count') {
          nextCount = clamp(
            Math.round(useScaled ? rep.count + amount * norm : val),
            1,
            MAX_KINETIC_INSTANCES,
          );
        }
      };

      const explicitAngleSliders = new Set<string>();
      const explicitSpacingSliders = new Set<string>();
      const anyExplicitSlider = new Set<string>();

      for (const r of spec.reacts) {
        if (!r.on.startsWith('slider:')) continue;
        const sName = r.on.slice('slider:'.length);
        anyExplicitSlider.add(sName);
        if (r.do === 'angle') explicitAngleSliders.add(sName);
        if (r.do === 'spacing') explicitSpacingSliders.add(sName);
        if (r.target !== rep.id && r.target !== '*') continue;
        if (r.do !== 'angle' && r.do !== 'spacing' && r.do !== 'count') continue;
        const sDef = spec.sliders.find((s) => s.id.toLowerCase() === sName);
        if (sDef) applySliderParam(sDef, r.do, r.amount);
      }

      for (const sDef of spec.sliders) {
        const key = sDef.id.toLowerCase();
        const label = `${sDef.id} ${sDef.label}`;
        if (
          rep.layout === 'spiral' &&
          ANGLE_SLIDER_RE.test(label) &&
          !explicitAngleSliders.has(key)
        ) {
          applySliderParam(sDef, 'angle');
        } else if (
          SPACING_SLIDER_RE.test(label) &&
          !explicitSpacingSliders.has(key) &&
          !anyExplicitSlider.has(key)
        ) {
          applySliderParam(sDef, 'spacing');
        }
      }

      return {
        effective: {
          ...rep,
          angleDeg: nextAngle,
          spacing: nextSpacing,
          count: nextCount,
        },
        hasActiveAngleSlider,
      };
    };

    let ghostBudget = MAX_KINETIC_TRAIL_GHOSTS;

    // 1. Standalone shapes (skip pure template shapes used only by repeats)
    for (const shape of spec.shapes) {
      if (repeatSourceIds.has(shape.id)) continue;
      const baseX = shape.x ?? 0;
      const baseY = shape.y ?? 0;
      const targetMotions = spec.motions.filter((m) => m.target === shape.id || m.target === '*');
      const maxTrail = targetMotions.reduce((mx, m) => Math.max(mx, Math.round(m.trail ?? 0)), 0);
      const trailGap = targetMotions.find((m) => (m.trail ?? 0) > 0)?.gap ?? 0.025;
      const drawTrails = Math.min(maxTrail, ghostBudget);
      ghostBudget -= drawTrails;

      for (let g = drawTrails; g >= 1; g--) {
        const gt = evaluateNodeTransform(shape.id, currentTimeSec - g * trailGap, 0, 1);
        const alpha = (1 - g / (drawTrails + 1)) * 0.42;
        drawShapePrimitive(ctx, shape, gt, baseX, baseY, 0, 1, undefined, alpha, lightBg);
      }

      const mainT = evaluateNodeTransform(shape.id, currentTimeSec, 0, 1);
      drawShapePrimitive(ctx, shape, mainT, baseX, baseY, 0, 1, undefined, 1, lightBg);
      hitTargets.push({ id: shape.id, x: baseX + mainT.dx, y: baseY + mainT.dy, r: shapeRadius(shape) * mainT.scaleX });
    }

    // 2. Spatial repeat combinators (`fan`, `ring`, `spiral`, `row`, `grid`)
    let readoutSpiralAngle: number | null = null;
    let remainingInstances = MAX_KINETIC_INSTANCES;
    for (const rep of spec.repeats) {
      if (remainingInstances <= 0) break;
      const sourceShape =
        typeof rep.source === 'string'
          ? shapeById.get(rep.source) ?? { id: rep.id, kind: 'circle' as KineticShapeKind, r: 8, fill: '#38bdf8' }
          : rep.source;
      const resolved = resolveRepeatParams(rep);
      if (
        resolved.effective.layout === 'spiral' &&
        (resolved.hasActiveAngleSlider || spec.readout === true || typeof spec.readout === 'string') &&
        readoutSpiralAngle === null
      ) {
        readoutSpiralAngle = resolved.effective.angleDeg ?? GOLDEN_ANGLE_DEG;
      }
      const cappedRepeat: KineticRepeatSpec = {
        ...resolved.effective,
        count: Math.min(resolved.effective.count, remainingInstances),
      };
      const instances = computeRepeatInstances(cappedRepeat);
      remainingInstances -= instances.length;

      const repMotions = spec.motions.filter((m) => m.target === rep.id || m.target === '*');
      const maxTrail = repMotions.reduce((mx, m) => Math.max(mx, Math.round(m.trail ?? 0)), 0);
      const trailGap = repMotions.find((m) => (m.trail ?? 0) > 0)?.gap ?? 0.025;
      const repContainerT = evaluateNodeTransform(rep.id, currentTimeSec, 0, 1);
      const perTrail =
        maxTrail > 0 && ghostBudget > 0 && instances.length > 0
          ? Math.min(maxTrail, Math.floor(ghostBudget / instances.length))
          : 0;

      for (const inst of instances) {
        for (let g = perTrail; g >= 1; g--) {
          const gt = evaluateNodeTransform(rep.id, currentTimeSec - g * trailGap, inst.index, instances.length);
          const alpha = (1 - g / (perTrail + 1)) * 0.35;
          drawShapePrimitive(ctx, sourceShape, gt, inst.x, inst.y, inst.rotationRad, inst.scale, inst.colorOverride, alpha, lightBg);
        }
        ghostBudget = Math.max(0, ghostBudget - perTrail);

        const instT = evaluateNodeTransform(rep.id, currentTimeSec, inst.index, instances.length);
        drawShapePrimitive(ctx, sourceShape, instT, inst.x, inst.y, inst.rotationRad, inst.scale, inst.colorOverride, 1, lightBg);
      }

      hitTargets.push({
        id: rep.id,
        x: (rep.x ?? 0) + repContainerT.dx,
        y: (rep.y ?? 0) + repContainerT.dy,
        r: Math.max(24, rep.radius ?? 60),
      });
    }

    // Sync live readout badge (top-right corner).
    let readoutText = '';
    if (spec.readout !== false) {
      if (readoutSpiralAngle !== null && Math.abs(readoutSpiralAngle - GOLDEN_ANGLE_DEG) > 0.15) {
        readoutText = describeSpiralAngle(readoutSpiralAngle);
      } else if (typeof spec.readout === 'string') {
        readoutText =
          readoutSpiralAngle !== null && !spec.readout.includes('°')
            ? `${spec.readout} · ${describeSpiralAngle(readoutSpiralAngle)}`
            : spec.readout;
      } else if (readoutSpiralAngle !== null) {
        readoutText = describeSpiralAngle(readoutSpiralAngle);
      } else if (spec.readout === true) {
        readoutText = `${spec.bpm} BPM`;
      }
    }
    readoutEl.hidden = !readoutText;
    if (readoutText) {
      readoutEl.textContent = readoutText;
      readoutEl.classList.toggle('is-light-bg', lightBg);
      readoutEl.classList.toggle('is-dark-bg', !lightBg);
    }
    controlsEl.classList.toggle('is-light-bg', lightBg);
    controlsEl.classList.toggle('is-dark-bg', !lightBg);

    // 3. Algorithmic bar-chart sequences (e.g. live bubble sort)
    for (const barDef of spec.bars) {
      const frame = evaluateBarsFrame(barDef, currentTimeSec);
      const count = frame.values.length;
      if (count === 0) continue;
      const maxVal = Math.max(1, ...frame.values.map((v) => Math.abs(v)));
      const chartW = barDef.w ?? vw * 0.78;
      const chartH = barDef.h ?? vh * 0.62;
      const gap = barDef.gap ?? 6;
      const barW = Math.max(4, (chartW - gap * (count - 1)) / count);
      const t = evaluateNodeTransform(barDef.id, currentTimeSec, 0, 1);
      const ox = (barDef.x ?? 0) - chartW / 2 + t.dx;
      const oy = (barDef.y ?? chartH / 2) + t.dy;

      ctx.save();
      ctx.globalAlpha *= t.opacity;
      for (let i = 0; i < count; i++) {
        const val = Math.max(0, frame.values[i] ?? 0);
        const bh = Math.max(2, (val / maxVal) * chartH * t.scaleY);
        const bx = ox + i * (barW + gap);
        const by = oy - bh;
        ctx.fillStyle = frame.active.has(i)
          ? barDef.activeColor ?? '#f59e0b'
          : barDef.hueFrom !== undefined && barDef.hueTo !== undefined
            ? `hsl(${(barDef.hueFrom + (barDef.hueTo - barDef.hueFrom) * (count <= 1 ? 0 : i / (count - 1))).toFixed(1)}, 78%, 60%)`
            : barDef.color ?? '#38bdf8';
        ctx.fillRect(bx, by, barW, bh);
      }
      ctx.restore();
      hitTargets.push({ id: barDef.id, x: barDef.x ?? 0, y: barDef.y ?? 0, r: Math.max(chartW, chartH) / 2 });
    }

    ctx.restore();

    // Optional deterministic procedural film grain overlay.
    if (spec.grain && grainCanvas && typeof ctx.createPattern === 'function') {
      if (!grainPattern) grainPattern = ctx.createPattern(grainCanvas, 'repeat');
      if (grainPattern) {
        ctx.save();
        ctx.globalAlpha = 0.045;
        ctx.fillStyle = grainPattern;
        ctx.fillRect(0, 0, viewportW, viewportH);
        ctx.restore();
      }
    }
  };

  const pointerToWorld = (ev: PointerEvent | MouseEvent): { x: number; y: number } => {
    const rect = canvas.getBoundingClientRect();
    const px = ev.clientX - rect.left;
    const py = ev.clientY - rect.top;
    return {
      x: (px - lastOffsetX) / Math.max(1e-4, lastScale),
      y: (py - lastOffsetY) / Math.max(1e-4, lastScale),
    };
  };

  const hitTest = (wx: number, wy: number): string | null => {
    for (let i = hitTargets.length - 1; i >= 0; i--) {
      const t = hitTargets[i]!;
      if (Math.hypot(wx - t.x, wy - t.y) <= Math.max(18, t.r)) {
        return t.id;
      }
    }
    return null;
  };

  const onPointerDown = (ev: Event) => {
    unlockAudio();
    const pe = ev as PointerEvent;
    const pt = pointerToWorld(pe);
    const hitId = hitTest(pt.x, pt.y) ?? spec.shapes[0]?.id ?? spec.repeats[0]?.id ?? spec.bars[0]?.id ?? null;
    if (!hitId) return;
    clickPulses.set(hitId, currentTimeSec);
    for (const r of spec.reacts) {
      if (r.on === 'click' && (r.target === hitId || r.target === '*')) {
        fireTriggerSound(r);
      }
    }
    opts.onInteract?.({ kind: 'click', id: hitId, target: hitId });
    renderFrame(currentTimeSec);
  };

  const onPointerMove = (ev: Event) => {
    const pe = ev as PointerEvent;
    const pt = pointerToWorld(pe);
    const nextHover = hitTest(pt.x, pt.y);
    if (nextHover !== hoveredTarget) {
      hoveredTarget = nextHover;
      if (hoveredTarget) {
        for (const r of spec.reacts) {
          if (r.on === 'hover' && (r.target === hoveredTarget || r.target === '*')) {
            fireTriggerSound(r);
          }
        }
        opts.onInteract?.({ kind: 'hover', id: hoveredTarget, target: hoveredTarget });
      }
      if (!playing) renderFrame(currentTimeSec);
    }
  };

  const onPointerLeave = () => {
    if (hoveredTarget !== null) {
      hoveredTarget = null;
      if (!playing) renderFrame(currentTimeSec);
    }
  };

  const onKeyDown = (ev: Event) => {
    const ke = ev as KeyboardEvent;
    const key = String(ke.key ?? '').toLowerCase();
    if (!key) return;
    let matched = false;
    for (const r of spec.reacts) {
      if (r.on === `key:${key}`) {
        matched = true;
        unlockAudio();
        clickPulses.set(`${r.on}:${r.target}`, currentTimeSec);
        fireTriggerSound(r);
        opts.onInteract?.({ kind: 'key', id: key, target: r.target });
      }
    }
    if (matched) renderFrame(currentTimeSec);
  };

  canvas.addEventListener('pointerdown', onPointerDown);
  canvas.addEventListener('pointermove', onPointerMove);
  canvas.addEventListener('pointerleave', onPointerLeave);
  canvas.addEventListener('keydown', onKeyDown);

  const stepLoop = (nowMs: number) => {
    if (destroyed || !playing) return;
    const dt = lastWallMs > 0 ? clamp((nowMs - lastWallMs) / 1000, 0, 0.1) : 1 / 60;
    lastWallMs = nowMs;
    let nextTime = currentTimeSec + dt;
    if (clock.playing) {
      nextTime = clampAudioVisualDrift(nextTime, clock.getClockTimeSec()).timeSec;
    }
    renderFrame(nextTime);
    if (typeof requestAnimationFrame === 'function') {
      rafId = requestAnimationFrame(stepLoop);
    }
  };

  const startLoop = () => {
    if (destroyed || rafId !== null || typeof requestAnimationFrame !== 'function') return;
    lastWallMs = typeof performance !== 'undefined' ? performance.now() : Date.now();
    rafId = requestAnimationFrame(stepLoop);
  };

  const stopLoop = () => {
    if (rafId !== null && typeof cancelAnimationFrame === 'function') {
      cancelAnimationFrame(rafId);
    }
    rafId = null;
    lastWallMs = 0;
  };

  const setPaused = (paused: boolean) => {
    if (destroyed) return;
    const nextPlaying = !paused;
    if (nextPlaying === playing) return;
    playing = nextPlaying;
    syncPlayBtn();
    if (playing) {
      lastWallMs = 0;
      startLoop();
    } else {
      stopLoop();
    }
  };

  let resizeObserver: ResizeObserver | null = null;
  const onWinResize = () => resizeCanvas();
  if (typeof ResizeObserver === 'function') {
    resizeObserver = new ResizeObserver(() => resizeCanvas());
    resizeObserver.observe(container);
  } else if (typeof window !== 'undefined') {
    window.addEventListener('resize', onWinResize);
  }

  syncSliderDefaults();
  buildControls();
  resizeCanvas();
  if (playing) startLoop();

  return {
    update(nextSpec: KineticSpec) {
      if (destroyed) return;
      spec = normalizeKineticSpec(nextSpec);
      syncSliderDefaults();
      buildControls();
      renderFrame(currentTimeSec);
    },
    renderFrame(timeSec: number) {
      renderFrame(timeSec);
    },
    setPaused(paused: boolean) {
      setPaused(paused);
    },
    isPaused() {
      return !playing;
    },
    refresh() {
      renderFrame(currentTimeSec);
    },
    destroy() {
      if (destroyed) return;
      destroyed = true;
      stopLoop();
      resizeObserver?.disconnect();
      if (typeof window !== 'undefined') {
        window.removeEventListener('resize', onWinResize);
      }
      canvas.removeEventListener('pointerdown', onPointerDown);
      canvas.removeEventListener('pointermove', onPointerMove);
      canvas.removeEventListener('pointerleave', onPointerLeave);
      canvas.removeEventListener('keydown', onKeyDown);
      if (ownsClock) clock.destroy();
    },
  };
}
