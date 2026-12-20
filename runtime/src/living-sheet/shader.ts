/**
 * Living Sheet WebGPU-Primary + naga WebGL2-Fallback + 2D Scalar-Field Contour Renderer.
 *
 * Replaces v0.6.0's `field <id>: <expr>` text chip stub with a real GPU/CPU field renderer:
 * 1. Detects SecureContext + WebGPU (`navigator.gpu?.requestAdapter()`) -> renders WGSL natively.
 * 2. Falls back cleanly to WebGL2 (`#version 300 es`) with naga std140 UBO byte offsets (`uniformBlocks`).
 * 3. Falls back cleanly to deterministic 2D `<canvas>` scalar-field contour rendering if headless/no-GPU.
 * 4. Blank-frame readback watchdog (`detectBlankRgba`) & frame-time watchdog auto-step resolution
 *    or downgrade cleanly instead of showing a black canvas or hanging WKWebView.
 *
 * Zero `eval`, zero `new Function`, zero `innerHTML`.
 */

import { compileExpression, expressionVariables, type Compiled } from '../expression.js';

export type ShaderBackend = 'webgpu' | 'webgl2' | 'canvas2d';

export type UniformFieldType = 'f32' | 'i32' | 'u32' | 'vec2' | 'vec3' | 'vec4';

export interface UniformFieldSpec {
  name: string;
  /** Exact byte offset produced by naga std140 UBO reflection. */
  offset: number;
  /** Byte size of this member (e.g. 4 for f32, 8 for vec2, 16 for vec4). */
  size: number;
  type: UniformFieldType;
}

export interface UniformBlockLayout {
  name: string;
  binding: number;
  group?: number;
  byteSize: number;
  fields: readonly UniformFieldSpec[];
}

export interface FieldShaderSpec {
  id: string;
  /** Native WebGPU WGSL source (optional if expr is supplied). */
  wgsl?: string;
  /** Transpiled WebGL2 `#version 300 es` fragment shader from naga (optional). */
  glsl?: string;
  /** Safe scalar field formula `f(x, y, t, ...params)` compiled without eval. */
  expr?: string;
  /** naga std140 uniform block layouts with exact byte offsets. */
  uniformBlocks?: readonly UniformBlockLayout[];
  /** Initial parameter values (e.g. from sheet handles). */
  params?: Record<string, number>;
  /** World domain mapped across the field canvas. Defaults to [-3, 3] x [-3, 3]. */
  domain?: { minX: number; maxX: number; minY: number; maxY: number };
}

export interface BlankCheckResult {
  blank: boolean;
  reason: 'ok' | 'empty' | 'all_transparent' | 'all_black' | 'uniform_flat';
  variance: number;
  nonZeroAlpha: number;
}

export interface FrameBudgetStatus {
  resolutionScale: number;
  shouldFallback: boolean;
  emaMs: number;
  slowStreak: number;
}

export interface ShaderFrameReport {
  backend: ShaderBackend;
  width: number;
  height: number;
  resolutionScale: number;
  frameMs: number;
  blankCheck: BlankCheckResult;
  /** Non-null when rendered via canvas2d or readback was performed. */
  rgba?: Uint8ClampedArray;
}

export interface FieldRendererOptions {
  /** Preferred starting backend (auto-detected if omitted). */
  preferredBackend?: ShaderBackend;
  /** Override SecureContext detection for testing. */
  isSecureContext?: boolean;
  /** Optional injectable WebGPU navigator.gpu for testing. */
  gpu?: WebGpuNavigatorLike | null;
  /** Frame time budget in ms before stepping resolution down. Default 24ms. */
  frameBudgetMs?: number;
  /** Consecutive blank frames before automatic backend fallback. Default 2. */
  blankFrameThreshold?: number;
  /** Injectable high-res clock in ms. */
  nowMs?: () => number;
  /** Called whenever watchdog downgrades resolution or backend. */
  onFallback?: (info: { from: ShaderBackend; to: ShaderBackend; reason: string }) => void;
}

/* ---- Minimal structural interfaces so TypeScript compiles without @webgpu/types ---- */

export interface WebGpuBufferLike {
  destroy?: () => void;
}

