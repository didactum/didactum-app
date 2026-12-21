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
  slices: StackSliceSpec[];
}

export interface ProjectedSliceInfo {
  index: number;
  label?: string;
  z: number;
  offsetY: number;
  shade: number;
  shadedColor: string;
  opacity: number;
  shapes: StackShapeSpec[];
}

export interface StackInteractEvent {
  kind: 'orbit' | 'explode' | 'spin';
  angle?: number;
  explode?: number;
  spinning?: boolean;
}

export interface StackMountOptions {
  reducedMotion?: boolean;
  onInteract?: (ev: StackInteractEvent) => void;
}

export interface StackController {
  update: (spec: StackSpec) => void;
  destroy: () => void;
  renderFrame: (angleDeg: number, explode: number) => void;
}

const DEFAULT_VIEW: [number, number] = [420, 320];
const DEFAULT_BG = '#0d131d';
const DEFAULT_SLICE_COLOR = '#38bdf8';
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
  return null;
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

  const slices: StackSliceSpec[] = [];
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

  return {
    version: Math.max(1, Math.round(finNum(obj.version, 1))),
    view,
    bg: safeColor(obj.bg, DEFAULT_BG) ?? DEFAULT_BG,
    angle: ((finNum(obj.angle, 35) % 360) + 360) % 360,
    tilt: clamp(finNum(obj.tilt, 0.55), 0.2, 1.0),
    step: clamp(finNum(obj.step, 6), 1, 48),
    explode: clamp(finNum(obj.explode, 0), 0, 1),
    depthShade,
    spin: clamp(finNum(obj.spin, 0), -120, 120),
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
  const effectiveStep = spec.step * (1 + explode * 3.5);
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

  const spinBtn = document.createElement('button');
  spinBtn.type = 'button';
  spinBtn.className = 'stage-stack-btn';
  let spinning = !reducedMotion && Math.abs(spec.spin) > 0.1;
  const syncSpinBtn = () => {
    spinBtn.textContent = spinning ? 'Pause' : 'Spin';
    spinBtn.setAttribute('aria-pressed', String(spinning));
  };
  syncSpinBtn();

  controlsEl.append(explodeLabel, spinBtn);
  container.replaceChildren(canvas, controlsEl);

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
    const lightBg = isLightBackground(spec.bg);
    const labelColor = lightBg ? '#1e293b' : '#e2e8f0';
    const leaderColor = lightBg ? 'rgba(30,41,59,0.45)' : 'rgba(226,232,240,0.42)';
    const rimColor = lightBg ? 'rgba(15,23,42,0.22)' : 'rgba(255,255,255,0.22)';

    ctx.save();
    ctx.fillStyle = spec.bg;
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

  const onSpinClick = () => {
    spinning = !spinning;
    syncSpinBtn();
    if (spinning) startSpin();
    else stopSpin();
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
    destroy() {
      if (destroyed) return;
      destroyed = true;
      stopSpin();
      resizeObserver?.disconnect();
      if (typeof window !== 'undefined') {
        window.removeEventListener('resize', onWinResize);
      }
      explodeSlider.removeEventListener('input', onExplodeInput);
      spinBtn.removeEventListener('click', onSpinClick);
      canvas.removeEventListener('pointerdown', onPointerDown);
      canvas.removeEventListener('pointermove', onPointerMove);
      canvas.removeEventListener('pointerup', finishDrag);
      canvas.removeEventListener('pointercancel', finishDrag);
    },
  };
}
