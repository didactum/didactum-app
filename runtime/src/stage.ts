/**
 * Zero-dependency streaming Stage painter, deterministic StageClock, beat scrubber,
 * triple-fallback semantic touch dispatcher, and safe offline HTML serializer.
 *
 * Built as a sibling bundle (`assets/stage.js` + `assets/stage.css`) so the core
 * Study Kit bundle stays within its gzip ceiling.
 */

import { AudioMasterClock, type AudioContextLike } from './living-sheet/audio_clock.js';
import { pageLocale, type Locale } from './i18n.js';
import {
  hasKineticAudio,
  mountKinetic,
  type KineticController,
  type KineticInteractEvent,
  type KineticSpec,
} from './living-sheet/kinetic.js';
import {
  mountStack,
  type StackController,
  type StackInteractEvent,
  type StackSpec,
} from './living-sheet/stack.js';
import { stageDeltaIdentity } from './stageSignature.js';

const SVG_NS = 'http://www.w3.org/2000/svg';
const MSG_PREFIX = 'didactum:';
const STAGE_W = 1000;
const STAGE_H = 560;
const NODE_W = 148;
const NODE_H = 52;
const DEFAULT_CHARS_PER_SEC = 14;
const HAPTIC_MIN_INTERVAL_MS = 60;
const HAPTIC_WINDOW_MS = 1000;
const HAPTIC_WINDOW_MAX = 8;

const KIT_TAGS = new Set([
  'didactum-quiz',
  'didactum-flashcards',
  'didactum-stepper',
  'didactum-plot',
  'didactum-lab',
  'didactum-deck',
  'didactum-kinetic',
  'didactum-stack',
]);

/** Convert compact inline TeX expressions (`$\theta \approx 137.5^\circ$`) to crisp Unicode math. */
function formatInlineMath(raw: string): string {
  if (!raw.includes('$') && !raw.includes('\\')) return raw;
  const subMap: Record<string, string> = {
    '0': '₀', '1': '₁', '2': '₂', '3': '₃', '4': '₄',
    '5': '₅', '6': '₆', '7': '₇', '8': '₈', '9': '₉',
    n: 'ₙ', i: 'ᵢ', x: 'ₓ',
  };
  const supMap: Record<string, string> = {
    '0': '⁰', '1': '¹', '2': '²', '3': '³', '4': '⁴',
    '5': '⁵', '6': '⁶', '7': '⁷', '8': '⁸', '9': '⁹',
    '-': '⁻', '+': '⁺', n: 'ⁿ',
  };
  let s = raw
    .replace(/\$\$([\s\S]*?)\$\$/g, '$1')
    .replace(/(?<!\d)\$([^\s$](?:[^$]*[^\s$])?)\$(?!\d)/g, '$1');
  s = s
    .replace(/\\stackrel\{\?\}\{=\}/g, '=?')
    .replace(/\\stackrel\{([^{}]+)\}\{([^{}]+)\}/g, '$2($1)')
    .replace(/\\[dt]?frac\{([a-zA-Z0-9]+)\}\{([a-zA-Z0-9]+)\}/g, '$1/$2')
    .replace(/\\[dt]?frac\{([^{}]+)\}\{([^{}]+)\}/g, '($1)/($2)')
    .replace(/\\bar\{([^{}])\}/g, '$1\u0304')
    .replace(/\\hat\{([^{}])\}/g, '$1\u0302')
    .replace(/\\sqrt\{([a-zA-Z0-9])\}/g, '√$1')
    .replace(/\\sqrt\{([^{}]+)\}/g, '√($1)')
    .replace(/\^\{\\circ\}|\^\\circ/g, '°')
    .replace(/\\theta(?![a-zA-Z])/g, 'θ')
    .replace(/\\varphi(?![a-zA-Z])|\\phi(?![a-zA-Z])/g, 'φ')
    .replace(/\\pi(?![a-zA-Z])/g, 'π')
    .replace(/\\mu(?![a-zA-Z])/g, 'μ')
    .replace(/\\sigma(?![a-zA-Z])/g, 'σ')
    .replace(/\\omega(?![a-zA-Z])/g, 'ω')
    .replace(/\\lambda(?![a-zA-Z])/g, 'λ')
    .replace(/\\Delta(?![a-zA-Z])/g, 'Δ')
    .replace(/\\Sigma(?![a-zA-Z])/g, 'Σ')
    .replace(/\\alpha(?![a-zA-Z])/g, 'α')
    .replace(/\\beta(?![a-zA-Z])/g, 'β')
    .replace(/\\gamma(?![a-zA-Z])/g, 'γ')
    .replace(/\\approx(?![a-zA-Z])/g, '≈')
    .replace(/\\neq(?![a-zA-Z])|\\ne(?![a-zA-Z])/g, '≠')
    .replace(/\\leq(?![a-zA-Z])|\\le(?![a-zA-Z])/g, '≤')
    .replace(/\\geq(?![a-zA-Z])|\\ge(?![a-zA-Z])/g, '≥')
    .replace(/\\times(?![a-zA-Z])/g, '×')
    .replace(/\\div(?![a-zA-Z])/g, '÷')
    .replace(/\\cdot(?![a-zA-Z])/g, '·')
    .replace(/\\pm(?![a-zA-Z])/g, '±')
    .replace(/\\infty(?![a-zA-Z])/g, '∞')
    .replace(/\\implies(?![a-zA-Z])/g, '⇒')
    .replace(/\\iff(?![a-zA-Z])/g, '⇔')
    .replace(/\\to(?![a-zA-Z])|\\rightarrow(?![a-zA-Z])/g, '→')
    .replace(/\\int(?![a-zA-Z])/g, '∫')
    .replace(/\\,|\\;|\\:|\\!/g, ' ')
    .replace(/\\left|\\right/g, '')
    .replace(/_\{([^{}]+)\}/g, (_, g: string) => [...g].map((c) => subMap[c] ?? c).join(''))
    .replace(/_([0-9nix])/g, (_, c: string) => subMap[c] ?? c)
    .replace(/\^\{([^{}]+)\}/g, (_, g: string) => [...g].map((c) => supMap[c] ?? c).join(''))
    .replace(/\^([0-9n+-])/g, (_, c: string) => supMap[c] ?? c)
    .replace(/\s{2,}/g, ' ')
    .trim();
  return s;
}

const STAGE_UI: Record<
  Locale,
  { spotLie: string; reveal: string; cont: string; play: string; pause: string; step: string }
> = {
  en: { spotLie: 'Spot the lie on the board.', reveal: 'Reveal', cont: 'Continue', play: 'Play', pause: 'Pause', step: 'Step' },
  es: { spotLie: 'Encuentra la afirmación falsa en el tablero.', reveal: 'Mostrar', cont: 'Continuar', play: 'Reproducir', pause: 'Pausar', step: 'Paso' },
  'zh-Hans': { spotLie: '在画板上找出错误的那一项。', reveal: '显示答案', cont: '继续', play: '播放', pause: '暂停', step: '第' },
  hi: { spotLie: 'बोर्ड पर गलत कथन पहचानें।', reveal: 'दिखाएँ', cont: 'आगे बढ़ें', play: 'चलाएँ', pause: 'रोकें', step: 'चरण' },
  ar: { spotLie: 'حدّد العبارة الخاطئة على اللوح.', reveal: 'إظهار', cont: 'متابعة', play: 'تشغيل', pause: 'إيقاف مؤقت', step: 'الخطوة' },
  fr: { spotLie: 'Repérez l’affirmation fausse sur le tableau.', reveal: 'Révéler', cont: 'Continuer', play: 'Lire', pause: 'Pause', step: 'Étape' },
  pt: { spotLie: 'Encontre a afirmação falsa no quadro.', reveal: 'Revelar', cont: 'Continuar', play: 'Reproduzir', pause: 'Pausar', step: 'Passo' },
  de: { spotLie: 'Finde die falsche Aussage auf der Tafel.', reveal: 'Aufdecken', cont: 'Weiter', play: 'Abspielen', pause: 'Pause', step: 'Schritt' },
  ja: { spotLie: 'ボード上の誤りをタップしてください。', reveal: '答えを見る', cont: '続ける', play: '再生', pause: '一時停止', step: 'ステップ' },
  ko: { spotLie: '보드에서 틀린 내용을 찾아보세요.', reveal: '정답 보기', cont: '계속', play: '재생', pause: '일시정지', step: '단계' },
  ru: { spotLie: 'Найдите ошибку на доске.', reveal: 'Показать', cont: 'Продолжить', play: 'Играть', pause: 'Пауза', step: 'Шаг' },
  id: { spotLie: 'Temukan pernyataan yang salah di papan.', reveal: 'Tampilkan', cont: 'Lanjut', play: 'Putar', pause: 'Jeda', step: 'Langkah' },
};

function stageUi() {
  return STAGE_UI[pageLocale()] ?? STAGE_UI.en;
}

const ALLOWED_SVG_TAGS = new Set([
  'svg',
  'g',
  'defs',
  'symbol',
  'title',
  'desc',
  'path',
  'rect',
  'circle',
  'ellipse',
  'line',
  'polyline',
  'polygon',
  'text',
  'tspan',
  'marker',
  'clippath',
  'mask',
  'lineargradient',
  'radialgradient',
  'stop',
  'pattern',
]);

const ALLOWED_SVG_ATTRS = new Set([
  'id',
  'class',
  'viewbox',
  'xmlns',
  'width',
  'height',
  'x',
  'y',
  'x1',
  'y1',
  'x2',
  'y2',
  'cx',
  'cy',
  'r',
  'rx',
  'ry',
  'd',
  'points',
  'transform',
  'preserveaspectratio',
  'fill',
  'fill-opacity',
  'fill-rule',
  'stroke',
  'stroke-width',
  'stroke-opacity',
  'stroke-linecap',
  'stroke-linejoin',
  'stroke-dasharray',
  'stroke-dashoffset',
  'stroke-miterlimit',
  'opacity',
  'color',
  'font-family',
  'font-size',
  'font-weight',
  'font-style',
  'text-anchor',
  'dominant-baseline',
  'alignment-baseline',
  'letter-spacing',
  'dx',
  'dy',
  'rotate',
  'textlength',
  'marker-start',
  'marker-mid',
  'marker-end',
  'markerwidth',
  'markerheight',
  'refx',
  'refy',
  'orient',
  'markerunits',
  'offset',
  'stop-color',
  'stop-opacity',
  'gradientunits',
  'gradienttransform',
  'spreadmethod',
  'fx',
  'fy',
  'clip-path',
  'clip-rule',
  'mask',
  'role',
  'aria-label',
  'aria-hidden',
  'data-id',
  'data-label',
  'data-kind',
  'vector-effect',
  'paint-order',
  'shape-rendering',
  'visibility',
  'display',
]);