export interface WebGpuDeviceLike {
  createShaderModule: (desc: { code: string }) => unknown;
  createBuffer: (desc: { size: number; usage: number }) => WebGpuBufferLike;
  createRenderPipeline?: (desc: unknown) => unknown;
  queue: {
    writeBuffer: (buffer: WebGpuBufferLike, offset: number, data: ArrayBufferView | ArrayBuffer) => void;
    submit: (cmds: unknown[]) => void;
  };
  createCommandEncoder?: () => {
    beginRenderPass: (desc: unknown) => {
      setPipeline: (p: unknown) => void;
      draw: (count: number) => void;
      end: () => void;
    };
    finish: () => unknown;
  };
}

export interface WebGpuAdapterLike {
  requestDevice: () => Promise<WebGpuDeviceLike | null>;
}

export interface WebGpuNavigatorLike {
  requestAdapter: () => Promise<WebGpuAdapterLike | null>;
  getPreferredCanvasFormat?: () => string;
}

const DEFAULT_RESOLUTION_STEPS = [1.0, 0.75, 0.5, 0.25] as const;

const FULLSCREEN_VERT_GLSL = `#version 300 es
precision highp float;
out vec2 v_uv;
void main() {
  vec2 pos = vec2((gl_VertexID << 1) & 2, gl_VertexID & 2);
  v_uv = pos;
  gl_Position = vec4(pos * 2.0 - 1.0, 0.0, 1.0);
}
`;

const DEFAULT_FALLBACK_GLSL = `#version 300 es
precision highp float;
in vec2 v_uv;
out vec4 fragColor;
layout(std140) uniform Globals {
  float u_time;
  float u_param0;
  vec2 u_resolution;
};
void main() {
  vec2 p = (v_uv * 2.0 - 1.0) * 3.0;
  float v = sin(p.x * (1.0 + u_param0) + u_time) * cos(p.y - u_time * 0.5);
  float c = smoothstep(-0.08, 0.08, fract(v * 3.0) - 0.5);
  vec3 col = mix(vec3(0.10, 0.28, 0.34), vec3(0.95, 0.78, 0.38), v * 0.5 + 0.5);
  fragColor = vec4(mix(col, vec3(0.98, 0.96, 0.90), c * 0.25), 1.0);
}
`;

/**
 * Packs scalar/vector uniform values into a byte-exact `ArrayBuffer` adhering to
 * naga std140 UBO byte offsets (`UniformBlockLayout`).
 */
export function packUniformBlock(
  block: UniformBlockLayout,
  values: Readonly<Record<string, number | readonly number[]>>,
): ArrayBuffer {
  // std140 UBO sizes are 16-byte aligned.
  const alignedSize = Math.max(16, Math.ceil(block.byteSize / 16) * 16);
  const buf = new ArrayBuffer(alignedSize);
  const view = new DataView(buf);

  for (const field of block.fields) {
    const raw = values[field.name];
    if (raw === undefined) continue;
    const offset = field.offset;
    if (offset < 0 || offset + 4 > alignedSize) continue;

    if (field.type === 'i32' && typeof raw === 'number') {
      view.setInt32(offset, Math.trunc(raw), true);
    } else if (field.type === 'u32' && typeof raw === 'number') {
      view.setUint32(offset, Math.max(0, Math.trunc(raw)), true);
    } else if (field.type === 'f32' && typeof raw === 'number') {
      view.setFloat32(offset, Number.isFinite(raw) ? raw : 0, true);
    } else {
      const lanes = typeof raw === 'number' ? [raw] : raw;
      const maxLanes =
        field.type === 'vec2' ? 2 : field.type === 'vec3' ? 3 : field.type === 'vec4' ? 4 : 1;
      for (let i = 0; i < maxLanes; i++) {
        const byteAt = offset + i * 4;
        if (byteAt + 4 > alignedSize) break;
        const val = lanes[i] ?? 0;
        view.setFloat32(byteAt, Number.isFinite(val) ? val : 0, true);
      }
    }
  }

  return buf;
}

/**
 * Blank-frame readback watchdog: inspects an RGBA buffer and flags transparent,
 * all-black, or completely uniform flat frames so broken GPU shaders fall back cleanly.
 */
