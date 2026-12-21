/**
 * Sandboxed zero-dependency Canvas2D 2.5D Z-slice stack renderer for `didactum-stack`.
 * Rotates cross-section slices 360° via pointer drag, foreshortens by tilt, expands
 * vertically with an Explode scrubber, applies smooth luminance depth shading, and
 * draws crisp leader-line labels for named cross-sections.
 *
 * Strictly zero `eval`, zero `new Function`, zero `innerHTML`, zero external URLs.
 */

export type StackShapeKind = 'circle' | 'ring' | 'ellipse' | 'rect' | 'polygon' | 'dot' | 'line' | 'arc';

export interface StackShapeSpec {
  kind: StackShapeKind;
  x?: number;
  y?: number;
  r?: number;
  inner?: number;
  rx?: number;
  ry?: number;
  w?: number;
  h?: number;
  pts?: Array<[number, number] | { x: number; y: number }>;
  fill?: string;
  stroke?: string;
  sw?: number;
  label?: string;
  startAngle?: number;
  endAngle?: number;
}

export interface StackSliceSpec {
  label?: string;
  z: number;
  color: string;
  opacity: number;
  height?: number;
  shapes: StackShapeSpec[];
}

export interface StackRevolveSpec {
  expr: string;
  from: number;
  to: number;
  slices?: number;
  color?: string;
  label?: string;
}

export interface StackSpec {
  version?: number;
  view?: [number, number];
  bg?: string;
  angle?: number;
  tilt?: number;
  step?: number;
  explode?: number;
  depthShade?: boolean;
  depth_shade?: boolean;
  spin?: number;
  revolve?: StackRevolveSpec;
  slices?: Array<Record<string, unknown> | StackSliceSpec>;
}

export interface NormalizedStackSpec {
  version: number;
  view: [number, number];
  bg: string;
  angle: number;
  tilt: number;
  step: number;
  explode: number;
  depthShade: boolean;
  spin: number;
  revolve?: StackRevolveSpec;
  slices: StackSliceSpec[];
}

export interface RevolveResult {
  slices: StackSliceSpec[];
  count: number;
  dx: number;
  volumeRiemann: number;
  volumeExact: number;
}

export interface ProjectedSliceInfo {
  index: number;
  label?: string;
  z: number;
  offsetY: number;
  shade: number;
  shadedColor: string;
  opacity: number;
  height?: number;
  shapes: StackShapeSpec[];
}

export interface StackInteractEvent {
  kind: 'orbit' | 'explode' | 'spin' | 'slices';
  angle?: number;
  explode?: number;
  spinning?: boolean;
  slices?: number;
}

export interface StackMountOptions {
  reducedMotion?: boolean;
  onInteract?: (ev: StackInteractEvent) => void;
}

export interface StackController {
  update: (spec: StackSpec) => void;
  destroy: () => void;
  renderFrame: (angleDeg: number, explode: number) => void;
  setSpinning: (spinning: boolean) => void;
  isSpinning: () => boolean;
  refresh: () => void;
}