const SAFE_LOCAL_URL_RE = /^url\(\s*#[a-zA-Z0-9_-]+\s*\)$/i;

function hasUnsafeSvgRef(val: string): boolean {
  if (val.includes('\\') || val.includes('/*')) return true;
  if (/image-set|src\s*\(|expression\s*\(|javascript\s*:|@import/i.test(val)) return true;
  if (/url\s*\(/i.test(val) && !SAFE_LOCAL_URL_RE.test(val)) return true;
  return false;
}

const ALLOWED_SVG_STYLE_PROPS = new Set([
  'color',
  'fill',
  'fill-opacity',
  'fill-rule',
  'opacity',
  'stop-color',
  'stop-opacity',
  'stroke',
  'stroke-width',
  'stroke-opacity',
  'stroke-linecap',
  'stroke-linejoin',
  'stroke-dasharray',
  'stroke-dashoffset',
  'stroke-miterlimit',
  'font',
  'font-family',
  'font-size',
  'font-style',
  'font-weight',
  'font-variant',
  'letter-spacing',
  'text-anchor',
  'dominant-baseline',
  'alignment-baseline',
]);

function sanitizeSvgStyle(raw: string): string {
  const kept: string[] = [];
  for (const part of raw.split(';')) {
    const colon = part.indexOf(':');
    if (colon <= 0) continue;
    const prop = part.slice(0, colon).trim().toLowerCase();
    const val = part.slice(colon + 1).trim();
    if (!ALLOWED_SVG_STYLE_PROPS.has(prop) || !val) continue;
    if (hasUnsafeSvgRef(val)) continue;
    kept.push(`${prop}:${val}`);
  }
  return kept.join('; ');
}

function parseSafeSvgElement(rawSvg: string, label: string, fallbackW: number, fallbackH: number): SVGSVGElement | null {
  if (typeof DOMParser !== 'function') return null;
  const doc = new DOMParser().parseFromString(rawSvg, 'image/svg+xml');
  const root = doc.documentElement;
  if (!root || root.localName.toLowerCase() !== 'svg' || doc.querySelector('parsererror')) {
    return null;
  }
  const sanitizeNode = (node: Element) => {
    for (const child of [...node.children]) {
      if (!ALLOWED_SVG_TAGS.has(child.localName.toLowerCase())) {
        child.remove();
      } else {
        sanitizeNode(child);
      }
    }
    for (const attr of [...node.attributes]) {
      const name = attr.name.toLowerCase();
      const val = attr.value.trim();
      if (name === 'style') {
        const clean = sanitizeSvgStyle(val);
        if (clean) node.setAttribute('style', clean);
        else node.removeAttribute(attr.name);
        continue;
      }
      if (!ALLOWED_SVG_ATTRS.has(name)) {
        node.removeAttribute(attr.name);
        continue;
      }
      if (name === 'xmlns' && val !== SVG_NS) {
        node.removeAttribute(attr.name);
        continue;
      }
      if (hasUnsafeSvgRef(val)) {
        node.removeAttribute(attr.name);
      }
    }
  };
  sanitizeNode(root);
  const imported = document.importNode(root, true) as unknown as SVGSVGElement;
  const vbParts = (imported.getAttribute('viewBox') ?? '')
    .trim()
    .split(/[\s,]+/)
    .map(Number);
  const vbW = vbParts.length === 4 && fin(vbParts[2]) && vbParts[2] > 0 ? vbParts[2] : fallbackW;
  const vbH = vbParts.length === 4 && fin(vbParts[3]) && vbParts[3] > 0 ? vbParts[3] : fallbackH;
  if (!imported.getAttribute('width') && vbW > 0) imported.setAttribute('width', String(Math.round(vbW)));
  if (!imported.getAttribute('height') && vbH > 0) imported.setAttribute('height', String(Math.round(vbH)));
  if (!imported.getAttribute('role')) imported.setAttribute('role', 'img');
  if (!imported.getAttribute('aria-label') && label) imported.setAttribute('aria-label', label);
  return imported;
}

const SAFE_PATH_RE = /^[MmLlHhVvCcSsQqTtAaZz0-9.,+\-\sEe]*$/;
const SAFE_BIND_ATTRS = new Set([
  'opacity',
  'x',
  'y',
  'cx',
  'cy',
  'width',
  'height',
  'r',
  'stroke-width',
  'fill-opacity',
  'stroke-opacity',
]);

/* ---- Wire types (mirrors crates/stage ir.rs + session.rs) ---- */

export type LayoutKind = 'flow' | 'layered' | 'lanes' | 'axis' | 'free';
export type RelKind =
  | 'right-of'
  | 'left-of'
  | 'above'
  | 'below'
  | 'below-right-of'
  | 'below-left-of'
  | 'above-right-of'
  | 'above-left-of'
  | 'inside';
export type PulseKind = 'tick' | 'snap' | 'thud';
export type SemanticFeel = 'heavy' | 'sticky' | 'snap' | 'detent';
export type HapticKind = PulseKind | SemanticFeel;
export type KitTag =
  | 'didactum-quiz'
  | 'didactum-flashcards'
  | 'didactum-stepper'
  | 'didactum-plot'
  | 'didactum-lab'
  | 'didactum-deck'
  | 'didactum-kinetic'
  | 'didactum-stack';

export type PlaceSpec =
  | { at: 'auto' }
  | { at: 'rel'; rel: RelKind; of: string }
  | { at: 'local'; x: number; y: number };

export interface AnchorTiming {
  startMs: number;
  endMs?: number;
}

export type SayMarks = Record<string, AnchorTiming | number>;

export type WireOp =
  | { op: 'scene'; title: string }
  | {
      op: 'beat';
      n: number;
      wait?: string;
      prompt?: string;
      options?: string[];
      answer?: string | number;
    }
  | { op: 'gate'; n: number; wait: string }
  | { op: 'drop'; id: string }
  | { op: 'frame'; form: string; layout?: LayoutKind }
  | { op: 'clear' }
  | { op: 'glyph'; name: string; viewBox: [number, number, number, number]; d: string }
  | { op: 'put'; id: string; label: string; glyph?: string; place?: PlaceSpec; feel?: SemanticFeel | 'detent'; at?: string }
  | { op: 'link'; id: string; from: string; to: string; label?: string; at?: string }
  | { op: 'text'; id: string; text: string; place?: PlaceSpec; at?: string }
  | { op: 'svg'; id: string; label?: string; svg: string; width?: number; height?: number; place?: PlaceSpec; at?: string }
  | { op: 'mark'; target: string; mark: string; why?: string; hidden?: boolean; at?: string; feel?: SemanticFeel | 'detent' }
  | {
      op: 'handle';
      id: string;
      param: string;
      min: number;
      max: number;
      value: number;
      label?: string;
      feel?: SemanticFeel | 'detent';
      detent?: number;
      at?: string;
    }
  | { op: 'bind'; target: string; attr: string; expr: string }
  | { op: 'note'; id: string; atMs: number; durMs: number; hz: number; voice?: string; at?: string }
  | { op: 'field'; id: string; expr: string; params?: [string, number][] }
  | { op: 'pulse'; atMs: number; kind: PulseKind; feel?: SemanticFeel | 'detent'; at?: string }
  | { op: 'embed'; id: string; tag: KitTag; json: unknown }
  | {
      op: 'say';
      text: string;
      marks?: SayMarks;
      anchors?: Record<string, { word: string; start: number; end: number }>;
      durationMs?: number;
    }
  | { op: string; [key: string]: unknown };

export interface StageDelta {
  stageId?: string;
  stage_id?: string;
  seq: number;
  ir: number;
  frame: string;
  ops: WireOp[];
}

export interface StagePulseMessage {
  kind: HapticKind;
  atMs?: number;
  target?: string;
}

export interface ParsedAnchor {
  id: string;
  phrase: string;
  charStart: number;
  charEnd: number;
  startMs: number;
  endMs: number;
}

export interface ParsedSay {
  cleanText: string;
  durationMs: number;
  anchors: ParsedAnchor[];
}

export interface HapticResult {
  kind: HapticKind;
  channel: 'native' | 'audio' | 'visual' | 'throttled';
  nativeFired: boolean;
  audioFired: boolean;
  visualFired: boolean;
}

export interface StageNode {
  id: string;
  kind: 'put' | 'text';
  frame: string;
  label: string;
  glyph: string;
  place: PlaceSpec;
  x: number;
  y: number;
  pinned: boolean;
  needsRel: boolean;
  marks: string[];
  feel?: SemanticFeel;
  order: number;
}

export interface StageLink {
  id: string;
  frame: string;
  from: string;
  to: string;
  label: string;
  marks: string[];
}

export interface StageHandle {
  id: string;
  frame: string;
  param: string;
  label?: string;
  min: number;
  max: number;
  value: number;
  feel?: SemanticFeel;
  detent?: number;
}

export interface StageWait {
  id: string;
  beat: number;
  prompt: string;
  options: string[];
  resolved: boolean;
  response?: string;
}

export interface StageFrame {
  name: string;
  form: string;
  layout: LayoutKind;
}

export interface StageGlyph {
  name: string;
  viewBox: [number, number, number, number];
  d: string;
}

export interface StageEmbed {
  id: string;
  frame: string;
  tag: KitTag;
  json: unknown;
}

export interface StageSvg {
  id: string;
  frame: string;
  label: string;
  svg: string;
  width: number;
  height: number;
}

export interface StageField {
  id: string;
  frame: string;
  expr: string;
  params: [string, number][];
}

export interface StageNote {
  id: string;
  frame: string;
  atMs: number;
  durMs: number;
  hz: number;
  voice: string;
}

export interface StageBind {
  target: string;
  attr: string;
  expr: string;
}

export interface LieMeta {
  target: string;
  why: string;
  revealed: boolean;
  found: boolean;
}

export interface StageSceneState {
  stageId: string;
  title: string;
  beat: number;
  maxBeat: number;
  frames: Map<string, StageFrame>;
  glyphs: Map<string, StageGlyph>;
  nodes: Map<string, StageNode>;
  links: Map<string, StageLink>;
  handles: Map<string, StageHandle>;
  svgs: Map<string, StageSvg>;
  embeds: Map<string, StageEmbed>;
  fields: Map<string, StageField>;
  notes: Map<string, StageNote>;
  binds: StageBind[];
  waits: Map<string, StageWait>;
  sayHistory: ParsedSay[];
  params: Record<string, number>;
  missedConcepts: string[];
  nextOrder: number;
  /** Internal lie state — `why` is NEVER written to DOM before reveal. */
  lies: Map<string, LieMeta>;
  misses: Set<string>;
  hasSoundOps: boolean;
}

export interface StageContextEmit {
  step: number;
  stepCount: number;
  params?: Record<string, number>;
  missedConcepts?: string[];
  stage: string;
}

export interface StageOptions {
  port?: MessagePort;
  haptics?: HapticDispatcher;
  clock?: StageClock;
  onContext?: (ctx: StageContextEmit) => void;
  audioEnabled?: boolean;
  muted?: boolean;
  offline?: boolean;
}

/* ---- Helpers ---- */

const fin = Number.isFinite;
const round2 = (n: number): number => Math.round(n * 100) / 100;
const clamp = (n: number, lo: number, hi: number): number => Math.min(Math.max(n, lo), hi);

function fnv1a(str: string): string {
  let h = 0x811c9dc5;
  for (let i = 0; i < str.length; i++) {
    h ^= str.charCodeAt(i);
    h = Math.imul(h, 0x01000193);
  }
  return (h >>> 0).toString(16).padStart(8, '0');
}

export function escapeHtml(input: string): string {
  return String(input)
    .replace(/&/g, '&amp;')
    .replace(/</g, '&lt;')
    .replace(/>/g, '&gt;')
    .replace(/"/g, '&quot;')
    .replace(/'/g, '&#39;');
}

export function escapeScript(raw: string): string {
  return String(raw).replace(/<\//g, '\\u003c/').replace(/<!--/g, '\\u003c!--');
}

function parseSayMarkSpec(markRaw: string, explicitWhy?: string): { name: string; why?: string; feel?: SemanticFeel } {
  let name = String(markRaw || '').trim();
  let why = explicitWhy;
  let feel: SemanticFeel | undefined;

  // Support inline `lie why:"..."` or `lie why='...'` if a compiler encodes it inside mark.
  const whyMatch = /\bwhy\s*:\s*(?:"([^"]*)"|'([^']*)'|(\S+))/i.exec(name);
  if (whyMatch) {
    if (why === undefined) why = whyMatch[1] ?? whyMatch[2] ?? whyMatch[3];
    name = (name.slice(0, whyMatch.index) + name.slice(whyMatch.index + whyMatch[0].length)).trim();
  }

  const feelMatch = /^(?:feel:)?(heavy|sticky|snap|detent)$/i.exec(name);
  if (feelMatch) {
    feel = feelMatch[1].toLowerCase() as SemanticFeel;
    name = `feel:${feel}`;
  } else if (name.toLowerCase().startsWith('lie')) {
    name = 'lie';
  }
  return { name, why, feel };
}

/**
 * Parses word-anchored bookmarks (`say "Which is [zero]{z}."`) and computes
 * deterministic timestamps — explicit `marks` win, otherwise char-proportion fallback.
 */
export function parseSayAnchors(
  rawText: string,
  baseStartMs = 0,
  marks?: SayMarks,
  durationMs?: number,
): ParsedSay {
  const input = String(rawText ?? '');
  const rawAnchors: { id: string; phrase: string; charStart: number; charEnd: number }[] = [];
  let cleanText = '';
  let i = 0;

  while (i < input.length) {
    if (input[i] === '[') {
      const closeBracket = input.indexOf(']', i + 1);
      if (closeBracket !== -1 && input[closeBracket + 1] === '{') {
        const closeBrace = input.indexOf('}', closeBracket + 2);
        if (closeBrace !== -1) {
          const phrase = input.slice(i + 1, closeBracket);
          const id = input.slice(closeBracket + 2, closeBrace).trim();
          const charStart = cleanText.length;
          cleanText += phrase;
          const charEnd = cleanText.length;
          if (id) rawAnchors.push({ id, phrase, charStart, charEnd });
          i = closeBrace + 1;
          continue;
        }
      }
    }
    cleanText += input[i++];
  }

  const totalChars = Math.max(1, cleanText.length);
  const spanMs =
    typeof durationMs === 'number' && fin(durationMs) && durationMs > 0
      ? Math.round(durationMs)
      : Math.max(600, Math.round((cleanText.length / DEFAULT_CHARS_PER_SEC) * 1000));

  const anchors: ParsedAnchor[] = rawAnchors.map((a) => {
    const supplied = marks?.[a.id];
    if (typeof supplied === 'number' && fin(supplied)) {
      const startMs = Math.round(baseStartMs + supplied);
      const frac = Math.max(0.05, (a.charEnd - a.charStart) / totalChars);
      return { ...a, startMs, endMs: Math.round(startMs + frac * spanMs) };
    }
    if (supplied && typeof supplied === 'object' && fin(supplied.startMs)) {
      const startMs = Math.round(baseStartMs + supplied.startMs);
      const endMs =
        typeof supplied.endMs === 'number' && fin(supplied.endMs)
          ? Math.round(baseStartMs + supplied.endMs)
          : Math.round(startMs + Math.max(120, ((a.charEnd - a.charStart) / totalChars) * spanMs));
      return { ...a, startMs, endMs };
    }
    const startMs = Math.round(baseStartMs + (a.charStart / totalChars) * spanMs);
    const endMs = Math.round(baseStartMs + (a.charEnd / totalChars) * spanMs);
    return { ...a, startMs, endMs };
  });

  return { cleanText, durationMs: spanMs, anchors };
}

/* ---- Deterministic StageClock ---- */

interface ClockCue {
  id: number;
  anchor: string;
  offsetMs: number;
  fireAtMs: number;
  fired: boolean;
  fn: () => void;
}

export class StageClock {
  private _timeMs = 0;
  private _durationMs = 0;
  private _playing = false;
  private _rate = 1;
  private _anchors = new Map<string, { startMs: number; endMs: number }>();
  private _cues: ClockCue[] = [];
  private _nextCueId = 1;
  private _heldBy: string | null = null;
  private _holdAtMs: number | null = null;
  private _onTime?: (ms: number, dur: number) => void;
  private _rafId: number | null = null;
  private _lastRafMs = 0;

  constructor(opts?: { onTime?: (ms: number, dur: number) => void }) {
    this._onTime = opts?.onTime;
  }

  get timeMs(): number {
    return this._timeMs;
  }

  get durationMs(): number {
    return this._durationMs;
  }

  get playing(): boolean {
    return this._playing;
  }

  get heldBy(): string | null {
    return this._heldBy;
  }

  get rate(): number {
    return this._rate;
  }

  set rate(v: number) {
    if (fin(v) && v > 0) this._rate = clamp(v, 0.25, 4);
  }

  registerAnchor(name: string, startMs: number, endMs?: number): void {
    const start = Math.max(0, Math.round(startMs));
    const end = typeof endMs === 'number' && fin(endMs) ? Math.max(start, Math.round(endMs)) : start + 200;
    this._anchors.set(name, { startMs: start, endMs: end });
    if (end > this._durationMs) this._durationMs = end;
    for (const cue of this._cues) {
      if (cue.anchor === name) {
        cue.fireAtMs = Math.max(0, start + cue.offsetMs);
      }
    }
  }

  getAnchor(name: string): { startMs: number; endMs: number } | undefined {
    return this._anchors.get(name);
  }

  extendDuration(endMs: number): void {
    if (fin(endMs) && endMs > this._durationMs) this._durationMs = Math.round(endMs);
  }

  registerCue(anchor: string, fn: () => void, offsetMs = 0): () => void {
    const clean = anchor.startsWith('@') ? anchor.slice(1) : anchor;
    const found = this._anchors.get(clean);
    const base = found ? found.startMs : this._durationMs;
    const id = this._nextCueId++;
    const cue: ClockCue = {
      id,
      anchor: clean,
      offsetMs,
      fireAtMs: Math.max(0, base + offsetMs),
      fired: false,
      fn,
    };
    this._cues.push(cue);
    if (found && this._timeMs >= cue.fireAtMs && !this._heldBy) {
      cue.fired = true;
      cue.fn();
    }
    return () => {
      this._cues = this._cues.filter((c) => c.id !== id);
    };
  }

  clearCues(): void {
    this._cues = [];
    this._anchors.clear();
    this._timeMs = 0;
    this._durationMs = 0;
    this._heldBy = null;
    this._holdAtMs = null;
  }

  setHold(waitId: string | null, atMs?: number): void {
    this._heldBy = waitId;
    this._holdAtMs = waitId !== null ? (typeof atMs === 'number' ? atMs : this._timeMs) : null;
    if (waitId !== null) this.pause();
  }

  releaseHold(waitId?: string): boolean {
    if (this._heldBy === null) return false;
    if (waitId !== undefined && this._heldBy !== waitId) return false;
    this._heldBy = null;
    this._holdAtMs = null;
    return true;
  }

  play(): void {
    if (this._heldBy !== null || this._playing) return;
    this._playing = true;
    this._startLoop();
  }

  pause(): void {
    this._playing = false;
    if (this._rafId !== null && typeof cancelAnimationFrame === 'function') {
      cancelAnimationFrame(this._rafId);
    }
    this._rafId = null;
  }

  advance(dtMs: number): void {
    if (!fin(dtMs) || dtMs <= 0 || this._heldBy !== null) return;
    let next = this._timeMs + dtMs * this._rate;
    if (this._durationMs > 0 && next >= this._durationMs) {
      next = this._durationMs;
      this.pause();
    }
    this._moveTo(next, true);
  }

  seek(ms: number): void {
    const target = clamp(fin(ms) ? ms : 0, 0, Math.max(0, this._durationMs));
    if (this._heldBy !== null && this._holdAtMs !== null && target > this._holdAtMs) {
      this._moveTo(this._holdAtMs, false);
      return;
    }
    if (target < this._timeMs) {
      for (const cue of this._cues) {
        if (cue.fireAtMs > target) cue.fired = false;
      }
    }
    this._moveTo(target, true);
  }

  destroy(): void {
    this.pause();
    this._cues = [];
  }

  private _moveTo(target: number, fireCues: boolean): void {
    this._timeMs = target;
    if (fireCues) {
      const due = this._cues
        .filter((c) => !c.fired && c.fireAtMs <= this._timeMs)
        .sort((a, b) => a.fireAtMs - b.fireAtMs || a.id - b.id);
      for (const cue of due) {
        if (this._heldBy !== null) break;
        cue.fired = true;
        cue.fn();
      }
    }
    this._onTime?.(this._timeMs, this._durationMs);
  }

  private _startLoop(): void {
    if (typeof requestAnimationFrame !== 'function') return;
    this._lastRafMs = typeof performance !== 'undefined' ? performance.now() : Date.now();
    const tick = (now: number) => {
      if (!this._playing) return;
      const dt = Math.max(0, Math.min(250, now - this._lastRafMs));
      this._lastRafMs = now;
      this.advance(dt);
      if (this._playing) this._rafId = requestAnimationFrame(tick);
    };
    this._rafId = requestAnimationFrame(tick);
  }
}

/* ---- Triple-fallback semantic touch dispatcher ---- */

const CLICK_FREQ: Record<HapticKind, number> = {
  heavy: 170,
  thud: 135,
  sticky: 410,
  detent: 880,
  snap: 1200,
  tick: 1850,
};

const CLICK_DUR_SEC: Record<HapticKind, number> = {
  heavy: 0.004,
  thud: 0.004,
  sticky: 0.003,
  detent: 0.0025,
  snap: 0.0025,
  tick: 0.002,
};

export class HapticDispatcher {
  private _lastMs = -Infinity;
  private _window: number[] = [];
  private _ctx: AudioContext | null = null;
  private _ctxFailed = false;
  private _muted: boolean;
  private _now: () => number;
  private _minIntervalMs: number;
  private _windowMax: number;
  private _onPulse?: (kind: HapticKind) => void;
  private _timers = new WeakMap<Element, ReturnType<typeof setTimeout>>();

  constructor(opts?: {
    muted?: boolean;
    now?: () => number;
    minIntervalMs?: number;
    windowMax?: number;
    onPulse?: (kind: HapticKind) => void;
  }) {
    this._muted = opts?.muted ?? false;
    this._now = opts?.now ?? (() => (typeof performance !== 'undefined' ? performance.now() : Date.now()));
    this._minIntervalMs = opts?.minIntervalMs ?? HAPTIC_MIN_INTERVAL_MS;
    this._windowMax = opts?.windowMax ?? HAPTIC_WINDOW_MAX;
    this._onPulse = opts?.onPulse;
  }

  setPulseSink(cb: ((kind: HapticKind) => void) | undefined): void {
    this._onPulse = cb;
  }

  get muted(): boolean {
    return this._muted;
  }

  set muted(v: boolean) {
    this._muted = Boolean(v);
  }

  /**
   * Pseudo-haptic pointer gain multiplier (critical on MacBook Neo mechanical trackpad):
   * - `heavy`: steady viscous resistance
   * - `sticky`: slows pointer strongly when inside a detent/target radius
   * - `snap`: slight release boost outside detent
   */
  applyPointerGain(rawDelta: number, feel?: SemanticFeel, nearDetent = false): number {
    if (!fin(rawDelta)) return 0;
    switch (feel) {
      case 'heavy':
        return rawDelta * 0.45;
      case 'sticky':
        return rawDelta * (nearDetent ? 0.25 : 0.75);
      case 'snap':
        return rawDelta * (nearDetent ? 0.35 : 1.15);
      case 'detent':
        return rawDelta * (nearDetent ? 0.3 : 1.0);
      default:
        return rawDelta;
    }
  }

  trigger(kind: HapticKind, visualTarget?: Element | null): HapticResult {
    const now = this._now();
    this._window = this._window.filter((t) => now - t < HAPTIC_WINDOW_MS);
    if (now - this._lastMs < this._minIntervalMs || this._window.length >= this._windowMax) {
      return { kind, channel: 'throttled', nativeFired: false, audioFired: false, visualFired: false };
    }
    this._lastMs = now;
    this._window.push(now);

    // 1. macOS Force Touch bridge callback (injected by native host or MessagePort).
    let nativeFired = false;
    const bridge =
      typeof window !== 'undefined'
        ? (window as unknown as { __didactumHaptic?: (k: HapticKind) => unknown }).__didactumHaptic
        : undefined;
    if (typeof bridge === 'function') {
      try {
        bridge(kind);
        nativeFired = true;
      } catch {
        nativeFired = false;
      }
    }
    if (!nativeFired && this._onPulse) {
      try {
        this._onPulse(kind);
      } catch {
        // Closed host port — fall through to audio + visual.
      }
    }

    // 2. 2–4 ms filtered Web Audio click fallback (lazy AudioContext, gracefully no-ops).
    const audioFired = !nativeFired && !this._muted ? this._playAudioClick(kind) : false;

    // 3. Pseudo-haptic spring settle visual response (ALWAYS runs — mandatory for MacBook Neo).
    const visualFired = this._triggerVisualSettle(kind, visualTarget ?? null);

    const channel = nativeFired ? 'native' : audioFired ? 'audio' : 'visual';
    return { kind, channel, nativeFired, audioFired, visualFired };
  }

  playTone(hz: number, durMs: number, voice = 'sine'): boolean {
    if (this._muted || !fin(hz) || hz <= 0 || !fin(durMs) || durMs <= 0) return false;
    const ctx = this._ensureAudio();
    if (!ctx) return false;
    try {
      const osc = ctx.createOscillator();
      const gain = ctx.createGain();
      osc.type =
        voice === 'square' || voice === 'triangle' || voice === 'sawtooth' ? voice : 'sine';
      osc.frequency.value = hz;
      const now = ctx.currentTime;
      const dur = Math.max(0.02, Math.min(8, durMs / 1000));
      gain.gain.setValueAtTime(0.0001, now);
      gain.gain.linearRampToValueAtTime(0.12, now + 0.01);
      gain.gain.exponentialRampToValueAtTime(0.0001, now + dur);
      osc.connect(gain);
      gain.connect(ctx.destination);
      osc.start(now);
      osc.stop(now + dur + 0.02);
      return true;
    } catch {
      return false;
    }
  }

  destroy(): void {
    if (this._ctx && typeof this._ctx.close === 'function') {
      try {
        void this._ctx.close();
      } catch {}
    }
    this._ctx = null;
  }

  private _ensureAudio(): AudioContext | null {
    if (this._ctx) return this._ctx;
    if (this._ctxFailed || typeof window === 'undefined') return null;
    const Ctor =
      (window as unknown as { AudioContext?: typeof AudioContext; webkitAudioContext?: typeof AudioContext })
        .AudioContext ??
      (window as unknown as { webkitAudioContext?: typeof AudioContext }).webkitAudioContext;
    if (typeof Ctor !== 'function') {
      return null;
    }
    try {
      this._ctx = new Ctor();
      if (this._ctx.state === 'suspended' && typeof this._ctx.resume === 'function') {
        void this._ctx.resume().catch(() => {});
      }
      return this._ctx;
    } catch {
      this._ctxFailed = true;
      return null;
    }
  }

  private _playAudioClick(kind: HapticKind): boolean {
    const ctx = this._ensureAudio();
    if (!ctx) return false;
    try {
      const durSec = CLICK_DUR_SEC[kind];
      const sr = ctx.sampleRate || 44100;
      const len = Math.max(1, Math.round(sr * durSec));
      const buf = ctx.createBuffer(1, len, sr);
      const data = buf.getChannelData(0);
      for (let i = 0; i < len; i++) {
        const env = 1 - i / len;
        data[i] = (i === 0 ? 1 : (Math.sin(i * 1.7) * 0.6)) * env;
      }
      const src = ctx.createBufferSource();
      src.buffer = buf;
      const filter = ctx.createBiquadFilter();
      filter.type = 'bandpass';
      filter.frequency.value = CLICK_FREQ[kind];
      filter.Q.value = kind === 'heavy' || kind === 'thud' ? 1.5 : 3.0;
      const gain = ctx.createGain();
      gain.gain.value = kind === 'heavy' || kind === 'thud' ? 0.35 : 0.22;
      src.connect(filter);
      filter.connect(gain);
      gain.connect(ctx.destination);
      src.start();
      return true;
    } catch {
      return false;
    }
  }

  private _triggerVisualSettle(kind: HapticKind, target: Element | null): boolean {
    if (!target) return false;
    const prev = this._timers.get(target);
    if (prev) clearTimeout(prev);
    target.setAttribute('data-pulse', kind);
    target.classList.remove('ds-pulse-heavy', 'ds-pulse-sticky', 'ds-pulse-snap', 'ds-pulse-tick', 'ds-pulse-thud');
    target.classList.add(`ds-pulse-${kind}`);
    const timer = setTimeout(() => {
      target.classList.remove(`ds-pulse-${kind}`);
      if (target.getAttribute('data-pulse') === kind) target.removeAttribute('data-pulse');
      this._timers.delete(target);
    }, 240);
    this._timers.set(target, timer);
    return true;
  }
}

/* ---- Deterministic pinned state reducer & sceneHash ---- */

export function createEmptyState(stageId = ''): StageSceneState {
  return {
    stageId,
    title: '',
    beat: 0,
    maxBeat: 0,
    frames: new Map(),
    glyphs: new Map(),
    nodes: new Map(),
    links: new Map(),
    handles: new Map(),
    svgs: new Map(),
    embeds: new Map(),
    fields: new Map(),
    notes: new Map(),
    binds: [],
    waits: new Map(),
    sayHistory: [],
    params: {},
    missedConcepts: [],
    nextOrder: 0,
    lies: new Map(),
    misses: new Set(),
    hasSoundOps: false,
  };
}

function autoSlot(order: number, frameOffset: number): { x: number; y: number } {
  const cols = 4;
  const col = order % cols;
  const row = Math.floor(order / cols);
  return {
    x: round2(140 + col * 220),
    y: round2(110 + row * 120 + frameOffset),
  };
}

function relOffset(of: StageNode, rel: RelKind): { x: number; y: number } {
  switch (rel) {
    case 'right-of':
      return { x: round2(of.x + 244), y: of.y };
    case 'left-of':
      return { x: round2(of.x - 244), y: of.y };
    case 'above':
      return { x: of.x, y: round2(of.y - 116) };
    case 'below':
      return { x: of.x, y: round2(of.y + 116) };
    case 'below-right-of':
      return { x: round2(of.x + 244), y: round2(of.y + 116) };
    case 'below-left-of':
      return { x: round2(of.x - 244), y: round2(of.y + 116) };
    case 'above-right-of':
      return { x: round2(of.x + 244), y: round2(of.y - 116) };
    case 'above-left-of':
      return { x: round2(of.x - 244), y: round2(of.y - 116) };
    case 'inside':
      return { x: of.x, y: round2(of.y + 22) };
  }
}

function placeNode(state: StageSceneState, place: PlaceSpec, order: number, frame: string): { x: number; y: number; needsRel: boolean } {
  const frameIdx = [...state.frames.keys()].indexOf(frame);
  const frameOffset = frameIdx > 0 ? frameIdx * 18 : 0;

  if (place.at === 'local') {
    return {
      x: round2(clamp(place.x, 0, 1000) * ((STAGE_W - 140) / 1000) + 70),
      y: round2(clamp(place.y, 0, 1000) * ((STAGE_H - 100) / 1000) + 50),
      needsRel: false,
    };
  }
  if (place.at === 'rel') {
    const anchor = state.nodes.get(place.of);
    if (anchor) return { ...relOffset(anchor, place.rel), needsRel: false };
    return { ...autoSlot(order, frameOffset), needsRel: true };
  }
  return { ...autoSlot(order, frameOffset), needsRel: false };
}

function settleDeferredOnBeat(state: StageSceneState): void {
  // Only on a `beat` op do deferred relative placements resolve — pinned nodes stay put otherwise.
  const pending = [...state.nodes.values()].filter((n) => n.needsRel && n.place.at === 'rel');
  for (const node of pending) {
    if (node.place.at !== 'rel') continue;
    const anchor = state.nodes.get(node.place.of);
    if (anchor) {
      const pos = relOffset(anchor, node.place.rel);
      node.x = pos.x;
      node.y = pos.y;
      node.needsRel = false;
    }
  }
}

export interface ApplyOpEffects {
  pulses: { kind: HapticKind; target?: string }[];
  notes: StageNote[];
  newWait?: StageWait;
  newSay?: ParsedSay;
  markCues: { anchor: string; target: string; mark: string; why?: string; feel?: SemanticFeel }[];
}

export function applyDeltaToState(state: StageSceneState, delta: StageDelta): ApplyOpEffects {
  const effects: ApplyOpEffects = { pulses: [], notes: [], markCues: [] };
  const sid = delta.stageId ?? delta.stage_id;
  if (sid && !state.stageId) state.stageId = sid;
  const frame = delta.frame ?? '';

  for (const op of delta.ops ?? []) {
    switch (op.op) {
      case 'scene':
        if (
          state.nodes.size > 0 ||
          state.links.size > 0 ||
          state.handles.size > 0 ||
          state.svgs.size > 0 ||
          state.embeds.size > 0 ||
          state.fields.size > 0 ||
          state.notes.size > 0 ||
          state.lies.size > 0
        ) {
          state.nodes.clear();
          state.links.clear();
          state.handles.clear();
          state.svgs.clear();
          state.embeds.clear();
          state.fields.clear();
          state.notes.clear();
          state.binds = [];
          state.lies.clear();
          state.misses.clear();
          state.nextOrder = 0;
        }
        if (typeof op.title === 'string') state.title = op.title;
        break;
      case 'beat':
      case 'gate': {
        const n = typeof op.n === 'number' && fin(op.n) ? op.n : state.beat + 1;
        state.beat = n;
        if (n > state.maxBeat) state.maxBeat = n;
        settleDeferredOnBeat(state);
        if (typeof op.wait === 'string' && op.wait.trim()) {
          const waitId = op.wait.trim();
          const wait: StageWait = {
            id: waitId,
            beat: n,
            prompt: 'prompt' in op && typeof op.prompt === 'string' ? op.prompt : '',
            options: 'options' in op && Array.isArray(op.options) ? op.options.map(String) : [],
            resolved: false,
          };
          state.waits.set(waitId, wait);
          effects.newWait = wait;
        }
        break;
      }
      case 'frame': {
        const form = typeof op.form === 'string' ? op.form : 'board';
        const layout = (typeof op.layout === 'string' ? op.layout : 'flow') as LayoutKind;
        state.frames.set(frame, { name: frame, form, layout });
        break;
      }
      case 'clear': {
        for (const [id, node] of state.nodes) if (node.frame === frame) state.nodes.delete(id);
        for (const [id, link] of state.links) if (link.frame === frame) state.links.delete(id);
        for (const [id, h] of state.handles) if (h.frame === frame) state.handles.delete(id);
        for (const [id, s] of state.svgs) if (s.frame === frame) state.svgs.delete(id);
        for (const [id, em] of state.embeds) if (em.frame === frame) state.embeds.delete(id);
        for (const [id, f] of state.fields) if (f.frame === frame) state.fields.delete(id);
        for (const [id, note] of state.notes) if (note.frame === frame) state.notes.delete(id);
        break;
      }
      case 'drop': {
        const id = String(op.id ?? '');
        state.nodes.delete(id);
        state.links.delete(id);
        state.handles.delete(id);
        state.svgs.delete(id);
        state.embeds.delete(id);
        state.fields.delete(id);
        state.notes.delete(id);
        state.lies.delete(id);
        state.misses.delete(id);
        break;
      }
      case 'glyph': {
        const name = String(op.name ?? '');
        const vb: [number, number, number, number] =
          Array.isArray(op.viewBox) && op.viewBox.length === 4
            ? [Number(op.viewBox[0]), Number(op.viewBox[1]), Number(op.viewBox[2]), Number(op.viewBox[3])]
            : [0, 0, 24, 24];
        const d = typeof op.d === 'string' && SAFE_PATH_RE.test(op.d) ? op.d : '';
        if (name && d) state.glyphs.set(name, { name, viewBox: vb, d });
        break;
      }
      case 'put': {
        const id = String(op.id ?? '');
        if (!id) break;
        const existing = state.nodes.get(id);
        const place = (op.place && typeof op.place === 'object' ? op.place : { at: 'auto' }) as PlaceSpec;
        if (existing) {
          existing.label = String(op.label ?? existing.label);
          existing.glyph = typeof op.glyph === 'string' ? op.glyph : existing.glyph;
          existing.frame = frame;
          // Keep pinned coordinates untouched while updating text/glyph in place!
        } else {
          const order = state.nextOrder++;
          const pos = placeNode(state, place, order, frame);
          state.nodes.set(id, {
            id,
            kind: 'put',
            frame,
            label: String(op.label ?? ''),
            glyph: typeof op.glyph === 'string' ? op.glyph : '',
            place,
            x: pos.x,
            y: pos.y,
            pinned: true,
            needsRel: pos.needsRel,
            marks: [],
            order,
          });
        }
        break;
      }
      case 'text': {
        const id = String(op.id ?? '');
        if (!id) break;
        const existing = state.nodes.get(id);
        const place = (op.place && typeof op.place === 'object' ? op.place : { at: 'auto' }) as PlaceSpec;
        if (existing) {
          existing.label = String(op.text ?? existing.label);
          existing.frame = frame;
        } else {
          const order = state.nextOrder++;
          const pos = placeNode(state, place, order, frame);
          state.nodes.set(id, {
            id,
            kind: 'text',
            frame,
            label: String(op.text ?? ''),
            glyph: '',
            place,
            x: pos.x,
            y: pos.y,
            pinned: true,
            needsRel: pos.needsRel,
            marks: [],
            order,
          });
        }
        break;
      }
      case 'svg': {
        const id = String(op.id ?? '');
        const svg = typeof op.svg === 'string' ? op.svg.trim() : '';
        if (!id || !svg) break;
        const width = fin(Number(op.width)) && Number(op.width) > 0 ? Number(op.width) : 320;
        const height = fin(Number(op.height)) && Number(op.height) > 0 ? Number(op.height) : 200;
        const label = typeof op.label === 'string' ? op.label : '';
        state.svgs.set(id, { id, frame, label, svg, width, height });
        break;
      }
      case 'link': {
        const id = String(op.id ?? '');
        if (!id) break;
        const existing = state.links.get(id);
        state.links.set(id, {
          id,
          frame,
          from: String(op.from ?? ''),
          to: String(op.to ?? ''),
          label: typeof op.label === 'string' ? op.label : '',
          marks: existing?.marks ?? [],
        });
        break;
      }
      case 'mark': {
        const target = String(op.target ?? '');
        const parsed = parseSayMarkSpec(String(op.mark ?? ''), typeof op.why === 'string' ? op.why : undefined);
        const feel = (typeof op.feel === 'string' ? op.feel : parsed.feel) as SemanticFeel | undefined;
        const anchor = typeof op.at === 'string' ? op.at : undefined;
        if (anchor) {
          effects.markCues.push({ anchor, target, mark: parsed.name, why: parsed.why, feel });
          break;
        }
        applyMarkNow(state, target, parsed.name, parsed.why, feel, effects);
        break;
      }
      case 'handle': {
        const id = String(op.id ?? '');
        if (!id) break;
        const min = fin(Number(op.min)) ? Number(op.min) : 0;
        const max = fin(Number(op.max)) ? Number(op.max) : 1;
        const value = clamp(fin(Number(op.value)) ? Number(op.value) : min, min, max);
        const param = String(op.param ?? id);
        const label = typeof op.label === 'string' && op.label.trim().length > 0 ? op.label.trim() : undefined;
        const feel =
          op.feel === 'heavy' || op.feel === 'sticky' || op.feel === 'snap' || op.feel === 'detent'
            ? op.feel
            : undefined;
        const detent = typeof op.detent === 'number' && fin(op.detent) ? op.detent : undefined;
        state.handles.set(id, { id, frame, param, label, min, max, value, feel, detent });
        state.params[param] = value;
        break;
      }
      case 'bind': {
        const target = String(op.target ?? '');
        const attr = String(op.attr ?? '');
        const expr = String(op.expr ?? '');
        if (target && SAFE_BIND_ATTRS.has(attr) && expr) {
          state.binds.push({ target, attr, expr });
        }
        break;
      }
      case 'note': {
        const id = String(op.id ?? '');
        if (!id) break;
        const note: StageNote = {
          id,
          frame,
          atMs: fin(Number(op.atMs)) ? Number(op.atMs) : 0,
          durMs: fin(Number(op.durMs)) ? Number(op.durMs) : 250,
          hz: fin(Number(op.hz)) ? Number(op.hz) : 440,
          voice: typeof op.voice === 'string' ? op.voice : 'sine',
        };
        state.notes.set(id, note);
        effects.notes.push(note);
        break;
      }
      case 'sound': {
        state.hasSoundOps = true;
        break;
      }
      case 'field': {
        const id = String(op.id ?? '');
        if (!id) break;
        state.fields.set(id, {
          id,
          frame,
          expr: String(op.expr ?? ''),
          params: Array.isArray(op.params)
            ? (op.params as [string, number][]).filter((p) => Array.isArray(p) && p.length === 2)
            : [],
        });
        break;
      }
      case 'pulse': {
        const kind =
          op.feel === 'heavy' || op.feel === 'sticky' || op.feel === 'snap' || op.feel === 'detent'
            ? op.feel
            : op.kind === 'tick' || op.kind === 'snap' || op.kind === 'thud'
              ? op.kind
              : 'tick';
        effects.pulses.push({ kind });
        break;
      }
      case 'embed': {
        const id = String(op.id ?? '');
        const tag = String(op.tag ?? '') as KitTag;
        if (id && KIT_TAGS.has(tag)) {
          state.embeds.set(id, { id, frame, tag, json: op.json });
        }
        break;
      }
      case 'say': {
        const baseStart = state.sayHistory.reduce((acc, s) => acc + s.durationMs, 0);
        const text = String(op.text ?? '');
        const explicitMarks = (op.marks && typeof op.marks === 'object' ? op.marks : undefined) as SayMarks | undefined;
        const parsed = parseSayAnchors(
          text,
          baseStart,
          explicitMarks,
          typeof op.durationMs === 'number' ? op.durationMs : undefined,
        );
        // Accept pre-extracted `anchors` from `crates/stage` (`Op::Say { text, anchors }`).
        if (!parsed.anchors.length && op.anchors && typeof op.anchors === 'object') {
          const totalChars = Math.max(1, parsed.cleanText.length);
          const spanMs = parsed.durationMs;
          for (const [id, span] of Object.entries(op.anchors as Record<string, { word?: string; start?: number; end?: number }>)) {
            if (!span || typeof span.start !== 'number' || typeof span.end !== 'number') continue;
            const charStart = clamp(Math.round(span.start), 0, parsed.cleanText.length);
            const charEnd = clamp(Math.round(span.end), charStart, parsed.cleanText.length);
            parsed.anchors.push({
              id,
              phrase: typeof span.word === 'string' ? span.word : parsed.cleanText.slice(charStart, charEnd),
              charStart,
              charEnd,
              startMs: Math.round(baseStart + (charStart / totalChars) * spanMs),
              endMs: Math.round(baseStart + (charEnd / totalChars) * spanMs),
            });
          }
          parsed.anchors.sort((a, b) => a.charStart - b.charStart);
        }
        state.sayHistory.push(parsed);
        effects.newSay = parsed;
        break;
      }
      default:
        // Additive future ops are ignored safely.
        break;
    }
  }
  return effects;
}

function applyMarkNow(
  state: StageSceneState,
  target: string,
  mark: string,
  why: string | undefined,
  feel: SemanticFeel | undefined,
  effects: ApplyOpEffects,
): void {
  if (mark === 'lie') {
    state.lies.set(target, {
      target,
      why: why ?? 'Look closer at this claim.',
      revealed: false,
      found: false,
    });
  } else if (mark === 'reveal') {
    const lie = state.lies.get(target);
    if (lie) lie.revealed = true;
    const node = state.nodes.get(target);
    if (node && !node.marks.includes('reveal')) node.marks.push('reveal');
    const link = state.links.get(target);
    if (link && !link.marks.includes('reveal')) link.marks.push('reveal');
  } else {
    const node = state.nodes.get(target);
    if (node) {
      if (mark && !node.marks.includes(mark)) node.marks.push(mark);
      if (feel) node.feel = feel;
    }
    const link = state.links.get(target);
    if (link && mark && !link.marks.includes(mark)) link.marks.push(mark);
  }
  if (feel) effects.pulses.push({ kind: feel, target });
}

/** Replays a delta log from scratch up to `beatLimit` (inclusive) with zero side effects. */
export function replayStageState(deltas: readonly StageDelta[], beatLimit?: number): StageSceneState {
  const state = createEmptyState();
  if (beatLimit === undefined) {
    for (const delta of deltas) applyDeltaToState(state, delta);
    return state;
  }

  // Group ops by the beat boundary they lead up to, matching live streaming at each `beat`.
  let pending: { delta: StageDelta; op: WireOp }[] = [];
  let exceeded = false;
  let lastBeat = 0;

  for (const delta of deltas) {
    for (const op of delta.ops ?? []) {
      pending.push({ delta, op });
      if (op.op === 'beat' || op.op === 'gate') {
        const n = typeof op.n === 'number' && fin(op.n) ? op.n : lastBeat + 1;
        lastBeat = n;
        if (n <= beatLimit) {
          for (const item of pending) {
            applyDeltaToState(state, { ...item.delta, ops: [item.op] });
          }
          pending = [];
        } else {
          exceeded = true;
          pending = [];
          break;
        }
      }
    }
    if (exceeded) break;
  }

  // Trailing ops after the final beat belong to that final beat.
  if (!exceeded && pending.length > 0 && lastBeat <= beatLimit) {
    for (const item of pending) {
      applyDeltaToState(state, { ...item.delta, ops: [item.op] });
    }
  }
  return state;
}

/** Canonical deterministic scene hash — identical for live streaming and scrubbed replay at every beat. */
export function computeSceneHash(state: StageSceneState): string {
  const canonical = {
    title: state.title,
    beat: state.beat,
    frames: [...state.frames.values()]
      .sort((a, b) => a.name.localeCompare(b.name))
      .map((f) => [f.name, f.form, f.layout]),
    glyphs: [...state.glyphs.values()]
      .sort((a, b) => a.name.localeCompare(b.name))
      .map((g) => [g.name, g.viewBox, g.d]),
    nodes: [...state.nodes.values()]
      .sort((a, b) => a.id.localeCompare(b.id))
      .map((n) => [n.id, n.kind, n.frame, n.label, n.glyph, round2(n.x), round2(n.y), [...n.marks].sort(), n.feel ?? '']),
    links: [...state.links.values()]
      .sort((a, b) => a.id.localeCompare(b.id))
      .map((l) => [l.id, l.frame, l.from, l.to, l.label, [...l.marks].sort()]),
    handles: [...state.handles.values()]
      .sort((a, b) => a.id.localeCompare(b.id))
      .map((h) => [h.id, h.param, h.min, h.max, round2(h.value), h.feel ?? '', h.detent ?? null]),
    svgs: [...state.svgs.values()]
      .sort((a, b) => a.id.localeCompare(b.id))
      .map((s) => [s.id, s.frame, s.label, fnv1a(s.svg)]),
    waits: [...state.waits.values()]
      .sort((a, b) => a.id.localeCompare(b.id))
      .map((w) => [w.id, w.beat, w.prompt, w.options]),
    lies: [...state.lies.values()]
      .sort((a, b) => a.target.localeCompare(b.target))
      .map((l) => [l.target, l.revealed, l.found]),
    says: state.sayHistory.map((s) => s.cleanText),
  };
  return fnv1a(JSON.stringify(canonical));
}

/* ---- Safe offline HTML serialization (mirrors crates/stage/src/page.rs) ---- */

export function renderTranscriptHtml(state: StageSceneState): string {
  const lines: string[] = [];
  if (state.title) lines.push(`<h1>${escapeHtml(state.title)}</h1>`);
  for (const node of state.nodes.values()) {
    if (node.label) {
      lines.push(
        node.kind === 'text' ? `<p>${escapeHtml(node.label)}</p>` : `<li>${escapeHtml(node.label)}</li>`,
      );
    }
  }
  for (const link of state.links.values()) {
    if (link.label) lines.push(`<li>${escapeHtml(link.label)}</li>`);
  }
  for (const say of state.sayHistory) {
    if (say.cleanText) lines.push(`<p>${escapeHtml(say.cleanText)}</p>`);
  }
  return lines.join('\n');
}

export interface SerializeStageOptions {
  title?: string;
  lang?: string;
  dir?: 'ltr' | 'rtl';
  source?: string;
  deltas: readonly StageDelta[];
  inlineCss?: string;
  inlineJs?: string;
}

/**
 * Serializes a stage into a single self-contained offline `index.html`.
 * Zero external CDNs; strictly escapes HTML, script tags, and attributes.
 */
export function serializeStageHtml(opts: SerializeStageOptions): string {
  const state = replayStageState(opts.deltas);
  const title = opts.title ?? state.title ?? 'Didactum Stage';
  const lang = opts.lang ?? 'en';
  const dir = opts.dir === 'rtl' ? 'rtl' : 'ltr';
  const css = opts.inlineCss ? escapeScript(opts.inlineCss) : 'html,body{height:100%;margin:0}';
  const opsJson = escapeScript(JSON.stringify(opts.deltas));
  const scriptSrc = escapeScript(opts.source ?? '');
  const transcript = renderTranscriptHtml(state);
  const inlineJsBlock = opts.inlineJs
    ? `\n<script>${escapeScript(opts.inlineJs)}</script>`
    : '';
  return [
    '<!doctype html>',
    `<html lang="${escapeHtml(lang)}" dir="${dir}">`,
    '<head>',
    '<meta charset="utf-8">',
    '<meta name="viewport" content="width=device-width, initial-scale=1">',
    '<meta name="color-scheme" content="dark light">',
    `<title>${escapeHtml(title)}</title>`,
    `<style>${css}</style>`,
    '</head>',
    '<body>',
    '<didactum-stage data-ir="1" data-offline="true">',
    `<script type="text/x-didactum-stage">\n${scriptSrc}</script>`,
    `<script type="application/json">${opsJson}</script>`,
    `<noscript>\n${transcript}\n</noscript>`,
    '</didactum-stage>',
    inlineJsBlock,
    '</body>',
    '</html>\n',
  ].join('\n');
}

/* ---- `<didactum-stage>` Custom Element ---- */

function svgEl<K extends keyof SVGElementTagNameMap>(
  tag: K,
  attrs: Record<string, string | number> = {},
): SVGElementTagNameMap[K] {
  const el = document.createElementNS(SVG_NS, tag);
  for (const [k, v] of Object.entries(attrs)) el.setAttribute(k, String(v));
  return el;
}

function htmlEl<K extends keyof HTMLElementTagNameMap>(
  tag: K,
  attrs: Record<string, string> = {},
  text?: string,
): HTMLElementTagNameMap[K] {
  const el = document.createElement(tag);
  for (const [k, v] of Object.entries(attrs)) el.setAttribute(k, v);
  if (text !== undefined) el.textContent = text;
  return el;
}

const BASE_ELEMENT: typeof HTMLElement =
  typeof HTMLElement === 'function' ? HTMLElement : (class {} as typeof HTMLElement);

export class DidactumStage extends BASE_ELEMENT {
  readonly clock: StageClock;
  readonly haptics: HapticDispatcher;
  readonly audioClock: AudioMasterClock;

  private _state: StageSceneState = createEmptyState();
  private _log: StageDelta[] = [];
  private _applied: StageDelta[] = [];
  private _seenSeq = new Map<string, string>();
  private _viewBeat: number | null = null;
  private _beatHashes = new Map<number, string>();
  private _port: MessagePort | null = null;
  private _onPortMsg: ((ev: MessageEvent) => void) | null = null;
  private _onWinMsg: ((ev: MessageEvent) => void) | null = null;
  private _onStageOpsEv: ((ev: Event) => void) | null = null;
  private _onStagePulseEv: ((ev: Event) => void) | null = null;
  private _onContext?: (ctx: StageContextEmit) => void;
  private _mounted = false;
  private _markerId = `ds-arrow-${Math.random().toString(36).slice(2, 8)}`;
  private _hydrateObserver: MutationObserver | null = null;
  private _onDomReady: (() => void) | null = null;
  private _beatTimer: ReturnType<typeof setInterval> | null = null;
  private _waveRafId: number | null = null;

  // Stable DOM references (append-stable SVG nodes!)
  private _headEl!: HTMLElement;
  private _barEl!: HTMLElement;
  private _titleEl!: HTMLElement;
  private _statusEl!: HTMLElement;
  private _canvasWrapEl!: HTMLElement;
  private _svg!: SVGSVGElement;
  private _svgsEl!: HTMLElement;
  private _defsEl!: SVGDefsElement;
  private _linkLayer!: SVGGElement;
  private _nodeLayer!: SVGGElement;
  private _handlesEl!: HTMLElement;
  private _embedsEl!: HTMLElement;
  private _fieldsEl!: HTMLElement;
  private _sayEl!: HTMLElement;
  private _waitEl!: HTMLElement;
  private _huntEl!: HTMLElement;
  private _scrubberEl!: HTMLInputElement;
  private _beatReadoutEl!: HTMLElement;
  private _waveCanvasEl!: HTMLCanvasElement;
  private _playBtn!: HTMLButtonElement;
  private _muteBtn!: HTMLButtonElement;

  private _nodeEls = new Map<string, SVGGElement>();
  private _linkEls = new Map<string, SVGGElement>();
  private _glyphEls = new Map<string, SVGSymbolElement>();
  private _handleEls = new Map<string, HTMLElement>();
  private _svgEls = new Map<string, { el: HTMLElement; raw: string }>();
  private _embedEls = new Map<string, HTMLElement>();
  private _fieldEls = new Map<string, HTMLElement>();
  private _kineticMounts = new Map<string, KineticController>();
  private _stackMounts = new Map<string, StackController>();
  private _pausedKineticIds = new Set<string>();
  private _pausedStackIds = new Set<string>();
  private _embedJsonRefs = new Map<string, unknown>();
  private _hasEmbedAudio = false;
  private _audioCtx: AudioContextLike | null = null;
  private _cueUnsubs: (() => void)[] = [];
  private _gatedOps: StageDelta[] = [];
  private _audioEnabled = true;

  constructor(opts?: StageOptions) {
    super();
    this.haptics =
      opts?.haptics ??
      new HapticDispatcher({
        muted: opts?.muted ?? false,
        onPulse: (kind) => this._emitPulse(kind),
      });
    this.clock =
      opts?.clock ??
      new StageClock({
        onTime: (ms, dur) => {
          if (dur > 0 && ms >= dur && this._beatTimer === null && !this.clock.playing) {
            this._syncPlayButton(false);
          }
        },
      });
    this.audioClock = new AudioMasterClock({
      muted: opts?.muted ?? false,
      audioContext: () => {
        if (this._audioCtx) return this._audioCtx;
        if (typeof window === 'undefined') return null;
        const Ctor =
          (window as unknown as { AudioContext?: new () => AudioContextLike; webkitAudioContext?: new () => AudioContextLike })
            .AudioContext ??
          (window as unknown as { webkitAudioContext?: new () => AudioContextLike }).webkitAudioContext;
        if (!Ctor) return null;
        try {
          this._audioCtx = new Ctor();
          return this._audioCtx;
        } catch {
          return null;
        }
      },
    });
    this._onContext = opts?.onContext;
    this._audioEnabled = opts?.audioEnabled ?? true;
    if (opts?.port) this.attachPort(opts.port);
  }

  private _unlockAudio(): void {
    try {
      if (!this._audioCtx && typeof window !== 'undefined') {
        const Ctor =
          (window as unknown as { AudioContext?: new () => AudioContextLike; webkitAudioContext?: new () => AudioContextLike })
            .AudioContext ??
          (window as unknown as { webkitAudioContext?: new () => AudioContextLike }).webkitAudioContext;
        if (Ctor) this._audioCtx = new Ctor();
      }
      if (this._audioCtx?.state === 'suspended') {
        void this._audioCtx.resume?.();
      }
    } catch {
      // Ignore restricted AudioContext errors.
    }
  }

  private _cancelSpeech(): void {
    try {
      if (typeof window !== 'undefined' && 'speechSynthesis' in window) {
        window.speechSynthesis?.cancel?.();
      }
    } catch {
      // Ignore speechSynthesis errors in headless environments.
    }
  }

  private _speakCurrentSay(): void {
    if (this.haptics.muted) return;
    const text = this._sayEl?.textContent?.trim();
    if (!text) return;
    try {
      if (
        typeof window !== 'undefined' &&
        'speechSynthesis' in window &&
        typeof SpeechSynthesisUtterance === 'function'
      ) {
        window.speechSynthesis.cancel?.();
        const utter = new SpeechSynthesisUtterance(text);
        window.speechSynthesis.speak(utter);
      }
    } catch {
      // Ignore speechSynthesis errors in headless environments.
    }
  }

  private _syncPlayButton(playing: boolean): void {
    if (!this._playBtn) return;
    const ui = stageUi();
    this._playBtn.textContent = playing ? ui.pause : ui.play;
    this._playBtn.setAttribute('aria-pressed', String(playing));
  }

  private _pauseCanvasMounts(): void {
    for (const [id, ctrl] of this._kineticMounts) {
      if (!ctrl.isPaused()) {
        this._pausedKineticIds.add(id);
        ctrl.setPaused(true);
      }
    }
    for (const [id, ctrl] of this._stackMounts) {
      if (ctrl.isSpinning()) {
        this._pausedStackIds.add(id);
        ctrl.setSpinning(false);
      }
    }
  }

  private _resumeCanvasMounts(): void {
    if (this._pausedKineticIds.size > 0) {
      for (const id of this._pausedKineticIds) {
        this._kineticMounts.get(id)?.setPaused(false);
      }
      this._pausedKineticIds.clear();
    } else {
      for (const ctrl of this._kineticMounts.values()) {
        if (ctrl.isPaused()) ctrl.setPaused(false);
      }
    }
    if (this._pausedStackIds.size > 0) {
      for (const id of this._pausedStackIds) {
        this._stackMounts.get(id)?.setSpinning(true);
      }
      this._pausedStackIds.clear();
    }
  }

  private _emitPulse(kind: HapticKind): void {
    if (!this._port) return;
    try {
      this._port.postMessage({ type: `${MSG_PREFIX}stage_pulse`, kind });
    } catch {
      // Closed port — ignore cleanly.
    }
  }

  connectedCallback(): void {
    if (!this._mounted) this._mountDom();
    this._attachWindowListeners();
    this._hydrateEmbeddedScript();
    // If `<script src="stage.js">` ran in `<head>` synchronously, `connectedCallback` fires
    // BEFORE the parser finishes reading our child `<script type="application/json">`.
    // Watch for the embedded JSON script via microtask + MutationObserver + DOMContentLoaded!
    if (this._log.length === 0) {
      if (typeof queueMicrotask === 'function') {
        queueMicrotask(() => {
          this._hydrateEmbeddedScript();
          if (this._log.length > 0 || (typeof document !== 'undefined' && document.readyState !== 'loading')) {
            this._hydrateObserver?.disconnect();
            this._hydrateObserver = null;
          }
        });
      }
      if (typeof MutationObserver !== 'undefined' && !this._hydrateObserver) {
        this._hydrateObserver = new MutationObserver(() => {
          this._hydrateEmbeddedScript();
          if (this._log.length > 0) {
            this._hydrateObserver?.disconnect();
            this._hydrateObserver = null;
          }
        });
        this._hydrateObserver.observe(this, { childList: true, subtree: true, characterData: true });
      }
      if (typeof document !== 'undefined' && document.readyState === 'loading' && !this._onDomReady) {
        this._onDomReady = () => {
          this._hydrateEmbeddedScript();
          if (this._hydrateObserver) {
            this._hydrateObserver.disconnect();
            this._hydrateObserver = null;
          }
        };
        document.addEventListener('DOMContentLoaded', this._onDomReady, { once: true });
      }
    }
  }

  disconnectedCallback(): void {
    this._stopBeatPlayback();
    this._stopWaveformLoop();
    this._cancelSpeech();
    this._hydrateObserver?.disconnect();
    this._hydrateObserver = null;
    if (this._onDomReady && typeof document !== 'undefined') {
      document.removeEventListener('DOMContentLoaded', this._onDomReady);
      this._onDomReady = null;
    }
    this._detachWindowListeners();
    this.detachPort();
    this.clock.pause();
  }

  private _stopBeatPlayback(): void {
    if (this._beatTimer !== null) {
      clearInterval(this._beatTimer);
      this._beatTimer = null;
    }
  }

  get state(): StageSceneState {
    return this._state;
  }

  get deltas(): readonly StageDelta[] {
    return this._log;
  }

  get viewBeat(): number {
    return this._viewBeat ?? this._state.maxBeat;
  }

  /**
   * Returns the deterministic scene hash at `beatIndex` (defaults to current view beat).
   * Guaranteed identical between live streaming state and replayed/scrubbed state.
   */
  sceneHash(beatIndex?: number): string {
    const target = beatIndex ?? this.viewBeat;
    const replayed = replayStageState(this._applied, target);
    return computeSceneHash(replayed);
  }

  /** Hash of the currently rendered live state without replaying. */
  liveSceneHash(): string {
    return computeSceneHash(this._state);
  }

  attachPort(port: MessagePort): void {
    this.detachPort();
    this._port = port;
    this._onPortMsg = (ev: MessageEvent) => this.handleMessage(ev.data);
    if (typeof port.addEventListener === 'function') {
      port.addEventListener('message', this._onPortMsg);
    }
    port.start?.();
  }

  detachPort(): void {
    if (this._port && this._onPortMsg && typeof this._port.removeEventListener === 'function') {
      this._port.removeEventListener('message', this._onPortMsg);
    }
    this._port = null;
    this._onPortMsg = null;
  }

  /** Handles incoming MessagePort or CustomEvent payloads without breaking existing contract. */
  handleMessage(data: unknown): void {
    if (!data || typeof data !== 'object') return;
    const msg = data as Record<string, unknown>;
    const t = typeof msg.type === 'string' ? msg.type : '';
    if (t === `${MSG_PREFIX}stage_ops` || t === 'stage_ops') {
      const payload = (msg.delta ?? msg.payload ?? msg) as StageDelta | StageDelta[];
      if (Array.isArray(payload)) {
        for (const d of payload) this.applyDelta(d);
      } else if (payload && Array.isArray(payload.ops)) {
        this.applyDelta(payload);
      }
      return;
    }
    if (t === `${MSG_PREFIX}stage_pulse` || t === 'stage_pulse') {
      const rawKind = (msg.feel ?? msg.kind) as string | undefined;
      const kind: HapticKind =
        rawKind === 'heavy' || rawKind === 'sticky' || rawKind === 'snap' || rawKind === 'tick' || rawKind === 'thud' || rawKind === 'detent'
          ? rawKind
          : 'tick';
      const targetId = typeof msg.target === 'string' ? msg.target : undefined;
      const el = targetId ? this._nodeEls.get(targetId) ?? this : this;
      this.haptics.trigger(kind, el);
    }
  }

  private _unresolvedWait(): StageWait | undefined {
    for (const w of this._state.waits.values()) {
      if (!w.resolved) return w;
    }
    return undefined;
  }

  private _resetScene(stageId = ''): void {
    this._stopBeatPlayback();
    this._cancelSpeech();
    for (const unsub of this._cueUnsubs.splice(0)) unsub();
    this._state = createEmptyState(stageId);
    this._log = [];
    this._applied = [];
    this._seenSeq.clear();
    this._beatHashes.clear();
    this._gatedOps = [];
    this._viewBeat = null;
    this.removeAttribute('data-waiting');
    if (this._sayEl) {
      this._sayEl.replaceChildren();
      this._sayEl.setAttribute('hidden', '');
    }
    if (this._waitEl) {
      this._waitEl.replaceChildren();
      this._waitEl.setAttribute('hidden', '');
    }
    if (this._huntEl) {
      this._huntEl.replaceChildren();
      this._huntEl.setAttribute('hidden', '');
    }
  }

  /** Applies one streaming `StageDelta` immediately, buffering post-gate ops until the gate resolves. */
  applyDelta(delta: StageDelta): void {
    if (!this._mounted) this._mountDom();
    if ((delta as { refused?: boolean }).refused === true) {
      this._resetScene('');
      this._syncDomFromState(this._state);
      this._syncScrubber();
      return;
    }
    const sid = delta.stageId ?? delta.stage_id ?? '';
    const ops = delta.ops ?? [];
    const frame = delta.frame ?? '';
    const ident = stageDeltaIdentity(sid, delta.seq, frame, ops);

    if (ident) {
      const prevSig = this._seenSeq.get(ident.seqKey);
      if (prevSig !== undefined) {
        if (prevSig === ident.opsSig) return;
        this._resetScene(sid);
      } else if (sid && this._state.stageId && sid !== this._state.stageId && this._log.length > 0) {
        this._resetScene(sid);
      }
    } else if (sid && this._state.stageId && sid !== this._state.stageId && this._log.length > 0) {
      this._resetScene(sid);
    }

    if (ident) this._seenSeq.set(ident.seqKey, ident.opsSig);

    this._log.push(delta);
    this._applyOrBuffer(delta);
  }

  private _applyOrBuffer(delta: StageDelta): void {
    const ops = delta.ops ?? [];
    if (!ops.length) return;
    if (this._unresolvedWait()) {
      this._gatedOps.push(delta);
      return;
    }
    const gateIdx = ops.findIndex(
      (op) =>
        (op.op === 'gate' || op.op === 'beat') &&
        typeof op.wait === 'string' &&
        op.wait.trim().length > 0,
    );
    if (gateIdx >= 0 && gateIdx + 1 < ops.length) {
      this._applyImmediate({ ...delta, ops: ops.slice(0, gateIdx + 1) });
      this._gatedOps.push({ ...delta, ops: ops.slice(gateIdx + 1) });
      return;
    }
    this._applyImmediate(delta);
  }

  private _drainGatedOps(): void {
    if (this._unresolvedWait() || !this._gatedOps.length) return;
    const queued = this._gatedOps.splice(0);
    for (let i = 0; i < queued.length; i++) {
      if (this._unresolvedWait()) {
        this._gatedOps.push(...queued.slice(i));
        return;
      }
      this._applyOrBuffer(queued[i]!);
    }
  }

  private _applyImmediate(delta: StageDelta): void {
    this._applied.push(delta);
    const prevBeat = this._state.beat;
    const effects = applyDeltaToState(this._state, delta);

    // Record beat snapshot hash once we advance beats (for instant audit comparison).
    if (this._state.beat > prevBeat) {
      this._beatHashes.set(this._state.beat, computeSceneHash(this._state));
    }

    // Schedule word-anchored say timings & hold clock if beat has wait:ID.
    if (effects.newSay) {
      for (const a of effects.newSay.anchors) {
        this.clock.registerAnchor(a.id, a.startMs, a.endMs);
      }
      this.clock.extendDuration(effects.newSay.anchors[effects.newSay.anchors.length - 1]?.endMs ?? effects.newSay.durationMs);
      this._renderSay(effects.newSay);
    }

    // Bind any word-anchored mark cues to StageClock.
    for (const cue of effects.markCues) {
      const unsub = this.clock.registerCue(cue.anchor, () => {
        const subEffects: ApplyOpEffects = { pulses: [], notes: [], markCues: [] };
        applyMarkNow(this._state, cue.target, cue.mark, cue.why, cue.feel, subEffects);
        for (const p of subEffects.pulses) {
          this.haptics.trigger(p.kind, this._nodeEls.get(cue.target) ?? this);
        }
        this._syncDomFromState(this._state);
      });
      this._cueUnsubs.push(unsub);
    }

    if (effects.newWait && !effects.newWait.resolved) {
      this.clock.setHold(effects.newWait.id, this.clock.timeMs);
      this.setAttribute('data-waiting', effects.newWait.id);
    }

    // Play immediate pulse / audio notes when not muted and not scrubbing back in history.
    if (this._viewBeat === null) {
      for (const p of effects.pulses) {
        const el = (p.target ? this._nodeEls.get(p.target) : null) ?? this;
        this.haptics.trigger(p.kind, el);
      }
      if (this._audioEnabled && !this.haptics.muted) {
        for (const note of effects.notes) {
          this.haptics.playTone(note.hz, note.durMs, note.voice);
          this.audioClock.recordExternalTone(note.durMs, note.hz);
        }
      }
    }

    if (this._viewBeat === null) {
      this._syncDomFromState(this._state);
    }
    this._syncScrubber();
  }

  /** Scrubs cleanly to any recorded beat (0..maxBeat) and renders the exact replayed state. */
  scrubToBeat(beatIndex: number): string {
    if (!this._mounted) this._mountDom();
    const maxBeat = this._state.maxBeat;
    const clamped = clamp(Math.round(beatIndex), 0, maxBeat);
    this._viewBeat = clamped === maxBeat ? null : clamped;
    const viewState = this._viewBeat === null ? this._state : replayStageState(this._applied, clamped);
    this._syncDomFromState(viewState, this._viewBeat !== null);
    this._syncScrubber();
    const hash = computeSceneHash(viewState);
    this._emitContext(
      `[STAGE] beat=${clamped}/${maxBeat} hash=${hash}`,
      { step: clamped, stepCount: Math.max(1, maxBeat) },
    );
    return hash;
  }

  /** Resolves an active `beat wait:ID` learner hold, resuming StageClock and flushing post-gate ops. */
  resolveWait(waitId: string, response = 'continue'): boolean {
    const wait = this._state.waits.get(waitId);
    if (!wait || wait.resolved) return false;
    wait.resolved = true;
    wait.response = response;
    this.clock.releaseHold(waitId);
    if (this.getAttribute('data-waiting') === waitId) this.removeAttribute('data-waiting');
    this.haptics.trigger('snap', this._waitEl);
    this._renderWaitBar(this._state);
    this._emitContext(
      `[STAGE] beat=${this._state.beat} wait:${waitId}=${response.slice(0, 80)}`,
      { step: this._state.beat, stepCount: Math.max(1, this._state.maxBeat) },
    );
    this._drainGatedOps();
    return true;
  }

  /** Handles learner click/tap in `mark ID lie` hunt mode. */
  submitLieGuess(nodeId: string): 'found' | 'miss' | 'ignored' {
    const activeLies = [...this._state.lies.values()].filter((l) => !l.revealed);
    if (!activeLies.length) return 'ignored';
    const lie = this._state.lies.get(nodeId);
    const targetEl = this._nodeEls.get(nodeId) ?? this;
    if (lie && !lie.revealed) {
      lie.revealed = true;
      lie.found = true;
      this.haptics.trigger('snap', targetEl);
      this._syncDomFromState(this._state);
      this._emitContext(
        `[STAGE] hunt found=${nodeId}`,
        { step: this._state.beat, stepCount: Math.max(1, this._state.maxBeat) },
      );
      const lieWait = this._state.waits.get('lie') ?? this._state.waits.get(nodeId);
      if (lieWait && !lieWait.resolved) {
        this.resolveWait(lieWait.id, nodeId);
      }
      return 'found';
    }
    this._state.misses.add(nodeId);
    this.haptics.trigger('sticky', targetEl);
    this._syncDomFromState(this._state);
    this._emitContext(
      `[STAGE] hunt miss=${nodeId}`,
      {
        step: this._state.beat,
        stepCount: Math.max(1, this._state.maxBeat),
        missedConcepts: [...this._state.misses],
      },
    );
    return 'miss';
  }

  /** Explicitly reveals unrevealed lie explanations (after learner chooses Reveal). */
  revealLies(): void {
    let changed = false;
    const ids: string[] = [];
    for (const lie of this._state.lies.values()) {
      if (!lie.revealed) {
        lie.revealed = true;
        changed = true;
        ids.push(lie.target);
      }
    }
    if (!changed) return;
    this.haptics.trigger('thud', this._huntEl);
    this._syncDomFromState(this._state);
    this._emitContext(
      `[STAGE] hunt revealed=${ids.join(',')}`,
      { step: this._state.beat, stepCount: Math.max(1, this._state.maxBeat) },
    );
    const lieWait =
      this._state.waits.get('lie') ??
      ids.map((id) => this._state.waits.get(id)).find((w) => w && !w.resolved);
    if (lieWait && !lieWait.resolved) {
      this.resolveWait(lieWait.id, 'reveal');
    }
  }

  /** Updates a handle parameter with optional pseudo-haptic detent & emits `[STAGE]` context. */
  setHandleValue(handleId: string, rawValue: number, fromPointerDelta = false, commit = true): number {
    const h = this._state.handles.get(handleId);
    if (!h) return rawValue;
    let next = rawValue;
    if (fromPointerDelta && h.feel) {
      const nearDetent = h.detent !== undefined && Math.abs(rawValue - h.detent) < (h.max - h.min) * 0.08;
      const adjustedDelta = this.haptics.applyPointerGain(rawValue - h.value, h.feel, nearDetent);
      next = h.value + adjustedDelta;
      if (nearDetent && h.detent !== undefined) {
        next = h.detent;
        this.haptics.trigger(h.feel, this._handleEls.get(handleId) ?? this);
      }
    }
    next = round2(clamp(next, h.min, h.max));
    h.value = next;
    this._state.params[h.param] = next;
    this._applyBinds(this._state);
    this._emitContext(
      `[STAGE] param ${h.param}=${next}`,
      {
        step: this._state.beat,
        stepCount: Math.max(1, this._state.maxBeat),
        params: { ...this._state.params },
      },
    );
    if (commit) {
      const waitForHandle =
        this._state.waits.get(handleId) ??
        (h.param !== handleId ? this._state.waits.get(h.param) : undefined);
      if (waitForHandle && !waitForHandle.resolved) {
        this.resolveWait(waitForHandle.id, String(next));
      }
    }
    return next;
  }

  /** Serializes the current stage safely as a standalone offline `index.html`. */
  toOfflineHtml(opts?: { title?: string; source?: string; lang?: string; dir?: 'ltr' | 'rtl'; inlineCss?: string; inlineJs?: string }): string {
    return serializeStageHtml({
      title: opts?.title ?? this._state.title,
      source: opts?.source,
      lang: opts?.lang,
      dir: opts?.dir,
      deltas: this._log,
      inlineCss: opts?.inlineCss,
      inlineJs: opts?.inlineJs,
    });
  }

  destroy(): void {
    this._stopBeatPlayback();
    this._stopWaveformLoop();
    this._cancelSpeech();
    for (const ctrl of this._kineticMounts.values()) ctrl.destroy();
    this._kineticMounts.clear();
    for (const ctrl of this._stackMounts.values()) ctrl.destroy();
    this._stackMounts.clear();
    this._pausedKineticIds.clear();
    this._pausedStackIds.clear();
    this._embedJsonRefs.clear();
    this._detachWindowListeners();
    this.detachPort();
    for (const unsub of this._cueUnsubs.splice(0)) unsub();
    this.clock.destroy();
    this.audioClock.destroy();
    this._audioCtx = null;
    this.haptics.destroy();
  }

  /* ---- DOM construction (100% DOM APIs, zero innerHTML) ---- */

  private _mountDom(): void {
    this._mounted = true;
    // Read embedded source/ops before clearing non-script display chrome.
    this._headEl = htmlEl('header', { class: 'ds-head', hidden: '' });
    this._titleEl = htmlEl('div', { class: 'ds-title' }, '');
    this._statusEl = htmlEl('div', { class: 'ds-status', 'aria-live': 'polite', hidden: '' }, '');
    this._headEl.append(this._titleEl, this._statusEl);

    const canvasWrap = htmlEl('div', { class: 'ds-canvas' });
    this._canvasWrapEl = canvasWrap;
    this._svg = svgEl('svg', {
      viewBox: `0 0 ${STAGE_W} ${STAGE_H}`,
      preserveAspectRatio: 'xMidYMid meet',
      class: 'ds-svg',
      role: 'img',
      'aria-label': 'Didactum Stage',
    });
    this._defsEl = svgEl('defs');
    const marker = svgEl('marker', {
      id: this._markerId,
      viewBox: '0 0 10 10',
      refX: 9,
      refY: 5,
      markerWidth: 7,
      markerHeight: 7,
      orient: 'auto-start-reverse',
    });
    marker.append(svgEl('path', { d: 'M 0 0 L 10 5 L 0 10 z', class: 'ds-arrowhead' }));
    this._defsEl.append(marker);
    this._linkLayer = svgEl('g', { class: 'ds-links' });
    this._nodeLayer = svgEl('g', { class: 'ds-nodes' });
    this._svg.append(this._defsEl, this._linkLayer, this._nodeLayer);
    this._svgsEl = htmlEl('div', { class: 'ds-svgs', hidden: '' });
    canvasWrap.append(this._svg, this._svgsEl);

    this._handlesEl = htmlEl('div', { class: 'ds-handles', hidden: '' });
    this._fieldsEl = htmlEl('div', { class: 'ds-fields', hidden: '' });
    this._embedsEl = htmlEl('div', { class: 'ds-embeds', hidden: '' });
    this._sayEl = htmlEl('p', { class: 'ds-say', 'aria-live': 'polite', hidden: '' });
    this._huntEl = htmlEl('div', { class: 'ds-hunt', hidden: '' });
    this._waitEl = htmlEl('div', { class: 'ds-wait', role: 'region', 'aria-label': 'Check point', hidden: '' });

    this._barEl = htmlEl('div', { class: 'ds-bar', hidden: '' });
    this._playBtn = htmlEl('button', { type: 'button', class: 'ds-btn', 'aria-label': 'Play or pause', 'aria-pressed': 'false' }, stageUi().play);
    this._playBtn.addEventListener('click', () => {
      if (this._beatTimer !== null || this.clock.playing) {
        this._stopBeatPlayback();
        this.clock.pause();
        this._cancelSpeech();
        this._pauseCanvasMounts();
        this._syncPlayButton(false);
        return;
      }
      if (this._state.maxBeat >= 2 || this.clock.durationMs > 0) {
        this._resumeCanvasMounts();
        if (this.clock.durationMs > 0) {
          this.clock.play();
        }
        if (this._state.maxBeat >= 2) {
          let next = this.viewBeat >= this._state.maxBeat || this.viewBeat <= 0 ? 1 : this.viewBeat + 1;
          this.scrubToBeat(next);
          this._speakCurrentSay();
          this._syncPlayButton(true);
          this._beatTimer = setInterval(() => {
            next += 1;
            if (next > this._state.maxBeat) {
              this._stopBeatPlayback();
              this._syncPlayButton(false);
              return;
            }
            this.scrubToBeat(next);
            this._speakCurrentSay();
          }, 900);
          return;
        }
        this._speakCurrentSay();
        this._syncPlayButton(true);
      }
    });

    this._scrubberEl = htmlEl('input', {
      type: 'range',
      class: 'ds-scrub',
      min: '0',
      max: '0',
      value: '0',
      step: '1',
      'aria-label': 'Step scrubber',
    });
    this._scrubberEl.addEventListener('input', () => {
      this._stopBeatPlayback();
      this._cancelSpeech();
      this._syncPlayButton(false);
      this.scrubToBeat(Number(this._scrubberEl.value));
    });

    this._beatReadoutEl = htmlEl('span', { class: 'ds-beat' }, '0/0');
    this._waveCanvasEl = htmlEl('canvas', {
      class: 'ds-wave-strip',
      width: '88',
      height: '18',
      'aria-hidden': 'true',
      hidden: '',
    }) as HTMLCanvasElement;
    this._muteBtn = htmlEl('button', { type: 'button', class: 'ds-btn ds-btn-quiet', 'aria-pressed': String(this.haptics.muted), hidden: '' }, this.haptics.muted ? 'Muted' : 'Sound');
    this._muteBtn.addEventListener('click', () => {
      this.haptics.muted = !this.haptics.muted;
      this.audioClock.setMuted(this.haptics.muted);
      if (this.haptics.muted) {
        this._cancelSpeech();
      } else {
        this._unlockAudio();
      }
      this._muteBtn.setAttribute('aria-pressed', String(this.haptics.muted));
      this._muteBtn.textContent = this.haptics.muted ? 'Muted' : 'Sound';
      this._syncWaveformStrip();
    });

    this._barEl.append(this._playBtn, this._scrubberEl, this._beatReadoutEl, this._waveCanvasEl, this._muteBtn);

    const shell = htmlEl('div', { class: 'ds-shell' });
    shell.append(this._headEl, canvasWrap, this._handlesEl, this._fieldsEl, this._embedsEl, this._sayEl, this._huntEl, this._waitEl, this._barEl);
    this.append(shell);
  }

  private _hydrateEmbeddedScript(): void {
    if (this._log.length > 0) return;
    const jsonScript = this.querySelector(':scope > script[type="application/json"]');
    const raw = jsonScript?.textContent?.trim();
    if (!raw) return;
    try {
      const parsed = JSON.parse(raw);
      if (Array.isArray(parsed)) {
        for (const d of parsed) this.applyDelta(d as StageDelta);
      }
    } catch {
      // Ignore malformed embedded ops safely.
    }
  }

  private _attachWindowListeners(): void {
    if (typeof window === 'undefined' || this._onWinMsg) return;
    this._onWinMsg = (ev: MessageEvent) => {
      if (ev.data && typeof ev.data === 'object') {
        const type = (ev.data as { type?: string }).type;
        if (
          type === `${MSG_PREFIX}stage_ops` ||
          type === 'stage_ops' ||
          type === `${MSG_PREFIX}stage_pulse` ||
          type === 'stage_pulse'
        ) {
          this.handleMessage(ev.data);
        }
      }
    };
    this._onStageOpsEv = (ev: Event) => {
      this.handleMessage({ type: `${MSG_PREFIX}stage_ops`, delta: (ev as CustomEvent).detail });
    };
    this._onStagePulseEv = (ev: Event) => {
      this.handleMessage({ type: `${MSG_PREFIX}stage_pulse`, ...(ev as CustomEvent).detail });
    };
    window.addEventListener('message', this._onWinMsg);
    window.addEventListener(`${MSG_PREFIX}stage_ops`, this._onStageOpsEv);
    window.addEventListener(`${MSG_PREFIX}stage_pulse`, this._onStagePulseEv);
  }

  private _detachWindowListeners(): void {
    if (typeof window === 'undefined') return;
    if (this._onWinMsg) window.removeEventListener('message', this._onWinMsg);
    if (this._onStageOpsEv) window.removeEventListener(`${MSG_PREFIX}stage_ops`, this._onStageOpsEv);
    if (this._onStagePulseEv) window.removeEventListener(`${MSG_PREFIX}stage_pulse`, this._onStagePulseEv);
    this._onWinMsg = null;
    this._onStageOpsEv = null;
    this._onStagePulseEv = null;
  }

  private _syncDomFromState(state: StageSceneState, isReplay = false): void {
    this._titleEl.textContent = state.title;
    this._svg.setAttribute('aria-label', state.title || 'Didactum Stage');
    if (isReplay && state.maxBeat > 0) {
      this._statusEl.textContent = `${stageUi().step} ${state.beat}/${state.maxBeat}`;
      this._statusEl.removeAttribute('hidden');
    } else {
      this._statusEl.textContent = '';
      this._statusEl.setAttribute('hidden', '');
    }
    this._headEl.toggleAttribute('hidden', !state.title && this._statusEl.hasAttribute('hidden'));

    // Glyphs (append-stable).
    for (const [name, g] of state.glyphs) {
      if (!this._glyphEls.has(name)) {
        const sym = svgEl('symbol', { id: `ds-g-${fnv1a(name)}`, viewBox: g.viewBox.join(' ') });
        sym.append(svgEl('path', { d: g.d }));
        this._defsEl.append(sym);
        this._glyphEls.set(name, sym);
      }
    }

    const hasActiveHunt = [...state.lies.values()].some((l) => !l.revealed);
    this.toggleAttribute('data-hunt', hasActiveHunt);

    // Remove dropped nodes.
    for (const [id, el] of this._nodeEls) {
      if (!state.nodes.has(id)) {
        el.remove();
        this._nodeEls.delete(id);
      }
    }

    // Append/update nodes in place (strictly append-stable!).
    for (const [id, node] of state.nodes) {
      let group = this._nodeEls.get(id);
      if (!group) {
        group = svgEl('g', {
          class: node.kind === 'text' ? 'ds-node ds-node-text' : 'ds-node',
          'data-id': id,
        });
        if (node.kind === 'put') {
          group.append(
            svgEl('rect', {
              class: 'ds-box',
              x: -NODE_W / 2,
              y: -NODE_H / 2,
              width: NODE_W,
              height: NODE_H,
              rx: 10,
            }),
          );
        }
        const label = svgEl('text', {
          class: 'ds-label',
          'text-anchor': 'middle',
          'dominant-baseline': 'central',
          x: 0,
          y: 0,
        });
        group.append(label);
        group.addEventListener('click', () => {
          if ([...this._state.lies.values()].some((l) => !l.revealed)) {
            this.submitLieGuess(id);
          } else if (node.feel) {
            this.haptics.trigger(node.feel, group);
          }
        });
        group.addEventListener('keydown', (ev: Event) => {
          const ke = ev as KeyboardEvent;
          if ((ke.key === 'Enter' || ke.key === ' ') && [...this._state.lies.values()].some((l) => !l.revealed)) {
            ke.preventDefault();
            this.submitLieGuess(id);
          }
        });
        this._nodeLayer.append(group);
        this._nodeEls.set(id, group);
      }

      group.setAttribute('transform', `translate(${node.x} ${node.y})`);
      const labelEl = group.querySelector('text.ds-label');
      if (labelEl) labelEl.textContent = formatInlineMath(node.label);

      // Apply safe non-lie marks. NEVER expose `lie` identity before reveal!
      const lie = state.lies.get(id);
      const classes = [node.kind === 'text' ? 'ds-node ds-node-text' : 'ds-node'];
      for (const m of node.marks) classes.push(`ds-mark-${m.replace(/[^a-z0-9_-]/gi, '')}`);
      if (hasActiveHunt) {
        classes.push('ds-huntable');
        group.setAttribute('role', 'button');
        group.setAttribute('tabindex', '0');
      } else {
        group.removeAttribute('role');
        group.removeAttribute('tabindex');
      }
      if (state.misses.has(id) && hasActiveHunt) classes.push('is-miss');
      if (lie?.revealed) classes.push(lie.found ? 'is-lie-found' : 'is-lie-revealed');
      for (const existingCls of group.getAttribute('class')?.split(/\s+/) ?? []) {
        if (existingCls.startsWith('ds-pulse-') && !classes.includes(existingCls)) {
          classes.push(existingCls);
        }
      }
      group.setAttribute('class', classes.join(' '));
      if (node.marks.length) group.setAttribute('data-marks', node.marks.join(' '));
      else group.removeAttribute('data-marks');
    }

    // Remove dropped links.
    for (const [id, el] of this._linkEls) {
      if (!state.links.has(id)) {
        el.remove();
        this._linkEls.delete(id);
      }
    }

    // Append/update links.
    for (const [id, link] of state.links) {
      const from = state.nodes.get(link.from);
      const to = state.nodes.get(link.to);
      if (!from || !to) continue;
      let group = this._linkEls.get(id);
      if (!group) {
        group = svgEl('g', { class: 'ds-link', 'data-id': id });
        group.append(
          svgEl('line', { class: 'ds-edge', 'marker-end': `url(#${this._markerId})` }),
          svgEl('text', { class: 'ds-edge-label', 'text-anchor': 'middle' }),
        );
        this._linkLayer.append(group);
        this._linkEls.set(id, group);
      }
      const dx = to.x - from.x;
      const dy = to.y - from.y;
      const dist = Math.hypot(dx, dy) || 1;
      const ux = dx / dist;
      const uy = dy / dist;
      const rectExit = (hw: number, hh: number) =>
        Math.min(
          Math.abs(ux) > 1e-6 ? hw / Math.abs(ux) : Infinity,
          Math.abs(uy) > 1e-6 ? hh / Math.abs(uy) : Infinity,
        );
      const padFrom = from.kind === 'put' ? rectExit(NODE_W / 2, NODE_H / 2) : 14;
      const padTo = to.kind === 'put' ? rectExit(NODE_W / 2 + 4, NODE_H / 2 + 4) : 18;
      const x1 = dist > padFrom + padTo ? round2(from.x + ux * padFrom) : from.x;
      const y1 = dist > padFrom + padTo ? round2(from.y + uy * padFrom) : from.y;
      const x2 = dist > padFrom + padTo ? round2(to.x - ux * padTo) : to.x;
      const y2 = dist > padFrom + padTo ? round2(to.y - uy * padTo) : to.y;
      const line = group.querySelector('line')!;
      line.setAttribute('x1', String(x1));
      line.setAttribute('y1', String(y1));
      line.setAttribute('x2', String(x2));
      line.setAttribute('y2', String(y2));
      const label = group.querySelector('text')!;
      label.setAttribute('x', String(round2((x1 + x2) / 2)));
      label.setAttribute('y', String(round2((y1 + y2) / 2 - 8)));
      label.textContent = link.label;
    }

    // Auto-fit SVG viewBox to rendered nodes so wide/tall diagrams never clip or shrink into a corner.
    if (state.nodes.size > 0) {
      let minX = Infinity;
      let minY = Infinity;
      let maxX = -Infinity;
      let maxY = -Infinity;
      for (const n of state.nodes.values()) {
        const halfW = n.kind === 'put' ? NODE_W / 2 + 12 : Math.max(NODE_W / 2, n.label.length * 4.5);
        const halfH = n.kind === 'put' ? NODE_H / 2 + 10 : 20;
        if (n.x - halfW < minX) minX = n.x - halfW;
        if (n.x + halfW > maxX) maxX = n.x + halfW;
        if (n.y - halfH < minY) minY = n.y - halfH;
        if (n.y + halfH > maxY) maxY = n.y + halfH;
      }
      const pad = state.svgs.size > 0 ? 24 : 44;
      let vbW = Math.max(640, maxX - minX + pad * 2);
      let vbH = Math.max(state.svgs.size > 0 ? 96 : 320, maxY - minY + pad * 2);
      const cx = (minX + maxX) / 2;
      const cy = (minY + maxY) / 2;
      this._svg.setAttribute(
        'viewBox',
        `${Math.round(cx - vbW / 2)} ${Math.round(cy - vbH / 2)} ${Math.round(vbW)} ${Math.round(vbH)}`,
      );
    } else {
      this._svg.setAttribute('viewBox', '0 0 1000 560');
    }

    this._renderSvgs(state);
    this._renderHandles(state);
    this._renderFields(state);
    this._renderEmbeds(state);
    this._renderHuntBar(state);
    this._renderWaitBar(state);
    this._applyBinds(state);
    if (state.sayHistory.length) {
      this._renderSay(state.sayHistory[state.sayHistory.length - 1]);
    } else {
      this._sayEl.setAttribute('hidden', '');
      this._sayEl.textContent = '';
    }
  }

  private _renderHandles(state: StageSceneState): void {
    for (const [id, el] of this._handleEls) {
      if (!state.handles.has(id)) {
        el.remove();
        this._handleEls.delete(id);
      }
    }
    this._handlesEl.toggleAttribute('hidden', state.handles.size === 0);
    for (const [id, h] of state.handles) {
      let row = this._handleEls.get(id);
      if (!row) {
        row = htmlEl('label', { class: 'ds-handle', 'data-id': id });
        const name = htmlEl('span', { class: 'ds-handle-name' }, h.label || h.param);
        const input = htmlEl('input', {
          type: 'range',
          min: String(h.min),
          max: String(h.max),
          step: String((h.max - h.min) / 100 || 0.01),
          value: String(h.value),
        });
        const readout = htmlEl('span', { class: 'ds-handle-val' }, String(h.value));
        const sync = (commit: boolean) => {
          const val = this.setHandleValue(id, Number(input.value), !commit, commit);
          const cur = this._state.handles.get(id)?.value ?? val;
          input.value = String(cur);
          readout.textContent = String(cur);
        };
        input.addEventListener('input', () => sync(false));
        input.addEventListener('change', () => sync(true));
        row.append(name, input, readout);
        this._handlesEl.append(row);
        this._handleEls.set(id, row);
      } else {
        const name = row.querySelector('.ds-handle-name');
        const inp = row.querySelector('input');
        const out = row.querySelector('.ds-handle-val');
        if (name) name.textContent = h.label || h.param;
        if (inp) {
          inp.min = String(h.min);
          inp.max = String(h.max);
          inp.step = String((h.max - h.min) / 100 || 0.01);
          inp.value = String(h.value);
        }
        if (out) out.textContent = String(h.value);
      }
    }
  }

  private _renderFields(state: StageSceneState): void {
    for (const [id, el] of this._fieldEls) {
      if (!state.fields.has(id)) {
        el.remove();
        this._fieldEls.delete(id);
      }
    }
    this._fieldsEl.toggleAttribute('hidden', state.fields.size === 0);
    for (const [id, f] of state.fields) {
      let chip = this._fieldEls.get(id);
      if (!chip) {
        chip = htmlEl('div', { class: 'ds-field', 'data-id': id });
        this._fieldsEl.append(chip);
        this._fieldEls.set(id, chip);
      }
      chip.textContent = `field ${id}: ${f.expr}`;
    }
  }

  private _renderEmbeds(state: StageSceneState): void {
    for (const [id, el] of this._embedEls) {
      if (!state.embeds.has(id)) {
        this._kineticMounts.get(id)?.destroy();
        this._kineticMounts.delete(id);
        this._stackMounts.get(id)?.destroy();
        this._stackMounts.delete(id);
        this._embedJsonRefs.delete(id);
        el.remove();
        this._embedEls.delete(id);
      }
    }

    let hasCanvasEmbed = false;
    let hasEmbedAudio = false;
    for (const [id, em] of state.embeds) {
      if (!KIT_TAGS.has(em.tag)) continue;

      if (em.tag === 'didactum-kinetic') {
        hasCanvasEmbed = true;
        if (hasKineticAudio(em.json)) hasEmbedAudio = true;
        const existing = this._kineticMounts.get(id);
        if (existing) {
          if (this._embedJsonRefs.get(id) !== em.json) {
            existing.update((em.json ?? {}) as KineticSpec);
            this._embedJsonRefs.set(id, em.json);
          }
          continue;
        }
        const host = htmlEl('div', { class: 'stage-kinetic-host', 'data-stage-embed': id });
        this._embedsEl.append(host);
        const ctrl = mountKinetic(host, (em.json ?? {}) as KineticSpec, {
          audioClock: this.audioClock,
          muted: this.haptics.muted,
          onInteract: (ev) => this._handleCanvasInteract(id, ev),
        });
        this._kineticMounts.set(id, ctrl);
        this._embedEls.set(id, host);
        this._embedJsonRefs.set(id, em.json);
        continue;
      }

      if (em.tag === 'didactum-stack') {
        hasCanvasEmbed = true;
        const existing = this._stackMounts.get(id);
        if (existing) {
          if (this._embedJsonRefs.get(id) !== em.json) {
            existing.update((em.json ?? {}) as StackSpec);
            this._embedJsonRefs.set(id, em.json);
          }
          continue;
        }
        const host = htmlEl('div', { class: 'stage-stack-host', 'data-stage-embed': id });
        this._embedsEl.append(host);
        const ctrl = mountStack(host, (em.json ?? {}) as StackSpec, {
          onInteract: (ev) => this._handleCanvasInteract(id, ev),
        });
        this._stackMounts.set(id, ctrl);
        this._embedEls.set(id, host);
        this._embedJsonRefs.set(id, em.json);
        continue;
      }

      if (this._embedEls.has(id)) continue;
      const widget = document.createElement(em.tag);
      widget.setAttribute('data-stage-embed', id);
      const dataScript = document.createElement('script');
      dataScript.type = 'application/json';
      dataScript.textContent = JSON.stringify(em.json ?? null);
      widget.append(dataScript);
      this._embedsEl.append(widget);
      this._embedEls.set(id, widget);
    }

    this._hasEmbedAudio = hasEmbedAudio;
    this._embedsEl.toggleAttribute('hidden', state.embeds.size === 0);

    // Full-bleed viewport when a sheet is a pure kinetic or 2.5D stack visual (ignoring text-only callouts).
    const hasBoardDiagrams =
      [...state.nodes.values()].some((n) => n.kind !== 'text') || state.links.size > 0 || state.svgs.size > 0;
    const fullBleed = hasCanvasEmbed && !hasBoardDiagrams;
    this._canvasWrapEl.toggleAttribute('hidden', fullBleed);
    this._embedsEl.classList.toggle('is-full-bleed', fullBleed);
    this.classList.toggle('ds-full-bleed', fullBleed);
    // Surface text-only callouts as a sleek compact formula/note chip above the full-bleed canvas.
    let calloutEl = this._embedsEl.querySelector<HTMLElement>('.ds-embed-callout');
    const textCallouts = fullBleed
      ? [...state.nodes.values()]
          .filter((n) => n.kind === 'text' && n.label.trim().length > 0)
          .map((n) => formatInlineMath(n.label))
      : [];
    if (textCallouts.length > 0) {
      if (!calloutEl) {
        calloutEl = htmlEl('div', { class: 'ds-embed-callout' });
        this._embedsEl.prepend(calloutEl);
      }
      calloutEl.textContent = textCallouts.join(' · ');
    } else if (calloutEl) {
      calloutEl.remove();
    }
    this._syncWaveformStrip();
  }

  private _handleCanvasInteract(embedId: string, ev: KineticInteractEvent | StackInteractEvent): void {
    if (!this.haptics.muted && (ev.kind === 'click' || ev.kind === 'slider' || ev.kind === 'key')) {
      this._unlockAudio();
    }
    const paramsPatch: Record<string, number> = { ...this._state.params };
    let detail: string = ev.kind;
    if (ev.kind === 'slider' && typeof ev.value === 'number') {
      paramsPatch[ev.id] = ev.value;
      this._state.params[ev.id] = ev.value;
      detail = `slider:${ev.id}=${round2(ev.value)}`;
    } else if (ev.kind === 'orbit' && typeof ev.angle === 'number') {
      paramsPatch[`${embedId}_angle`] = ev.angle;
      detail = `orbit=${round2(ev.angle)}`;
    } else if (ev.kind === 'explode' && typeof ev.explode === 'number') {
      paramsPatch[`${embedId}_explode`] = ev.explode;
      detail = `explode=${round2(ev.explode)}`;
    } else if (ev.kind === 'slices' && typeof ev.slices === 'number') {
      paramsPatch[`${embedId}_slices`] = ev.slices;
      detail = `slices=${Math.round(ev.slices)}`;
    } else if (ev.kind === 'spin' && typeof ev.spinning === 'boolean') {
      detail = `spin=${ev.spinning ? 'on' : 'off'}`;
    } else if (ev.kind === 'click' || ev.kind === 'hover' || ev.kind === 'key') {
      detail = `${ev.kind}=${ev.target ?? ev.id}`;
    }
    this._emitContext(`[STAGE] explore ${embedId} ${detail}`, {
      step: this._state.beat,
      stepCount: Math.max(1, this._state.maxBeat),
      params: paramsPatch,
    });
  }

  private _stopWaveformLoop(): void {
    if (this._waveRafId !== null && typeof cancelAnimationFrame === 'function') {
      cancelAnimationFrame(this._waveRafId);
    }
    this._waveRafId = null;
  }

  private _drawWaveformStrip(): void {
    const canvas = this._waveCanvasEl;
    const ctx = canvas?.getContext?.('2d');
    if (!ctx) return;
    const w = canvas.width;
    const h = canvas.height;
    ctx.clearRect(0, 0, w, h);
    const bars = 24;
    const bins = this.audioClock.getWaveformBins(bars);
    const accent =
      typeof getComputedStyle === 'function'
        ? getComputedStyle(this).getPropertyValue('--dk-accent').trim() || '#f7d16c'
        : '#f7d16c';
    ctx.fillStyle = accent;
    const step = w / bars;
    const bw = Math.max(1, step - 1.5);
    for (let i = 0; i < bars; i++) {
      const amp = clamp(bins[i] ?? 0, 0.06, 1);
      const bh = Math.max(1.5, amp * (h - 2));
      ctx.fillRect(i * step, (h - bh) / 2, bw, bh);
    }
  }

  private _syncWaveformStrip(): void {
    if (!this._waveCanvasEl) return;
    const active = !this.haptics.muted && this.audioClock.hasActiveAudio();
    this._waveCanvasEl.toggleAttribute('hidden', !active);
    if (!active) {
      this._stopWaveformLoop();
      return;
    }
    this._drawWaveformStrip();
    if (this._waveRafId === null && typeof requestAnimationFrame === 'function') {
      const tick = () => {
        if (this._waveCanvasEl.hasAttribute('hidden') || this.haptics.muted || !this.audioClock.hasActiveAudio()) {
          this._waveCanvasEl.setAttribute('hidden', '');
          this._waveRafId = null;
          return;
        }
        this._drawWaveformStrip();
        this._waveRafId = requestAnimationFrame(tick);
      };
      this._waveRafId = requestAnimationFrame(tick);
    }
  }

  private _renderSay(say: ParsedSay): void {
    this._sayEl.removeAttribute('hidden');
    this._sayEl.textContent = '';
    if (!say.anchors.length) {
      this._sayEl.textContent = formatInlineMath(say.cleanText);
      return;
    }
    let cursor = 0;
    for (const a of say.anchors) {
      if (a.charStart > cursor) {
        this._sayEl.append(document.createTextNode(formatInlineMath(say.cleanText.slice(cursor, a.charStart))));
      }
      const mark = htmlEl('span', { class: 'ds-anchor', 'data-anchor': a.id }, formatInlineMath(a.phrase));
      this._sayEl.append(mark);
      cursor = a.charEnd;
    }
    if (cursor < say.cleanText.length) {
      this._sayEl.append(document.createTextNode(formatInlineMath(say.cleanText.slice(cursor))));
    }
  }

  private _renderSvgs(state: StageSceneState): void {
    for (const [id, rec] of this._svgEls) {
      if (!state.svgs.has(id)) {
        rec.el.remove();
        this._svgEls.delete(id);
      }
    }
    for (const [id, item] of state.svgs) {
      const prev = this._svgEls.get(id);
      if (prev && prev.raw === item.svg) continue;
      const parsed = parseSafeSvgElement(item.svg, item.label, item.width, item.height);
      if (!parsed) continue;
      const card = prev?.el ?? htmlEl('div', { class: 'ds-svg-card', 'data-id': id });
      card.replaceChildren(parsed);
      if (!prev) this._svgsEl.append(card);
      this._svgEls.set(id, { el: card, raw: item.svg });
    }
    const hasSvgs = this._svgEls.size > 0;
    this._canvasWrapEl.classList.toggle('has-svgs', hasSvgs);
    this._svgsEl.toggleAttribute('hidden', !hasSvgs);
    this._svg.toggleAttribute('hidden', hasSvgs && state.nodes.size === 0 && state.links.size === 0);
  }

  private _renderHuntBar(state: StageSceneState): void {
    this._huntEl.textContent = '';
    const lies = [...state.lies.values()];
    if (!lies.length) {
      this._huntEl.setAttribute('hidden', '');
      return;
    }
    this._huntEl.removeAttribute('hidden');
    const unrevealed = lies.filter((l) => !l.revealed);
    if (unrevealed.length > 0) {
      // Zero leakage: NEVER mention target id or `why` text here!
      const ui = stageUi();
      const prompt = htmlEl('span', { class: 'ds-hunt-prompt' }, ui.spotLie);
      const revealBtn = htmlEl('button', { type: 'button', class: 'ds-btn ds-btn-quiet' }, ui.reveal);
      revealBtn.addEventListener('click', () => this.revealLies());
      this._huntEl.append(prompt, revealBtn);
      return;
    }
    for (const l of lies) {
      const targetLabel = state.nodes.get(l.target)?.label || l.target;
      const note = htmlEl('div', { class: 'ds-hunt-note' }, `${targetLabel}: ${l.why}`);
      this._huntEl.append(note);
    }
  }

  private _renderWaitBar(state: StageSceneState): void {
    this._waitEl.textContent = '';
    const pending = [...state.waits.values()].find((w) => !w.resolved);
    if (!pending) {
      this._waitEl.setAttribute('hidden', '');
      return;
    }
    this._waitEl.removeAttribute('hidden');
    if (pending.prompt) {
      this._waitEl.append(htmlEl('span', { class: 'ds-wait-prompt' }, pending.prompt));
    }
    const actions = htmlEl('div', { class: 'ds-wait-actions' });
    if (pending.options.length > 0) {
      for (const opt of pending.options) {
        const btn = htmlEl('button', { type: 'button', class: 'ds-btn' }, opt);
        btn.addEventListener('click', () => this.resolveWait(pending.id, opt));
        actions.append(btn);
      }
    } else {
      const btn = htmlEl('button', { type: 'button', class: 'ds-btn' }, stageUi().cont);
      btn.addEventListener('click', () => this.resolveWait(pending.id, 'continue'));
      actions.append(btn);
    }
    this._waitEl.append(actions);
  }

  private _applyBinds(state: StageSceneState): void {
    for (const b of state.binds) {
      if (!SAFE_BIND_ATTRS.has(b.attr)) continue;
      const el = this._nodeEls.get(b.target);
      if (!el) continue;
      const val = state.params[b.expr];
      if (typeof val === 'number' && fin(val)) {
        el.setAttribute(b.attr, String(val));
      }
    }
  }

  private _syncScrubber(): void {
    const maxBeat = this._state.maxBeat;
    const current = this.viewBeat;
    this._scrubberEl.max = String(maxBeat);
    this._scrubberEl.value = String(current);
    this._scrubberEl.disabled = maxBeat < 2;
    this._beatReadoutEl.textContent = `${current}/${maxBeat}`;
    this._syncWaveformStrip();
    const hasMultiBeat = maxBeat >= 2;
    const hasTimedPlayback =
      hasMultiBeat ||
      this._state.notes.size > 0 ||
      this._state.sayHistory.some((s) => s.anchors.length > 0);
    this._playBtn.toggleAttribute('hidden', !hasTimedPlayback);
    this._scrubberEl.toggleAttribute('hidden', !hasMultiBeat);
    this._beatReadoutEl.toggleAttribute('hidden', !hasMultiBeat);
    const hasAudio =
      this._state.notes.size > 0 ||
      this._hasEmbedAudio ||
      this.audioClock.hasActiveAudio() ||
      this._state.hasSoundOps;
    this._muteBtn.toggleAttribute('hidden', !hasAudio);
    this._barEl.toggleAttribute('hidden', !hasTimedPlayback && !hasAudio);
  }

  private _emitContext(summary: string, extra: Partial<Omit<StageContextEmit, 'stage'>>): void {
    const ctx: StageContextEmit = {
      step: extra.step ?? this._state.beat,
      stepCount: extra.stepCount ?? Math.max(1, this._state.maxBeat),
      ...(extra.params ? { params: extra.params } : {}),
      ...(extra.missedConcepts ? { missedConcepts: extra.missedConcepts } : {}),
      stage: summary,
    };
    this._onContext?.(ctx);
    const sdk =
      typeof window !== 'undefined'
        ? (window as unknown as { Didactum?: { reportStageContext?: (patch: Record<string, unknown>) => void } }).Didactum
        : undefined;
    if (typeof sdk?.reportStageContext === 'function') {
      sdk.reportStageContext(ctx as unknown as Record<string, unknown>);
      return;
    }
    if (this._port) {
      try {
        this._port.postMessage({ type: `${MSG_PREFIX}stage_context`, context: ctx });
      } catch {
        // Closed port — ignore cleanly.
      }
    }
  }
}

/* ---- Standalone `<didactum-kinetic>` and `<didactum-stack>` Custom Elements ---- */

interface RefreshableController {
  destroy: () => void;
  refresh: () => void;
}

abstract class StandaloneCanvasElement<TSpec, TCtrl extends RefreshableController> extends BASE_ELEMENT {
  protected abstract readonly hostClassName: string;
  protected abstract mountController(host: HTMLElement, spec: TSpec): TCtrl;

  private _hostEl: HTMLElement | null = null;
  private _ctrl: TCtrl | null = null;
  private _spec: TSpec | null = null;
  private _hydrateObserver: MutationObserver | null = null;
  private _themeObserver: MutationObserver | null = null;
  private _onDomReady: (() => void) | null = null;

  get controller(): TCtrl | null {
    return this._ctrl;
  }

  connectedCallback(): void {
    if (!this._hostEl) {
      this._hostEl = htmlEl('div', { class: this.hostClassName });
      this.append(this._hostEl);
    }
    this._attachThemeObserver();
    if (this._spec && !this._ctrl) {
      this._ctrl = this.mountController(this._hostEl, this._spec);
      return;
    }
    this._hydrateEmbeddedSpec();
    if (!this._spec) {
      if (typeof queueMicrotask === 'function') {
        queueMicrotask(() => {
          this._hydrateEmbeddedSpec();
          if (this._spec || (typeof document !== 'undefined' && document.readyState !== 'loading')) {
            this._disconnectHydrateObserver();
          }
        });
      }
      if (typeof MutationObserver !== 'undefined' && !this._hydrateObserver) {
        this._hydrateObserver = new MutationObserver(() => {
          this._hydrateEmbeddedSpec();
          if (this._spec) this._disconnectHydrateObserver();
        });
        this._hydrateObserver.observe(this, { childList: true, subtree: true, characterData: true });
      }
      if (typeof document !== 'undefined' && document.readyState === 'loading' && !this._onDomReady) {
        this._onDomReady = () => {
          this._hydrateEmbeddedSpec();
          this._disconnectHydrateObserver();
        };
        document.addEventListener('DOMContentLoaded', this._onDomReady, { once: true });
      }
    }
  }

  disconnectedCallback(): void {
    this._disconnectHydrateObserver();
    if (this._onDomReady && typeof document !== 'undefined') {
      document.removeEventListener('DOMContentLoaded', this._onDomReady);
      this._onDomReady = null;
    }
    this._themeObserver?.disconnect();
    this._themeObserver = null;
    this._ctrl?.destroy();
    this._ctrl = null;
  }

  private _disconnectHydrateObserver(): void {
    this._hydrateObserver?.disconnect();
    this._hydrateObserver = null;
  }

  private _attachThemeObserver(): void {
    if (
      this._themeObserver ||
      typeof MutationObserver === 'undefined' ||
      typeof document === 'undefined' ||
      !document.documentElement
    ) {
      return;
    }
    this._themeObserver = new MutationObserver(() => {
      this._ctrl?.refresh();
    });
    this._themeObserver.observe(document.documentElement, {
      attributes: true,
      attributeFilter: ['data-theme', 'data-skin'],
    });
  }

  private _hydrateEmbeddedSpec(): void {
    if (this._spec || !this._hostEl) return;
    const jsonScript = this.querySelector(':scope > script[type="application/json"]');
    const raw = jsonScript?.textContent?.trim();
    if (!raw) return;
    try {
      const parsed = JSON.parse(raw);
      if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) return;
      this._spec = parsed as TSpec;
      this._ctrl?.destroy();
      this._ctrl = this.mountController(this._hostEl, this._spec);
    } catch {
      // Ignore malformed embedded spec safely.
    }
  }
}

export class DidactumKineticElement extends StandaloneCanvasElement<KineticSpec, KineticController> {
  protected readonly hostClassName = 'stage-kinetic-host';

  protected mountController(host: HTMLElement, spec: KineticSpec): KineticController {
    return mountKinetic(host, spec);
  }
}

export class DidactumStackElement extends StandaloneCanvasElement<StackSpec, StackController> {
  protected readonly hostClassName = 'stage-stack-host';

  protected mountController(host: HTMLElement, spec: StackSpec): StackController {
    return mountStack(host, spec);
  }
}

export function registerStageElement(): void {
  if (typeof customElements !== 'undefined') {
    if (!customElements.get('didactum-stage')) {
      customElements.define('didactum-stage', DidactumStage);
    }
    if (!customElements.get('didactum-kinetic')) {
      customElements.define('didactum-kinetic', DidactumKineticElement);
    }
    if (!customElements.get('didactum-stack')) {
      customElements.define('didactum-stack', DidactumStackElement);
    }
  }
}

export function mountStage(container: Element, opts?: StageOptions): DidactumStage {
  registerStageElement();
  const el = new DidactumStage(opts);
  container.append(el);
  return el;
}

registerStageElement();

if (typeof window !== 'undefined') {
  const win = window as unknown as Record<string, unknown>;
  win.DidactumStage = DidactumStage;
  win.DidactumKineticElement = DidactumKineticElement;
  win.DidactumStackElement = DidactumStackElement;
}