export function detectBlankRgba(
  rgba: Uint8ClampedArray | Uint8Array,
  width: number,
  height: number,
): BlankCheckResult {
  const pixelCount = Math.floor(Math.min(rgba.length / 4, width * height));
  if (pixelCount <= 0) {
    return { blank: true, reason: 'empty', variance: 0, nonZeroAlpha: 0 };
  }

  // Stride sampling keeps readback watchdog O(1) even on high-DPI Retina canvases.
  const stride = Math.max(1, Math.floor(pixelCount / 1024));
  let sampled = 0;
  let nonZeroAlpha = 0;
  let nonZeroRgb = 0;
  let sumLum = 0;
  let sumLumSq = 0;

  for (let p = 0; p < pixelCount; p += stride) {
    const idx = p * 4;
    const r = rgba[idx];
    const g = rgba[idx + 1];
    const b = rgba[idx + 2];
    const a = rgba[idx + 3];
    sampled += 1;
    if (a > 0) nonZeroAlpha += 1;
    if (r > 0 || g > 0 || b > 0) nonZeroRgb += 1;
    const lum = 0.2126 * r + 0.7152 * g + 0.0722 * b;
    sumLum += lum;
    sumLumSq += lum * lum;
  }

  if (nonZeroAlpha === 0) {
    return { blank: true, reason: 'all_transparent', variance: 0, nonZeroAlpha: 0 };
  }
  if (nonZeroRgb === 0) {
    return { blank: true, reason: 'all_black', variance: 0, nonZeroAlpha };
  }
  const mean = sumLum / sampled;
  const variance = Math.max(0, sumLumSq / sampled - mean * mean);
  if (variance < 0.25 && sampled >= 16) {
    return { blank: true, reason: 'uniform_flat', variance, nonZeroAlpha };
  }
  return { blank: false, reason: 'ok', variance, nonZeroAlpha };
}

/**
 * Rolling frame-time watchdog that steps resolution scale down first, then requests
 * a clean backend fallback if frames remain over budget.
 */
export class FrameTimeWatchdog {
  private readonly _budgetMs: number;
  private _stepIndex = 0;
  private _emaMs = 0;
  private _slowStreak = 0;
  private _fastStreak = 0;

  constructor(budgetMs = 24) {
    this._budgetMs = Math.max(4, budgetMs);
  }

  get resolutionScale(): number {
    return DEFAULT_RESOLUTION_STEPS[this._stepIndex];
  }

  get emaMs(): number {
    return this._emaMs;
  }

  record(frameMs: number): FrameBudgetStatus {
    const ms = Number.isFinite(frameMs) && frameMs >= 0 ? frameMs : 0;
    this._emaMs = this._emaMs === 0 ? ms : this._emaMs * 0.7 + ms * 0.3;

    let shouldFallback = false;
    if (ms > this._budgetMs) {
      this._slowStreak += 1;
      this._fastStreak = 0;
      if (this._slowStreak >= 3) {
        if (this._stepIndex < DEFAULT_RESOLUTION_STEPS.length - 1) {
          this._stepIndex += 1;
          this._slowStreak = 0;
        } else {
          shouldFallback = true;
        }
      }
    } else {
      this._slowStreak = 0;
      if (ms < this._budgetMs * 0.5) {
        this._fastStreak += 1;
        if (this._fastStreak >= 12 && this._stepIndex > 0) {
          this._stepIndex -= 1;
          this._fastStreak = 0;
        }
      } else {
        this._fastStreak = 0;
      }
    }

    return {
      resolutionScale: this.resolutionScale,
      shouldFallback,
      emaMs: this._emaMs,
      slowStreak: this._slowStreak,
    };
  }

  reset(): void {
    this._stepIndex = 0;
    this._emaMs = 0;
    this._slowStreak = 0;
    this._fastStreak = 0;
  }
}

function compileFieldFormula(expr: string | undefined, paramNames: readonly string[]): Compiled {
  const source = expr?.trim() || 'sin(x + t) * cos(y - 0.5 * t)';
  const inferred = expressionVariables(source);
  const allowed = Array.from(new Set(['y', 't', 'u_time', ...paramNames, ...inferred]));
  try {
    return compileExpression(source, allowed);
  } catch {
    return compileExpression('sin(x + t) * cos(y)', ['y', 't']);
  }
}

/**
 * Deterministic 2D scalar-field contour evaluator (produces perceptually smooth
 * terrain palette + crisp iso-contour lines, works even without a GPU).
 */