const DEFAULT_VIEW: [number, number] = [420, 320];
const DEFAULT_BG = '#15251f';
const THEME_BG_TOKEN = 'theme';
const DEFAULT_SLICE_COLOR = '#38bdf8';
const MAX_MATH_TOKENS = 128;
const MAX_MATH_DEPTH = 24;
const MAX_MATH_EXPR_LEN = 256;
const SAFE_COLOR_RE = /^(#[0-9a-fA-F]{3,8}|rgba?\([0-9.,%\s/]+\)|hsla?\([0-9.,%\s/a-z]+\)|[a-zA-Z]{3,24})$/;
const VALID_SHAPES = new Set<StackShapeKind>(['circle', 'ring', 'ellipse', 'rect', 'polygon', 'dot', 'line', 'arc']);
const CIRCLE_SEGMENTS = 48;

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

function parseHexRgb(color: string): [number, number, number] | null {
  const hex = color.trim();
  const short = /^#([0-9a-fA-F]{3})$/.exec(hex);
  if (short) {
    const s = short[1]!;
    return [parseInt(s[0]! + s[0]!, 16), parseInt(s[1]! + s[1]!, 16), parseInt(s[2]! + s[2]!, 16)];
  }
  const long = /^#([0-9a-fA-F]{6})([0-9a-fA-F]{2})?$/.exec(hex);
  if (long) {
    const s = long[1]!;
    return [parseInt(s.slice(0, 2), 16), parseInt(s.slice(2, 4), 16), parseInt(s.slice(4, 6), 16)];
  }
  const rgb = /^rgba?\(\s*([\d.]+)\s*,\s*([\d.]+)\s*,\s*([\d.]+)/i.exec(hex);
  if (rgb) {
    return [
      clamp(Math.round(Number(rgb[1])), 0, 255),
      clamp(Math.round(Number(rgb[2])), 0, 255),
      clamp(Math.round(Number(rgb[3])), 0, 255),
    ];
  }
  const hsl = /^hsla?\(\s*[\d.]+\s*,\s*[\d.]+%\s*,\s*([\d.]+)%/i.exec(hex);
  if (hsl) {
    const lum = clamp(Math.round((Number(hsl[1]) / 100) * 255), 0, 255);
    return [lum, lum, lum];
  }
  return null;
}

/* ---- Bounded pure-TS recursive-descent math evaluator (zero eval / new Function) ---- */

type MathToken =
  | { kind: 'num'; value: number }
  | { kind: 'ident'; name: string }
  | { kind: 'op'; op: '+' | '-' | '*' | '/' | '^' }
  | { kind: 'lparen' }
  | { kind: 'rparen' };

type MathAst =
  | { kind: 'num'; value: number }
  | { kind: 'var' }
  | { kind: 'neg'; arg: MathAst }
  | { kind: 'bin'; op: '+' | '-' | '*' | '/' | '^'; left: MathAst; right: MathAst }
  | { kind: 'call'; fn: (v: number) => number; arg: MathAst };

const SAFE_MATH_FNS: Readonly<Record<string, (v: number) => number>> = {
  sin: Math.sin,
  cos: Math.cos,
  tan: Math.tan,
  sqrt: (v) => (v < 0 ? NaN : Math.sqrt(v)),
  abs: Math.abs,
  ln: (v) => (v <= 0 ? NaN : Math.log(v)),
  log: (v) => (v <= 0 ? NaN : Math.log10(v)),
  exp: Math.exp,
};

function tokenizeMathExpr(raw: string): MathToken[] | null {
  const input = raw.trim();
  if (!input || input.length > MAX_MATH_EXPR_LEN) return null;
  const tokens: MathToken[] = [];
  let i = 0;

  while (i < input.length) {
    const ch = input[i]!;
    if (ch === ' ' || ch === '\t' || ch === '\n' || ch === '\r') {
      i++;
      continue;
    }
    if (tokens.length >= MAX_MATH_TOKENS) return null;
    if ((ch >= '0' && ch <= '9') || ch === '.') {
      let end = i;
      let seenDot = false;
      while (end < input.length) {
        const c = input[end]!;
        if (c >= '0' && c <= '9') {
          end++;
        } else if (c === '.' && !seenDot) {
          seenDot = true;
          end++;
        } else {
          break;
        }
      }
      const numStr = input.slice(i, end);
      const val = Number(numStr);
      if (numStr === '.' || !Number.isFinite(val)) return null;
      tokens.push({ kind: 'num', value: val });
      i = end;
      continue;
    }
    if ((ch >= 'a' && ch <= 'z') || (ch >= 'A' && ch <= 'Z')) {
      let end = i + 1;
      while (end < input.length) {
        const c = input[end]!;
        if ((c >= 'a' && c <= 'z') || (c >= 'A' && c <= 'Z')) end++;
        else break;
      }
      tokens.push({ kind: 'ident', name: input.slice(i, end).toLowerCase() });
      i = end;
      continue;
    }
    if (ch === '+' || ch === '-' || ch === '*' || ch === '/' || ch === '^') {
      tokens.push({ kind: 'op', op: ch });
      i++;
      continue;
    }
    if (ch === '(') {
      tokens.push({ kind: 'lparen' });
      i++;
      continue;
    }
    if (ch === ')') {
      tokens.push({ kind: 'rparen' });
      i++;
      continue;
    }
    return null;
  }

  return tokens.length > 0 ? tokens : null;
}

/** Compiles a bounded math expression in `x` into a safe evaluator, or `null` if invalid. */
export function compileMathExpr(expr: string): ((x: number) => number) | null {
  if (typeof expr !== 'string') return null;
  const tokens = tokenizeMathExpr(expr);
  if (!tokens) return null;

  let pos = 0;

  const parseExpr = (depth: number): MathAst | null => {
    if (depth > MAX_MATH_DEPTH) return null;
    let left = parseTerm(depth + 1);
    if (!left) return null;
    while (pos < tokens.length) {
      const tok = tokens[pos]!;
      if (tok.kind === 'op' && (tok.op === '+' || tok.op === '-')) {
        pos++;
        const right = parseTerm(depth + 1);
        if (!right) return null;
        left = { kind: 'bin', op: tok.op, left, right };
      } else {
        break;
      }
    }
    return left;
  };

  const parseTerm = (depth: number): MathAst | null => {
    if (depth > MAX_MATH_DEPTH) return null;
    let left = parseUnary(depth + 1);
    if (!left) return null;
    while (pos < tokens.length) {
      const tok = tokens[pos]!;
      if (tok.kind === 'op' && (tok.op === '*' || tok.op === '/')) {
        pos++;
        const right = parseUnary(depth + 1);
        if (!right) return null;
        left = { kind: 'bin', op: tok.op, left, right };
      } else {
        break;
      }
    }
    return left;
  };

  const parseUnary = (depth: number): MathAst | null => {
    if (depth > MAX_MATH_DEPTH) return null;
    const tok = tokens[pos];
    if (tok && tok.kind === 'op' && tok.op === '+') {
      pos++;
      return parseUnary(depth + 1);
    }
    if (tok && tok.kind === 'op' && tok.op === '-') {
      pos++;
      const arg = parseUnary(depth + 1);
      return arg ? { kind: 'neg', arg } : null;
    }
    return parsePower(depth + 1);
  };

  const parsePower = (depth: number): MathAst | null => {
    if (depth > MAX_MATH_DEPTH) return null;
    const base = parsePrimary(depth + 1);
    if (!base) return null;
    const tok = tokens[pos];
    if (tok && tok.kind === 'op' && tok.op === '^') {
      pos++;
      const exp = parseUnary(depth + 1);
      if (!exp) return null;
      return { kind: 'bin', op: '^', left: base, right: exp };
    }
    return base;
  };

  const parsePrimary = (depth: number): MathAst | null => {
    if (depth > MAX_MATH_DEPTH) return null;
    const tok = tokens[pos];
    if (!tok) return null;
    if (tok.kind === 'num') {
      pos++;
      return { kind: 'num', value: tok.value };
    }
    if (tok.kind === 'lparen') {
      pos++;
      const inner = parseExpr(depth + 1);
      if (!inner || tokens[pos]?.kind !== 'rparen') return null;
      pos++;
      return inner;
    }
    if (tok.kind === 'ident') {
      if (tok.name === 'x') {
        pos++;
        return { kind: 'var' };
      }
      if (tok.name === 'pi') {
        pos++;
        return { kind: 'num', value: Math.PI };
      }
      if (tok.name === 'e') {
        pos++;
        return { kind: 'num', value: Math.E };
      }
      const fn = SAFE_MATH_FNS[tok.name];
      if (!fn || tokens[pos + 1]?.kind !== 'lparen') return null;
      pos += 2;
      const arg = parseExpr(depth + 1);
      if (!arg || tokens[pos]?.kind !== 'rparen') return null;
      pos++;
      return { kind: 'call', fn, arg };
    }
    return null;
  };

  const ast = parseExpr(0);
  if (!ast || pos !== tokens.length) return null;

  const evalNode = (node: MathAst, x: number): number => {
    switch (node.kind) {
      case 'num':
        return node.value;
      case 'var':
        return x;
      case 'neg':
        return -evalNode(node.arg, x);
      case 'call':
        return node.fn(evalNode(node.arg, x));
      case 'bin': {
        const l = evalNode(node.left, x);
        const r = evalNode(node.right, x);
        switch (node.op) {
          case '+':
            return l + r;
          case '-':
            return l - r;
          case '*':
            return l * r;
          case '/':
            return r === 0 ? NaN : l / r;
          case '^':
            return Math.pow(l, r);
        }
      }
    }
  };

  return (x: number): number => evalNode(ast, x);
}

/** Evaluates a safe bounded math expression at `x`, returning `null` if invalid or non-finite. */
export function evaluateMathExpr(expr: string, x: number): number | null {
  const fn = compileMathExpr(expr);
  if (!fn) return null;
  const val = fn(x);
  return Number.isFinite(val) ? val : null;
}

/** Synthesizes disk-method cross-section slices and live Riemann vs Simpson volumes. */
export function synthesizeRevolveSlices(
  revolve: StackRevolveSpec,
  countOverride?: number,
  view: [number, number] = DEFAULT_VIEW,
): RevolveResult | null {
  const fn = compileMathExpr(revolve.expr);
  if (!fn) return null;
  if (!Number.isFinite(revolve.from) || !Number.isFinite(revolve.to) || revolve.from === revolve.to) {
    return null;
  }
  const a = Math.min(revolve.from, revolve.to);
  const b = Math.max(revolve.from, revolve.to);
  const n = clamp(Math.round(countOverride ?? revolve.slices ?? 16), 4, 32);
  const dx = (b - a) / n;
  const color = safeColor(revolve.color, DEFAULT_SLICE_COLOR) ?? DEFAULT_SLICE_COLOR;

  // Compute steady radius scale over fixed samples so solid scale doesn't jump as N changes.
  let refMaxR = 0.001;
  for (let s = 0; s <= 64; s++) {
    const xs = a + ((b - a) * s) / 64;
    const ys = fn(xs);
    if (Number.isFinite(ys) && Math.abs(ys) > refMaxR) refMaxR = Math.abs(ys);
  }
  const maxPixelR = Math.min(view[0], view[1]) * 0.28;
  const targetHeight = Math.min(view[1] * 0.52, 160);
  const diskHeight = clamp(targetHeight / n, 3, 28);

  const slices: StackSliceSpec[] = [];
  let volumeRiemann = 0;
  for (let i = 0; i < n; i++) {
    const xi = a + (i + 0.5) * dx;
    const rawY = fn(xi);
    const rMath = Number.isFinite(rawY) ? Math.abs(rawY) : 0;
    volumeRiemann += Math.PI * rMath * rMath * dx;
    const pxR = Math.max(2, (rMath / refMaxR) * maxPixelR);
    let label: string | undefined;
    if (i === 0) label = `x=${a.toFixed(1)}`;
    else if (i === n - 1) label = revolve.label ? `${revolve.label} (x=${b.toFixed(1)})` : `x=${b.toFixed(1)}`;
    slices.push({
      label,
      z: xi,
      color,
      opacity: 0.9,
      height: diskHeight,
      shapes: [{ kind: 'circle', r: pxR }],
    });
  }

  // Simpson's rule reference integral for `pi * ∫ f(x)^2 dx`.
  const simpsonN = 256;
  const dxS = (b - a) / simpsonN;
  const integrand = (x: number): number => {
    const y = fn(x);
    return Number.isFinite(y) ? Math.PI * y * y : 0;
  };
  let simpsonSum = integrand(a) + integrand(b);
  for (let i = 1; i < simpsonN; i++) {
    simpsonSum += (i % 2 === 1 ? 4 : 2) * integrand(a + i * dxS);
  }
  const volumeExact = (simpsonSum * dxS) / 3;

  return { slices, count: n, dx, volumeRiemann, volumeExact };
}

/** Scales RGB luminance smoothly for bottom-to-top 2.5D depth shading. */
export function applyDepthShade(color: string, shade: number): string {
  const factor = clamp(Number.isFinite(shade) ? shade : 1, 0.2, 1.3);
  const rgb = parseHexRgb(color);
  if (!rgb) return color;
  const r = clamp(Math.round(rgb[0] * factor), 0, 255);
  const g = clamp(Math.round(rgb[1] * factor), 0, 255);
  const b = clamp(Math.round(rgb[2] * factor), 0, 255);
  return `rgb(${r}, ${g}, ${b})`;
}

function isLightBackground(color: string): boolean {
  const rgb = parseHexRgb(color);
  if (!rgb) return false;
  const lum = (0.299 * rgb[0] + 0.587 * rgb[1] + 0.114 * rgb[2]) / 255;
  return lum > 0.58;
}

/** Rotates a 2D cross-section point by `angleRad` and foreshortens Y by `tilt`. */
export function projectStackPoint(
  x: number,
  y: number,
  angleRad: number,
  tilt: number,
): { x: number; y: number } {
  const safeTilt = clamp(Number.isFinite(tilt) ? tilt : 0.55, 0.2, 1.0);
  const c = Math.cos(angleRad);
  const s = Math.sin(angleRad);
  return {
    x: x * c - y * s,
    y: (x * s + y * c) * safeTilt,
  };
}

function normalizeShape(raw: Record<string, unknown>): StackShapeSpec {
  const kindRaw = String(raw.kind ?? raw.shape ?? raw.type ?? 'circle').trim().toLowerCase() as StackShapeKind;
  const kind: StackShapeKind = VALID_SHAPES.has(kindRaw) ? kindRaw : 'circle';
  let pts: StackShapeSpec['pts'];
  const rawPts = raw.pts ?? raw.points;
  if (Array.isArray(rawPts)) {
    pts = rawPts
      .map((p): [number, number] | null => {
        if (Array.isArray(p) && p.length >= 2) {
          return [finNum(p[0], 0), finNum(p[1], 0)];
        }
        if (p && typeof p === 'object') {
          const obj = p as Record<string, unknown>;
          return [finNum(obj.x, 0), finNum(obj.y, 0)];
        }
        return null;
      })
      .filter((p): p is [number, number] => p !== null);
  }
  return {
    kind,
    x: optNum(raw.x),
    y: optNum(raw.y),
    r: optNum(raw.r ?? raw.radius),
    inner: optNum(raw.inner ?? raw.innerR ?? raw.inner_r),
    rx: optNum(raw.rx),
    ry: optNum(raw.ry),
    w: optNum(raw.w ?? raw.width),
    h: optNum(raw.h ?? raw.height),
    pts,
    fill: safeColor(raw.fill ?? raw.color),
    stroke: safeColor(raw.stroke),
    sw: optNum(raw.sw ?? raw.strokeWidth ?? raw.stroke_width),
    label: typeof raw.label === 'string' ? raw.label : undefined,
    startAngle: optNum(raw.startAngle ?? raw.start_angle),
    endAngle: optNum(raw.endAngle ?? raw.end_angle),
  };
}

/** Normalizes a `didactum-stack` JSON spec with safe bounds. */
export function normalizeStackSpec(raw: StackSpec | unknown): NormalizedStackSpec {
  const obj = raw && typeof raw === 'object' ? (raw as Record<string, unknown>) : {};
  const rawView = Array.isArray(obj.view) && obj.view.length === 2 ? obj.view : DEFAULT_VIEW;
  const view: [number, number] = [
    clamp(finNum(rawView[0], DEFAULT_VIEW[0]), 64, 4096),
    clamp(finNum(rawView[1], DEFAULT_VIEW[1]), 64, 4096),
  ];
  const depthShadeRaw = obj.depthShade ?? obj.depth_shade;
  const depthShade = depthShadeRaw === undefined ? true : depthShadeRaw === true || depthShadeRaw === 'on';

  let revolve: StackRevolveSpec | undefined;
  if (obj.revolve && typeof obj.revolve === 'object') {
    const rev = obj.revolve as Record<string, unknown>;
    const expr = typeof rev.expr === 'string' ? rev.expr.trim() : '';
    const from = finNum(rev.from, NaN);
    const to = finNum(rev.to, NaN);
    if (expr && Number.isFinite(from) && Number.isFinite(to) && from !== to && compileMathExpr(expr)) {
      revolve = {
        expr,
        from,
        to,
        slices: optNum(rev.slices) !== undefined ? clamp(Math.round(finNum(rev.slices, 16)), 4, 32) : 16,
        color: safeColor(rev.color, DEFAULT_SLICE_COLOR),
        label: typeof rev.label === 'string' && rev.label.trim() ? rev.label.trim() : undefined,
      };
    }
  }

  let slices: StackSliceSpec[] = [];
  if (Array.isArray(obj.slices)) {
    for (let i = 0; i < Math.min(128, obj.slices.length); i++) {
      const s = obj.slices[i] as Record<string, unknown>;
      if (!s || typeof s !== 'object') continue;
      const shapesRaw = Array.isArray(s.shapes) ? s.shapes : [];
      const shapes: StackShapeSpec[] = [];
      for (const sh of shapesRaw) {
        if (sh && typeof sh === 'object') shapes.push(normalizeShape(sh as Record<string, unknown>));
      }
      slices.push({
        label: typeof s.label === 'string' && s.label.trim() ? s.label.trim() : undefined,
        z: finNum(s.z, i),
        color: safeColor(s.color ?? s.fill, DEFAULT_SLICE_COLOR) ?? DEFAULT_SLICE_COLOR,
        opacity: clamp(finNum(s.opacity, 0.92), 0.05, 1),
        height: optNum(s.height),
        shapes,
      });
    }
  }

  // Synthesize disk slices dynamically when `revolve` is specified (even if `slices` is omitted!).
  if (revolve) {
    const revResult = synthesizeRevolveSlices(revolve, revolve.slices, view);
    if (revResult) slices = revResult.slices;
  }

  return {
    version: Math.max(1, Math.round(finNum(obj.version, 1))),
    view,
    bg: normalizeBgToken(obj.bg),
    angle: ((finNum(obj.angle, 35) % 360) + 360) % 360,
    tilt: clamp(finNum(obj.tilt, 0.55), 0.2, 1.0),
    step: clamp(finNum(obj.step, 6), 1, 48),
    explode: clamp(finNum(obj.explode, 0), 0, 1),
    depthShade,
    spin: clamp(finNum(obj.spin, 0), -120, 120),
    revolve,
    slices,
  };
}

/**
 * Orders slices bottom-to-top by `z`, applies `step * (1 + explode * 3.5)` vertical
 * offset centered around Y=0, and computes smooth bottom-to-top luminance depth shading.
 */
export function computeSliceLayout(
  spec: NormalizedStackSpec,
  explodeOverride?: number,
): ProjectedSliceInfo[] {
  const ordered = [...spec.slices].sort((a, b) => a.z - b.z);
  const n = ordered.length;
  if (n === 0) return [];
  const explode = clamp(explodeOverride ?? spec.explode, 0, 1);
  const effectiveStep = spec.revolve
    ? (Math.min(spec.view[1] * 0.52, 160) / Math.max(1, n)) * (1 + explode * 1.4)
    : spec.step * (1 + explode * 3.5);
  const totalHeight = (n - 1) * effectiveStep;
  const out: ProjectedSliceInfo[] = [];

  for (let i = 0; i < n; i++) {
    const slice = ordered[i]!;
    const depthT = n <= 1 ? 1 : i / (n - 1);
    const shade = spec.depthShade ? 0.45 + 0.55 * depthT : 1.0;
    // Lower Z renders lower on screen (+Y), higher Z renders higher on screen (-Y).
    const offsetY = totalHeight / 2 - i * effectiveStep;
    out.push({
      index: i,
      label: slice.label,
      z: slice.z,
      offsetY,
      shade,
      shadedColor: applyDepthShade(slice.color, shade),
      opacity: slice.opacity,
      height: slice.height,
      shapes: slice.shapes,
    });
  }
  return out;
}

function buildEllipseLoop(cx: number, cy: number, rx: number, ry: number, segments = CIRCLE_SEGMENTS): Array<[number, number]> {
  const pts: Array<[number, number]> = [];
  for (let i = 0; i < segments; i++) {
    const theta = (i / segments) * Math.PI * 2;
    pts.push([cx + rx * Math.cos(theta), cy + ry * Math.sin(theta)]);
  }
  return pts;
}

function traceProjectedLoop(
  ctx: CanvasRenderingContext2D,
  pts: ReadonlyArray<[number, number]>,
  angleRad: number,
  tilt: number,
  offsetY: number,
  reverse = false,
): { maxAbsX: number; edgeY: number } {
  let maxAbsX = 0;
  let edgeY = offsetY;
  const len = pts.length;
  for (let i = 0; i < len; i++) {
    const [rawX, rawY] = pts[reverse ? len - 1 - i : i]!;
    const p = projectStackPoint(rawX, rawY, angleRad, tilt);
    const py = p.y + offsetY;
    if (Math.abs(p.x) > maxAbsX) {
      maxAbsX = Math.abs(p.x);
      edgeY = py;
    }
    if (i === 0) ctx.moveTo(p.x, py);
    else ctx.lineTo(p.x, py);
  }
  ctx.closePath();
  return { maxAbsX, edgeY };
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
 * Mounts a sandboxed, full-bleed responsive 2.5D Z-slice stack viewer.
 */
export function mountStack(
  container: HTMLElement,
  rawSpec: StackSpec,
  opts: StackMountOptions = {},
): StackController {
  let spec = normalizeStackSpec(rawSpec);
  const reducedMotion = detectReducedMotion(opts.reducedMotion);

  const canvas = document.createElement('canvas');
  canvas.className = 'stage-stack-canvas';
  canvas.setAttribute('role', 'img');
  canvas.setAttribute('aria-label', 'Interactive 2.5D layer stack');

  const readoutEl = document.createElement('div');
  readoutEl.className = 'stage-stack-readout';
  readoutEl.setAttribute('aria-live', 'polite');
  readoutEl.hidden = true;

  const controlsEl = document.createElement('div');
  controlsEl.className = 'stage-stack-controls';

  const explodeLabel = document.createElement('label');
  explodeLabel.className = 'stage-stack-field';
  const explodeText = document.createElement('span');
  explodeText.className = 'stage-stack-label';
  explodeText.textContent = 'Explode';
  const explodeSlider = document.createElement('input');
  explodeSlider.type = 'range';
  explodeSlider.className = 'stage-stack-slider';
  explodeSlider.min = '0';
  explodeSlider.max = '1';
  explodeSlider.step = '0.01';
  explodeSlider.value = String(spec.explode);
  explodeSlider.setAttribute('aria-label', 'Explode layers');
  explodeLabel.append(explodeText, explodeSlider);

  const slicesLabel = document.createElement('label');
  slicesLabel.className = 'stage-stack-field';
  slicesLabel.setAttribute('data-stack-slices', 'true');
  const slicesText = document.createElement('span');
  slicesText.className = 'stage-stack-label';
  slicesText.textContent = 'Slices';
  const slicesSlider = document.createElement('input');
  slicesSlider.type = 'range';
  slicesSlider.className = 'stage-stack-slider stage-stack-slices-slider';
  slicesSlider.min = '4';
  slicesSlider.max = '32';
  slicesSlider.step = '1';
  let revolveSlices = clamp(Math.round(spec.revolve?.slices ?? 16), 4, 32);
  slicesSlider.value = String(revolveSlices);
  slicesSlider.setAttribute('aria-label', 'Number of disk slices');
  const slicesVal = document.createElement('span');
  slicesVal.className = 'stage-stack-val';
  slicesVal.textContent = String(revolveSlices);
  slicesLabel.append(slicesText, slicesSlider, slicesVal);
  slicesLabel.hidden = !spec.revolve;

  const spinBtn = document.createElement('button');
  spinBtn.type = 'button';
  spinBtn.className = 'stage-stack-btn';
  let spinning = !reducedMotion && Math.abs(spec.spin) > 0.1;
  const syncSpinBtn = () => {
    spinBtn.textContent = spinning ? 'Pause' : 'Spin';
    spinBtn.setAttribute('aria-pressed', String(spinning));
  };
  syncSpinBtn();

  controlsEl.append(explodeLabel, slicesLabel, spinBtn);
  container.replaceChildren(canvas, readoutEl, controlsEl);

  let activeRevolve: RevolveResult | null = spec.revolve
    ? synthesizeRevolveSlices(spec.revolve, revolveSlices, spec.view)
    : null;
  if (activeRevolve) spec = { ...spec, slices: activeRevolve.slices };

  const syncRevolveReadout = (resolvedBg: string) => {
    slicesLabel.hidden = !spec.revolve || !activeRevolve;
    if (!activeRevolve || !spec.revolve) {
      readoutEl.hidden = true;
      return;
    }
    slicesVal.textContent = String(activeRevolve.count);
    readoutEl.textContent = `N = ${activeRevolve.count} · Δx = ${activeRevolve.dx.toFixed(2)} · V ≈ ${activeRevolve.volumeRiemann.toFixed(2)} · ∫ ≈ ${activeRevolve.volumeExact.toFixed(2)}`;
    readoutEl.hidden = false;
    const lightBg = isLightBackground(resolvedBg);
    readoutEl.classList.toggle('is-light-bg', lightBg);
    readoutEl.classList.toggle('is-dark-bg', !lightBg);
    controlsEl.classList.toggle('is-light-bg', lightBg);
    controlsEl.classList.toggle('is-dark-bg', !lightBg);
  };

  const ctx = canvas.getContext('2d');
  let angleDeg = spec.angle;
  let explode = spec.explode;
  let viewportW = spec.view[0];
  let viewportH = spec.view[1];
  let destroyed = false;
  let rafId: number | null = null;
  let lastWallMs = 0;

  // Pointer orbit drag state
  let dragging = false;
  let dragStartX = 0;
  let dragStartAngle = 0;
  let activePointerId: number | null = null;

  const renderFrame = (nextAngleDeg: number, nextExplode: number): void => {
    if (destroyed) return;
    angleDeg = ((Number.isFinite(nextAngleDeg) ? nextAngleDeg : angleDeg) % 360 + 360) % 360;
    explode = clamp(Number.isFinite(nextExplode) ? nextExplode : explode, 0, 1);
    if (!ctx) return;

    const [vw, vh] = spec.view;
    const resolvedBg = resolveContainerBg(container, spec.bg);
    const lightBg = isLightBackground(resolvedBg);
    const labelColor = lightBg ? '#1e293b' : '#e2e8f0';
    const leaderColor = lightBg ? 'rgba(30,41,59,0.45)' : 'rgba(226,232,240,0.42)';
    const rimColor = lightBg ? 'rgba(15,23,42,0.22)' : 'rgba(255,255,255,0.22)';
    syncRevolveReadout(resolvedBg);

    ctx.save();
    ctx.fillStyle = resolvedBg;
    ctx.fillRect(0, 0, viewportW, viewportH);

    const angleRad = (angleDeg * Math.PI) / 180;
    const layout = computeSliceLayout(spec, explode);
    let maxShapeR = 48;
    for (const slice of layout) {
      for (const sh of slice.shapes) {
        const rx = Math.max(sh.r ?? 0, sh.rx ?? 0, sh.ry ?? 0, (sh.w ?? 0) * 0.5, (sh.h ?? 0) * 0.5);
        if (rx > maxShapeR) maxShapeR = rx;
      }
    }
    const verticalSpan =
      layout.length > 1
        ? Math.abs(layout[0]!.offsetY - layout[layout.length - 1]!.offsetY) + maxShapeR * 2 * spec.tilt + 60
        : vh;
    const scale = Math.min(viewportW / vw, viewportH / Math.max(vh, verticalSpan));
    ctx.translate(viewportW / 2, viewportH / 2);
    ctx.scale(scale, scale);

    const labelAnchors: Array<{ label: string; edgeX: number; edgeY: number; side: 1 | -1; color: string }> = [];

    // Draw bottom-to-top so upper slices cleanly occlude lower slices.
    for (const slice of layout) {
      ctx.save();
      ctx.globalAlpha = slice.opacity;
      let sliceMaxX = 0;
      let sliceEdgeY = slice.offsetY;

      for (const sh of slice.shapes) {
        const fill = sh.fill ? applyDepthShade(sh.fill, slice.shade) : slice.shadedColor;
        const stroke = sh.stroke ? applyDepthShade(sh.stroke, Math.min(1.15, slice.shade + 0.12)) : rimColor;
        const sw = Math.max(0.5, sh.sw ?? 1.1);
        const cx = sh.x ?? 0;
        const cy = sh.y ?? 0;

        switch (sh.kind) {
          case 'circle': {
            const r = Math.max(1, sh.r ?? 48);
            const pts = buildEllipseLoop(cx, cy, r, r);
            if (slice.height && slice.height > 0) {
              const halfH = slice.height * 0.45;
              const sideFill = sh.fill
                ? applyDepthShade(sh.fill, Math.max(0.35, slice.shade * 0.78))
                : applyDepthShade(slice.shadedColor, 0.78);
              ctx.beginPath();
              traceProjectedLoop(ctx, pts, angleRad, spec.tilt, slice.offsetY + halfH);
              ctx.fillStyle = sideFill;
              ctx.fill();
              ctx.beginPath();
              const centerTop = projectStackPoint(cx, cy, angleRad, spec.tilt);
              ctx.rect(centerTop.x - r, centerTop.y + slice.offsetY - halfH, r * 2, halfH * 2);
              ctx.fillStyle = sideFill;
              ctx.fill();
              ctx.beginPath();
              const ext = traceProjectedLoop(ctx, pts, angleRad, spec.tilt, slice.offsetY - halfH);
              if (ext.maxAbsX > sliceMaxX) {
                sliceMaxX = ext.maxAbsX;
                sliceEdgeY = ext.edgeY;
              }
              ctx.fillStyle = fill;
              ctx.fill();
              ctx.strokeStyle = stroke;
              ctx.lineWidth = sw;
              ctx.stroke();
              break;
            }
            ctx.beginPath();
            const ext = traceProjectedLoop(ctx, pts, angleRad, spec.tilt, slice.offsetY);
            if (ext.maxAbsX > sliceMaxX) {
              sliceMaxX = ext.maxAbsX;
              sliceEdgeY = ext.edgeY;
            }
            ctx.fillStyle = fill;
            ctx.fill();
            ctx.strokeStyle = stroke;
            ctx.lineWidth = sw;
            ctx.stroke();
            break;
          }
          case 'ellipse': {
            const rx = Math.max(1, sh.rx ?? sh.r ?? 54);
            const ry = Math.max(1, sh.ry ?? sh.r ?? 36);
            const pts = buildEllipseLoop(cx, cy, rx, ry);
            ctx.beginPath();
            const ext = traceProjectedLoop(ctx, pts, angleRad, spec.tilt, slice.offsetY);
            if (ext.maxAbsX > sliceMaxX) {
              sliceMaxX = ext.maxAbsX;
              sliceEdgeY = ext.edgeY;
            }
            ctx.fillStyle = fill;
            ctx.fill();
            ctx.strokeStyle = stroke;
            ctx.lineWidth = sw;
            ctx.stroke();
            break;
          }
          case 'ring': {
            const r = Math.max(2, sh.r ?? 54);
            const inner = clamp(sh.inner ?? r * 0.55, 0.5, r - 0.5);
            const outerPts = buildEllipseLoop(cx, cy, r, r);
            const innerPts = buildEllipseLoop(cx, cy, inner, inner);
            ctx.beginPath();
            const ext = traceProjectedLoop(ctx, outerPts, angleRad, spec.tilt, slice.offsetY);
            traceProjectedLoop(ctx, innerPts, angleRad, spec.tilt, slice.offsetY, true);
            if (ext.maxAbsX > sliceMaxX) {
              sliceMaxX = ext.maxAbsX;
              sliceEdgeY = ext.edgeY;
            }
            ctx.fillStyle = fill;
            ctx.fill('evenodd');
            ctx.strokeStyle = stroke;
            ctx.lineWidth = sw;
            ctx.stroke();
            break;
          }
          case 'rect': {
            const hw = (sh.w ?? 88) / 2;
            const hh = (sh.h ?? 64) / 2;
            const pts: Array<[number, number]> = [
              [cx - hw, cy - hh],
              [cx + hw, cy - hh],
              [cx + hw, cy + hh],
              [cx - hw, cy + hh],
            ];
            ctx.beginPath();
            const ext = traceProjectedLoop(ctx, pts, angleRad, spec.tilt, slice.offsetY);
            if (ext.maxAbsX > sliceMaxX) {
              sliceMaxX = ext.maxAbsX;
              sliceEdgeY = ext.edgeY;
            }
            ctx.fillStyle = fill;
            ctx.fill();
            ctx.strokeStyle = stroke;
            ctx.lineWidth = sw;
            ctx.stroke();
            break;
          }
          case 'polygon': {
            const rawPts = sh.pts ?? [];
            if (rawPts.length < 2) break;
            const pts = rawPts.map((p): [number, number] => (Array.isArray(p) ? [p[0], p[1]] : [p.x, p.y]));
            ctx.beginPath();
            const ext = traceProjectedLoop(ctx, pts, angleRad, spec.tilt, slice.offsetY);
            if (ext.maxAbsX > sliceMaxX) {
              sliceMaxX = ext.maxAbsX;
              sliceEdgeY = ext.edgeY;
            }
            ctx.fillStyle = fill;
            ctx.fill();
            ctx.strokeStyle = stroke;
            ctx.lineWidth = sw;
            ctx.stroke();
            break;
          }
          case 'dot': {
            const p = projectStackPoint(cx, cy, angleRad, spec.tilt);
            const r = Math.max(2, sh.r ?? 4);
            ctx.beginPath();
            ctx.arc(p.x, p.y + slice.offsetY, r, 0, Math.PI * 2);
            ctx.fillStyle = sh.fill ?? '#fbbf24';
            ctx.fill();
            if (sh.label) {
              ctx.font = '500 10px system-ui, -apple-system, sans-serif';
              ctx.fillStyle = labelColor;
              ctx.textAlign = 'left';
              ctx.textBaseline = 'middle';
              ctx.fillText(sh.label, p.x + r + 4, p.y + slice.offsetY);
            }
            break;
          }
          case 'line': {
            const hw = (sh.w ?? 60) / 2;
            const p1 = projectStackPoint(cx - hw, cy, angleRad, spec.tilt);
            const p2 = projectStackPoint(cx + hw, cy, angleRad, spec.tilt);
            ctx.beginPath();
            ctx.moveTo(p1.x, p1.y + slice.offsetY);
            ctx.lineTo(p2.x, p2.y + slice.offsetY);
            ctx.strokeStyle = stroke;
            ctx.lineWidth = sw;
            ctx.stroke();
            break;
          }
          case 'arc': {
            const r = Math.max(2, sh.r ?? 44);
            const start = ((sh.startAngle ?? 0) * Math.PI) / 180;
            const end = ((sh.endAngle ?? 180) * Math.PI) / 180;
            const steps = 24;
            ctx.beginPath();
            for (let sIdx = 0; sIdx <= steps; sIdx++) {
              const theta = start + ((end - start) * sIdx) / steps;
              const p = projectStackPoint(cx + r * Math.cos(theta), cy + r * Math.sin(theta), angleRad, spec.tilt);
              if (sIdx === 0) ctx.moveTo(p.x, p.y + slice.offsetY);
              else ctx.lineTo(p.x, p.y + slice.offsetY);
            }
            ctx.strokeStyle = stroke;
            ctx.lineWidth = sw;
            ctx.stroke();
            break;
          }
        }
      }

      if (slice.label) {
        const side: 1 | -1 = labelAnchors.length % 2 === 0 ? 1 : -1;
        labelAnchors.push({
          label: slice.label,
          edgeX: side * Math.max(24, sliceMaxX),
          edgeY: sliceEdgeY,
          side,
          color: slice.shadedColor,
        });
      }
      ctx.restore();
    }

    // Crisp leader-line labels for named slices inside viewport margins.
    if (labelAnchors.length > 0) {
      ctx.save();
      ctx.font = '500 10.5px system-ui, -apple-system, sans-serif';
      ctx.textBaseline = 'middle';
      const labelMarginX = vw * 0.46;
      for (const item of labelAnchors) {
        const endX = item.side * Math.min(labelMarginX - 42, Math.abs(item.edgeX) + 28);
        ctx.beginPath();
        ctx.moveTo(item.edgeX, item.edgeY);
        ctx.lineTo(endX, item.edgeY);
        ctx.strokeStyle = leaderColor;
        ctx.lineWidth = 1;
        ctx.stroke();

        ctx.beginPath();
        ctx.arc(item.edgeX, item.edgeY, 2, 0, Math.PI * 2);
        ctx.fillStyle = item.color;
        ctx.fill();

        ctx.fillStyle = labelColor;
        ctx.textAlign = item.side === 1 ? 'left' : 'right';
        ctx.fillText(item.label, endX + item.side * 5, item.edgeY);
      }
      ctx.restore();
    }

    ctx.restore();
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
    renderFrame(angleDeg, explode);
  };

  const onExplodeInput = () => {
    explode = clamp(finNum(explodeSlider.value, 0), 0, 1);
    renderFrame(angleDeg, explode);
    opts.onInteract?.({ kind: 'explode', explode });
  };

  const onSlicesInput = () => {
    if (!spec.revolve) return;
    revolveSlices = clamp(Math.round(finNum(slicesSlider.value, revolveSlices)), 4, 32);
    activeRevolve = synthesizeRevolveSlices(spec.revolve, revolveSlices, spec.view);
    if (activeRevolve) {
      spec = { ...spec, revolve: { ...spec.revolve, slices: revolveSlices }, slices: activeRevolve.slices };
    }
    renderFrame(angleDeg, explode);
    opts.onInteract?.({ kind: 'slices', slices: revolveSlices });
  };

  const spinTick = (nowMs: number) => {
    if (destroyed || !spinning || dragging) {
      rafId = null;
      return;
    }
    const dt = lastWallMs > 0 ? clamp((nowMs - lastWallMs) / 1000, 0, 0.1) : 1 / 60;
    lastWallMs = nowMs;
    const degPerSec = Math.abs(spec.spin) > 0.1 ? spec.spin : 14;
    angleDeg = (angleDeg + degPerSec * dt + 360) % 360;
    renderFrame(angleDeg, explode);
    if (typeof requestAnimationFrame === 'function') {
      rafId = requestAnimationFrame(spinTick);
    }
  };

  const startSpin = () => {
    if (destroyed || rafId !== null || typeof requestAnimationFrame !== 'function') return;
    lastWallMs = typeof performance !== 'undefined' ? performance.now() : Date.now();
    rafId = requestAnimationFrame(spinTick);
  };

  const stopSpin = () => {
    if (rafId !== null && typeof cancelAnimationFrame === 'function') {
      cancelAnimationFrame(rafId);
    }
    rafId = null;
  };

  const setSpinning = (next: boolean) => {
    if (destroyed) return;
    const flag = Boolean(next);
    if (flag === spinning) return;
    spinning = flag;
    syncSpinBtn();
    if (spinning) startSpin();
    else stopSpin();
  };

  const onSpinClick = () => {
    setSpinning(!spinning);
    opts.onInteract?.({ kind: 'spin', spinning });
  };

  const onPointerDown = (ev: Event) => {
    const pe = ev as PointerEvent;
    dragging = true;
    activePointerId = pe.pointerId;
    dragStartX = pe.clientX;
    dragStartAngle = angleDeg;
    canvas.classList.add('is-dragging');
    try {
      canvas.setPointerCapture?.(pe.pointerId);
    } catch {
      // Ignore synthetic events without active pointer id.
    }
    stopSpin();
  };

  const onPointerMove = (ev: Event) => {
    if (!dragging) return;
    const pe = ev as PointerEvent;
    const dx = pe.clientX - dragStartX;
    const nextAngle = ((dragStartAngle + dx * 0.75) % 360 + 360) % 360;
    renderFrame(nextAngle, explode);
  };

  const finishDrag = (ev?: Event) => {
    if (!dragging) return;
    dragging = false;
    canvas.classList.remove('is-dragging');
    const pe = ev as PointerEvent | undefined;
    if (pe && activePointerId !== null) {
      try {
        canvas.releasePointerCapture?.(activePointerId);
      } catch {
        // Ignore if already released.
      }
    }
    activePointerId = null;
    opts.onInteract?.({ kind: 'orbit', angle: Math.round(angleDeg) });
    if (spinning) startSpin();
  };

  explodeSlider.addEventListener('input', onExplodeInput);
  slicesSlider.addEventListener('input', onSlicesInput);
  spinBtn.addEventListener('click', onSpinClick);
  canvas.addEventListener('pointerdown', onPointerDown);
  canvas.addEventListener('pointermove', onPointerMove);
  canvas.addEventListener('pointerup', finishDrag);
  canvas.addEventListener('pointercancel', finishDrag);

  let resizeObserver: ResizeObserver | null = null;
  const onWinResize = () => resizeCanvas();
  if (typeof ResizeObserver === 'function') {
    resizeObserver = new ResizeObserver(() => resizeCanvas());
    resizeObserver.observe(container);
  } else if (typeof window !== 'undefined') {
    window.addEventListener('resize', onWinResize);
  }

  resizeCanvas();
  if (spinning) startSpin();

  return {
    update(nextSpec: StackSpec) {
      if (destroyed) return;
      spec = normalizeStackSpec(nextSpec);
      if (spec.revolve) {
        revolveSlices = clamp(Math.round(nextSpec.revolve?.slices ?? revolveSlices), 4, 32);
        slicesSlider.value = String(revolveSlices);
        activeRevolve = synthesizeRevolveSlices(spec.revolve, revolveSlices, spec.view);
        if (activeRevolve) spec = { ...spec, slices: activeRevolve.slices };
      } else {
        activeRevolve = null;
      }
      if (nextSpec.angle !== undefined) angleDeg = spec.angle;
      if (nextSpec.explode !== undefined) {
        explode = spec.explode;
        explodeSlider.value = String(explode);
      }
      renderFrame(angleDeg, explode);
    },
    renderFrame(nextAngleDeg: number, nextExplode: number) {
      explodeSlider.value = String(clamp(nextExplode, 0, 1));
      renderFrame(nextAngleDeg, nextExplode);
    },
    setSpinning(next: boolean) {
      setSpinning(next);
    },
    isSpinning() {
      return spinning;
    },
    refresh() {
      renderFrame(angleDeg, explode);
    },
    destroy() {
      if (destroyed) return;
      destroyed = true;
      stopSpin();
      resizeObserver?.disconnect();
      if (typeof window !== 'undefined') {
        window.removeEventListener('resize', onWinResize);
      }
      explodeSlider.removeEventListener('input', onExplodeInput);
      slicesSlider.removeEventListener('input', onSlicesInput);
      spinBtn.removeEventListener('click', onSpinClick);
      canvas.removeEventListener('pointerdown', onPointerDown);
      canvas.removeEventListener('pointermove', onPointerMove);
      canvas.removeEventListener('pointerup', finishDrag);
      canvas.removeEventListener('pointercancel', finishDrag);
    },
  };
}