export function renderScalarFieldRgba(
  compiled: Compiled,
  width: number,
  height: number,
  tSec: number,
  params: Readonly<Record<string, number>>,
  domain: { minX: number; maxX: number; minY: number; maxY: number } = {
    minX: -3,
    maxX: 3,
    minY: -3,
    maxY: 3,
  },
): Uint8ClampedArray {
  const w = Math.max(1, Math.floor(width));
  const h = Math.max(1, Math.floor(height));
  const out = new Uint8ClampedArray(w * h * 4);
  const scope: Record<string, number> = { ...params, t: tSec, u_time: tSec, x: 0, y: 0 };

  // First pass: evaluate scalar grid so contours and normalization are crisp.
  const grid = new Float32Array(w * h);
  let minVal = Infinity;
  let maxVal = -Infinity;
  const spanX = domain.maxX - domain.minX || 1;
  const spanY = domain.maxY - domain.minY || 1;

  for (let py = 0; py < h; py++) {
    const wy = domain.maxY - ((py + 0.5) / h) * spanY;
    scope.y = wy;
    for (let px = 0; px < w; px++) {
      const wx = domain.minX + ((px + 0.5) / w) * spanX;
      scope.x = wx;
      const raw = compiled(scope);
      const val = Number.isFinite(raw) ? raw : 0;
      grid[py * w + px] = val;
      if (val < minVal) minVal = val;
      if (val > maxVal) maxVal = val;
    }
  }

  const range = maxVal - minVal;
  const invRange = range > 1e-6 ? 1 / range : 0;
  const contourLevels = 7;

  for (let py = 0; py < h; py++) {
    const pyUp = py > 0 ? py - 1 : py;
    const pyDn = py + 1 < h ? py + 1 : py;
    for (let px = 0; px < w; px++) {
      const i = py * w + px;
      const v = grid[i];
      // Normalize to [0, 1]; if field is constant, fall back cleanly to mid-tone.
      const norm = invRange > 0 ? (v - minVal) * invRange : 0.5;
      // Gradient-normalized screen-space anti-aliased iso-contours (continuous ribbons, zero speckle!).
      let contourAlpha = 0;
      if (invRange > 0) {
        const pxL = px > 0 ? px - 1 : px;
        const pxR = px + 1 < w ? px + 1 : px;
        const ddx = (grid[py * w + pxR] - grid[py * w + pxL]) * invRange * contourLevels * 0.5;
        const ddy = (grid[pyDn * w + px] - grid[pyUp * w + px]) * invRange * contourLevels * 0.5;
        const gradPx = Math.hypot(ddx, ddy);
        if (gradPx > 1e-4) {
          const scaled = norm * contourLevels;
          const distLevels = Math.abs(scaled - Math.round(scaled));
          const distPx = distLevels / gradPx;
          // Smooth ~1.1px ribbon with soft feathering
          const edge = Math.max(0, 1 - distPx / 1.15);
          contourAlpha = edge * edge * (3 - 2 * edge) * 0.34;
        }
      }

      // Scientific perceptually smooth palette (deep slate-blue -> teal -> sage -> warm amber).
      const r = Math.round(24 + norm * 212);
      const g = Math.round(58 + Math.sin(norm * Math.PI * 0.85) * 145);
      const b = Math.round(78 + (1 - norm) * 90);
      const off = i * 4;
      if (contourAlpha > 0) {
        const keep = 1 - contourAlpha;
        out[off] = Math.min(255, Math.round(r * keep + 248 * contourAlpha));
        out[off + 1] = Math.min(255, Math.round(g * keep + 245 * contourAlpha));
        out[off + 2] = Math.min(255, Math.round(b * keep + 236 * contourAlpha));
      } else {
        out[off] = r;
        out[off + 1] = g;
        out[off + 2] = b;
      }
      out[off + 3] = 255;
    }
  }
  return out;
}

/**
 * Unified Field Shader Renderer: WebGPU primary -> WebGL2 (naga std140 UBO) -> Canvas2D contour.
 */
export class FieldShaderRenderer {
  private readonly _canvas: HTMLCanvasElement;
  private readonly _spec: FieldShaderSpec;
  private readonly _opts: FieldRendererOptions;
  private readonly _params: Record<string, number>;
  private readonly _handleBindings = new Map<string, string>();
  private readonly _watchdog: FrameTimeWatchdog;
  private readonly _nowMs: () => number;
  private readonly _blankThreshold: number;
  private _compiled: Compiled;
  private _backend: ShaderBackend = 'canvas2d';
  private _initialized = false;
  private _consecutiveBlanks = 0;

  // WebGPU runtime handles
  private _gpuDevice: WebGpuDeviceLike | null = null;
  private _gpuUniformBuffer: WebGpuBufferLike | null = null;
  private _gpuPipeline: unknown = null;
  private _gpuCtx: {
    configure?: (cfg: unknown) => void;
    getCurrentTexture?: () => { createView: () => unknown };
  } | null = null;

  // WebGL2 runtime handles
  private _gl: WebGL2RenderingContext | null = null;
  private _glProgram: WebGLProgram | null = null;
  private _glUbo: WebGLBuffer | null = null;

  // 2D canvas handle + offscreen scaling scratch buffer (prevents partial top-left stamps when watchdog scales resolution)
  private _ctx2d: CanvasRenderingContext2D | null = null;
  private _scratchCanvas: HTMLCanvasElement | null = null;
  private _scratchCtx: CanvasRenderingContext2D | null = null;

  // Latest packed uniform buffer snapshot (useful for inspection & GPU upload)
  private _lastUniformBytes: ArrayBuffer | null = null;

  constructor(
    canvas: HTMLCanvasElement,
    spec: FieldShaderSpec,
    opts: FieldRendererOptions = {},
  ) {
    this._canvas = canvas;
    this._spec = spec;
    this._opts = opts;
    this._params = { ...(spec.params ?? {}) };
    this._watchdog = new FrameTimeWatchdog(opts.frameBudgetMs ?? 24);
    this._nowMs = opts.nowMs ?? (() => (typeof performance !== 'undefined' ? performance.now() : Date.now()));
    this._blankThreshold = Math.max(1, opts.blankFrameThreshold ?? 2);
    this._compiled = compileFieldFormula(spec.expr, Object.keys(this._params));
  }

  get id(): string {
    return this._spec.id;
  }

  get backend(): ShaderBackend {
    return this._backend;
  }

  get resolutionScale(): number {
    return this._watchdog.resolutionScale;
  }

  get lastUniformBytes(): ArrayBuffer | null {
    return this._lastUniformBytes;
  }

  get params(): Readonly<Record<string, number>> {
    return { ...this._params };
  }

  /**
   * Detects the strongest supported backend in order: WebGPU -> WebGL2 -> Canvas2D.
   *
   * Pure scalar-formula fields (`expr` without explicit `wgsl`/`glsl`/`uniformBlocks`)
   * route directly to the exact `canvas2d` contour evaluator so the learner sees their
   * real formula evaluated faithfully rather than a generic GPU fallback shader.
   */
  async init(): Promise<ShaderBackend> {
    if (this._initialized) return this._backend;
    this._initialized = true;

    const preferred = this._opts.preferredBackend;
    const hasGpuShader = Boolean(
      this._spec.wgsl || this._spec.glsl || (this._spec.uniformBlocks && this._spec.uniformBlocks.length > 0),
    );
    const secure =
      this._opts.isSecureContext ??
      (typeof globalThis !== 'undefined' && 'isSecureContext' in globalThis
        ? Boolean((globalThis as { isSecureContext?: boolean }).isSecureContext)
        : false);

    if (!preferred && !hasGpuShader && this._spec.expr) {
      this._initCanvas2d();
      this._backend = 'canvas2d';
      return this._backend;
    }

    if ((!preferred || preferred === 'webgpu') && secure && (hasGpuShader || preferred === 'webgpu')) {
      const ok = await this._tryInitWebGpu();
      if (ok) {
        this._backend = 'webgpu';
        return this._backend;
      }
    }

    if ((!preferred || preferred === 'webgpu' || preferred === 'webgl2') && (hasGpuShader || preferred === 'webgl2')) {
      if (this._tryInitWebGl2()) {
        this._backend = 'webgl2';
        return this._backend;
      }
    }

    this._initCanvas2d();
    this._backend = 'canvas2d';
    return this._backend;
  }

  /** Updates a live uniform / formula parameter (e.g. driven by a sheet handle). */
  setParam(name: string, value: number): void {
    if (!Number.isFinite(value)) return;
    const isNew = !(name in this._params);
    this._params[name] = value;
    if (isNew) {
      this._compiled = compileFieldFormula(this._spec.expr, Object.keys(this._params));
    }
  }

  setParams(next: Readonly<Record<string, number>>): void {
    let added = false;
    for (const [k, v] of Object.entries(next)) {
      if (!Number.isFinite(v)) continue;
      if (!(k in this._params)) added = true;
      this._params[k] = v;
    }
    if (added) {
      this._compiled = compileFieldFormula(this._spec.expr, Object.keys(this._params));
    }
  }

  /** Binds a Living Sheet handle ID to a shader uniform name. */
  bindHandle(handleId: string, uniformName: string): void {
    this._handleBindings.set(handleId, uniformName);
  }

  /** Applies an incoming handle change if bound to this field renderer. */
  onHandleChange(handleId: string, value: number): boolean {
    const uniformName = this._handleBindings.get(handleId) ?? (handleId in this._params ? handleId : undefined);
    if (!uniformName) return false;
    this.setParam(uniformName, value);
    return true;
  }

  /**
   * Renders one frame at master clock time `tSec`, updates std140 uniforms,
   * and executes blank-frame & frame-time watchdogs.
   */
  renderFrame(tSec: number, readbackOverride?: Uint8ClampedArray): ShaderFrameReport {
    const startMs = this._nowMs();
    const scale = this._watchdog.resolutionScale;
    const baseW = Math.max(16, this._canvas.width || 256);
    const baseH = Math.max(16, this._canvas.height || 160);
    const width = Math.max(16, Math.round(baseW * scale));
    const height = Math.max(16, Math.round(baseH * scale));

    const uniformValues: Record<string, number | readonly number[]> = {
      ...this._params,
      t: tSec,
      u_time: tSec,
      u_resolution: [width, height],
    };

    const block = this._spec.uniformBlocks?.[0];
    if (block) {
      this._lastUniformBytes = packUniformBlock(block, uniformValues);
    }

    let rgba: Uint8ClampedArray | undefined = readbackOverride;
    if (this._backend === 'webgpu') {
      this._renderWebGpu(uniformValues);
    } else if (this._backend === 'webgl2') {
      const glRgba = this._renderWebGl2(width, height, uniformValues);
      if (!rgba && glRgba) rgba = glRgba;
    } else {
      rgba = this._renderCanvas2d(width, height, tSec);
    }

    const blankCheck: BlankCheckResult = rgba
      ? detectBlankRgba(rgba, width, height)
      : { blank: false, reason: 'ok', variance: 1, nonZeroAlpha: width * height };

    if (blankCheck.blank) {
      this._consecutiveBlanks += 1;
      if (this._consecutiveBlanks >= this._blankThreshold) {
        this._downgradeBackend(`blank_frame:${blankCheck.reason}`);
      }
    } else {
      this._consecutiveBlanks = 0;
    }

    const frameMs = Math.max(0, this._nowMs() - startMs);
    const budget = this._watchdog.record(frameMs);
    if (budget.shouldFallback) {
      this._downgradeBackend(`frame_budget_exceeded:${budget.emaMs.toFixed(1)}ms`);
    }

    return {
      backend: this._backend,
      width,
      height,
      resolutionScale: this._watchdog.resolutionScale,
      frameMs,
      blankCheck,
      rgba,
    };
  }

  destroy(): void {
    this._gpuUniformBuffer?.destroy?.();
    this._gpuUniformBuffer = null;
    this._gpuDevice = null;
    if (this._gl) {
      if (this._glUbo) this._gl.deleteBuffer(this._glUbo);
      if (this._glProgram) this._gl.deleteProgram(this._glProgram);
    }
    this._gl = null;
    this._glUbo = null;
    this._glProgram = null;
    this._ctx2d = null;
    this._scratchCanvas = null;
    this._scratchCtx = null;
  }

  private _downgradeBackend(reason: string): void {
    const prev = this._backend;
    this._consecutiveBlanks = 0;
    this._watchdog.reset();
    if (prev === 'webgpu') {
      if (this._tryInitWebGl2()) {
        this._backend = 'webgl2';
      } else {
        this._initCanvas2d();
        this._backend = 'canvas2d';
      }
    } else if (prev === 'webgl2') {
      this._initCanvas2d();
      this._backend = 'canvas2d';
    } else {
      return;
    }
    this._opts.onFallback?.({ from: prev, to: this._backend, reason });
  }

  private async _tryInitWebGpu(): Promise<boolean> {
    const gpu: WebGpuNavigatorLike | null | undefined =
      this._opts.gpu !== undefined
        ? this._opts.gpu
        : typeof navigator !== 'undefined'
          ? ((navigator as unknown as { gpu?: WebGpuNavigatorLike }).gpu ?? null)
          : null;
    if (!gpu || typeof gpu.requestAdapter !== 'function') return false;
    try {
      const adapter = await gpu.requestAdapter();
      if (!adapter) return false;
      const device = await adapter.requestDevice();
      if (!device) return false;
      const ctx = this._canvas.getContext?.('webgpu' as unknown as '2d') as unknown as {
        configure?: (cfg: unknown) => void;
        getCurrentTexture?: () => { createView: () => unknown };
      } | null;
      const wgsl =
        this._spec.wgsl ??
        `struct VsOut { @builtin(position) pos: vec4<f32>, @location(0) uv: vec2<f32> };
@vertex fn vs(@builtin(vertex_index) i: u32) -> VsOut {
  var pts = array<vec2<f32>, 3>(vec2<f32>(-1.0, -1.0), vec2<f32>(3.0, -1.0), vec2<f32>(-1.0, 3.0));
  var out: VsOut;
  let p = pts[i];
  out.pos = vec4<f32>(p, 0.0, 1.0);
  out.uv = p * 0.5 + vec2<f32>(0.5, 0.5);
  return out;
}
@fragment fn fs(in: VsOut) -> @location(0) vec4<f32> {
  let p = (in.uv * 2.0 - vec2<f32>(1.0, 1.0)) * 3.0;
  let v = sin(p.x * 2.0) * cos(p.y * 2.0) * 0.5 + 0.5;
  let col = mix(vec3<f32>(0.10, 0.30, 0.42), vec3<f32>(0.95, 0.78, 0.38), v);
  return vec4<f32>(col, 1.0);
}`;
      const module = device.createShaderModule({ code: wgsl });
      const blockSize = Math.max(16, this._spec.uniformBlocks?.[0]?.byteSize ?? 64);
      const uniformBuffer = device.createBuffer({
        size: Math.ceil(blockSize / 16) * 16,
        usage: 0x40 | 0x08, // UNIFORM | COPY_DST
      });
      if (ctx?.configure) {
        const format = gpu.getPreferredCanvasFormat?.() ?? 'bgra8unorm';
        ctx.configure({ device, format, alphaMode: 'premultiplied' });
      }
      if (device.createRenderPipeline) {
        this._gpuPipeline = device.createRenderPipeline({
          layout: 'auto',
          vertex: { module, entryPoint: 'vs' },
          fragment: { module, entryPoint: 'fs', targets: [{ format: gpu.getPreferredCanvasFormat?.() ?? 'bgra8unorm' }] },
        });
      }
      this._gpuDevice = device;
      this._gpuUniformBuffer = uniformBuffer;
      this._gpuCtx = ctx;
      return true;
    } catch {
      return false;
    }
  }

  private _tryInitWebGl2(): boolean {
    try {
      const gl = this._canvas.getContext?.('webgl2') as WebGL2RenderingContext | null;
      if (!gl || typeof gl.createShader !== 'function') return false;
      const vert = gl.createShader(gl.VERTEX_SHADER);
      const frag = gl.createShader(gl.FRAGMENT_SHADER);
      if (!vert || !frag) return false;

      gl.shaderSource(vert, FULLSCREEN_VERT_GLSL);
      gl.compileShader(vert);
      if (!gl.getShaderParameter(vert, gl.COMPILE_STATUS)) return false;

      const fragSource = this._spec.glsl?.trim() || DEFAULT_FALLBACK_GLSL;
      gl.shaderSource(frag, fragSource);
      gl.compileShader(frag);
      if (!gl.getShaderParameter(frag, gl.COMPILE_STATUS)) return false;

      const program = gl.createProgram();
      if (!program) return false;
      gl.attachShader(program, vert);
      gl.attachShader(program, frag);
      gl.linkProgram(program);
      if (!gl.getProgramParameter(program, gl.LINK_STATUS)) return false;

      const ubo = gl.createBuffer();
      const block = this._spec.uniformBlocks?.[0];
      if (ubo && block && typeof gl.getUniformBlockIndex === 'function') {
        const blockIdx = gl.getUniformBlockIndex(program, block.name);
        if (blockIdx !== 0xffffffff && blockIdx >= 0) {
          gl.uniformBlockBinding(program, blockIdx, block.binding);
        }
        gl.bindBufferBase(gl.UNIFORM_BUFFER, block.binding, ubo);
      }

      this._gl = gl;
      this._glProgram = program;
      this._glUbo = ubo;
      return true;
    } catch {
      return false;
    }
  }

  private _initCanvas2d(): void {
    try {
      this._ctx2d = this._canvas.getContext?.('2d') ?? null;
    } catch {
      this._ctx2d = null;
    this._scratchCanvas = null;
    this._scratchCtx = null;
    }
  }

  private _renderWebGpu(values: Record<string, number | readonly number[]>): void {
    if (!this._gpuDevice || !this._gpuUniformBuffer) return;
    const bytes =
      this._lastUniformBytes ??
      packUniformBlock(
        {
          name: 'Globals',
          binding: 0,
          byteSize: 16,
          fields: [{ name: 'u_time', offset: 0, size: 4, type: 'f32' }],
        },
        values,
      );
    this._gpuDevice.queue.writeBuffer(this._gpuUniformBuffer, 0, bytes);
    if (this._gpuDevice.createCommandEncoder && this._gpuCtx?.getCurrentTexture && this._gpuPipeline) {
      const encoder = this._gpuDevice.createCommandEncoder();
      const view = this._gpuCtx.getCurrentTexture().createView();
      const pass = encoder.beginRenderPass({
        colorAttachments: [
          {
            view,
            clearValue: { r: 0.08, g: 0.14, b: 0.12, a: 1 },
            loadOp: 'clear',
            storeOp: 'store',
          },
        ],
      });
      pass.setPipeline(this._gpuPipeline);
      pass.draw(3);
      pass.end();
      this._gpuDevice.queue.submit([encoder.finish()]);
    }
  }

  private _renderWebGl2(
    width: number,
    height: number,
    values: Record<string, number | readonly number[]>,
  ): Uint8ClampedArray | undefined {
    const gl = this._gl;
    if (!gl || !this._glProgram) return undefined;
    gl.viewport(0, 0, width, height);
    gl.useProgram(this._glProgram);

    const block = this._spec.uniformBlocks?.[0];
    if (this._glUbo && block) {
      const bytes = this._lastUniformBytes ?? packUniformBlock(block, values);
      gl.bindBuffer(gl.UNIFORM_BUFFER, this._glUbo);
      gl.bufferData(gl.UNIFORM_BUFFER, bytes, gl.DYNAMIC_DRAW);
      gl.bindBufferBase(gl.UNIFORM_BUFFER, block.binding, this._glUbo);
    }

    gl.drawArrays(gl.TRIANGLES, 0, 3);

    if (typeof gl.readPixels === 'function') {
      const px = new Uint8Array(width * height * 4);
      try {
        gl.readPixels(0, 0, width, height, gl.RGBA, gl.UNSIGNED_BYTE, px);
        return new Uint8ClampedArray(px.buffer);
      } catch {
        return undefined;
      }
    }
    return undefined;
  }

  private _renderCanvas2d(width: number, height: number, tSec: number): Uint8ClampedArray {
    const rgba = renderScalarFieldRgba(
      this._compiled,
      width,
      height,
      tSec,
      this._params,
      this._spec.domain,
    );
    if (this._ctx2d && typeof this._ctx2d.createImageData === 'function') {
      try {
        const destW = this._canvas.width || width;
        const destH = this._canvas.height || height;
        if ((width !== destW || height !== destH) && typeof document !== 'undefined') {
          if (!this._scratchCanvas) {
            this._scratchCanvas = document.createElement('canvas');
            this._scratchCtx = this._scratchCanvas.getContext('2d');
          }
          if (this._scratchCanvas && this._scratchCtx) {
            if (this._scratchCanvas.width !== width || this._scratchCanvas.height !== height) {
              this._scratchCanvas.width = width;
              this._scratchCanvas.height = height;
            }
            const img = this._scratchCtx.createImageData(width, height);
            img.data.set(rgba);
            this._scratchCtx.putImageData(img, 0, 0);
            this._ctx2d.imageSmoothingEnabled = true;
            this._ctx2d.drawImage(this._scratchCanvas, 0, 0, destW, destH);
            return rgba;
          }
        }
        const img = this._ctx2d.createImageData(width, height);
        img.data.set(rgba);
        this._ctx2d.putImageData(img, 0, 0);
      } catch {
        // Headless/jsdom mock canvas without full ImageData support still receives deterministic rgba.
      }
    }
    return rgba;
  }
}
