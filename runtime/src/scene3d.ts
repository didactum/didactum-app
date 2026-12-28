/**
 * The 3D viewport for `<didactum-scene3d>` and Stage `didactum-scene3d` embeds: turn it, cut it
 * open, pull it apart, go and look at one part. Draws any `MeshScene3D` (see
 * `crates/render/src/geom3d/scene.rs`) with the shaders the scene carries, and as a flat
 * projection where WebGL2 or the shaders are missing.
 */

import { pageLocale, type Locale } from './i18n.js';

export type Vec3 = [number, number, number];

export interface KinematicTrack {
  period: number;
  /** `[x, y, z, qx, qy, qz, qw]` at even steps through one cycle, both ends included. */
  frames: number[][];
}

export interface ScenePart3D {
  id: string;
  label?: string;
  color?: string;
  positions: number[];
  normals: number[];
  ao?: number[] | null;
  indices: number[];
  explode_dir?: Vec3;
  cutaway_group?: boolean;
  kinematic?: KinematicTrack | null;
}

export interface Callout3D {
  part_id: string;
  label: string;
  note?: string | null;
  anchor: Vec3;
  camera_eye: Vec3;
  camera_target: Vec3;
  cutaway?: number;
}

export interface MeshScene3D {
  version?: number;
  title?: string | null;
  shader?: string;
  vertex_glsl?: string;
  fragment_glsl?: string;
  parts: ScenePart3D[];
  callouts?: Callout3D[];
  slice_plane?: { normal: Vec3; offset: number; open?: number } | null;
  metrics?: { volume: number; surface_area: number; units?: string } | null;
  camera?: { eye: Vec3; target: Vec3; fov?: number };
}

export interface Scene3DInteractEvent {
  kind: 'orbit' | 'explode' | 'spin' | 'slider' | 'click';
  id: string;
  angle?: number;
  explode?: number;
  spinning?: boolean;
  value?: number;
  target?: string;
}

export interface Scene3DMountOptions {
  reducedMotion?: boolean;
  onInteract?: (ev: Scene3DInteractEvent) => void;
}

/** What is on screen, or with `goal` where it is heading. */
export interface Scene3DState {
  yaw: number;
  pitch: number;
  distance: number;
  target: Vec3;
  cut: number;
  explode: number;
  focus: string | null;
  playing: boolean;
  phase: number;
}

export interface Scene3DController {
  update: (spec: MeshScene3D) => void;
  destroy: () => void;
  refresh: () => void;
  state: (goal?: boolean) => Scene3DState;
  setCut: (open: number) => void;
  setExplode: (amount: number) => void;
  focusPart: (id: string | null) => void;
  reset: () => void;
  setSpinning: (on: boolean) => void;
  isSpinning: () => boolean;
}

/** How open the cut is when the plane has arrived and the cut parts begin to fade. */
export const CUT_OPEN = 0.75;
/** The uniform block, in floats; mirrors `shader3d::Uniform`. */
export const UNIFORM = {
  viewProj: 0, model: 16, clipPlane: 32, eye: 36, color: 40, ink: 44, paper: 48, flags: 52, floats: 56,
} as const;

const WORDS = 'cut explode join play pause step parts hint volume area'.split(' ');
const TEXT: Record<Locale, string> = {
  en: 'Cut|Take apart|Put together|Play|Pause|Step|Parts|3D model. Drag to turn, scroll to zoom, R to reset.|Volume|Surface',
  es: 'Corte|Separar|Unir|Reproducir|Pausar|Paso|Piezas|Modelo 3D. Arrastra para girar, desplaza para acercar, R para restablecer.|Volumen|Superficie',
  'zh-Hans': '剖切|拆开|合上|播放|暂停|下一步|部件|三维模型。拖动旋转，滚动缩放，按 R 复位。|体积|表面积',
  hi: 'काट|अलग करें|जोड़ें|चलाएँ|रोकें|चरण|हिस्से|3D मॉडल। घुमाने के लिए खींचें, ज़ूम के लिए स्क्रॉल करें, रीसेट के लिए R।|आयतन|सतह',
  ar: 'قطع|تفكيك|تجميع|تشغيل|إيقاف مؤقت|خطوة|الأجزاء|نموذج ثلاثي الأبعاد. اسحب للتدوير، ومرّر للتكبير، واضغط R لإعادة الضبط.|الحجم|المساحة',
  fr: 'Coupe|Séparer|Assembler|Lire|Pause|Étape|Pièces|Modèle 3D. Glissez pour tourner, défilez pour zoomer, R pour réinitialiser.|Volume|Surface',
  pt: 'Corte|Separar|Juntar|Reproduzir|Pausar|Passo|Peças|Modelo 3D. Arraste para girar, role para ampliar, R para redefinir.|Volume|Superfície',
  de: 'Schnitt|Zerlegen|Zusammensetzen|Abspielen|Pause|Schritt|Teile|3D-Modell. Ziehen zum Drehen, Scrollen zum Zoomen, R setzt zurück.|Volumen|Oberfläche',
  ja: '断面|分解|組み立て|再生|一時停止|ステップ|部品|3Dモデル。ドラッグで回転、スクロールで拡大、Rでリセット。|体積|表面積',
  ko: '단면|분해|조립|재생|일시정지|단계|부품|3D 모델. 끌어서 돌리고, 스크롤로 확대하고, R로 초기화합니다.|부피|겉넓이',
  ru: 'Разрез|Разобрать|Собрать|Играть|Пауза|Шаг|Детали|3D-модель. Тяните, чтобы повернуть, прокрутите для масштаба, R — сброс.|Объём|Поверхность',
  id: 'Potong|Urai|Rakit|Putar|Jeda|Langkah|Bagian|Model 3D. Seret untuk memutar, gulir untuk zoom, R untuk atur ulang.|Volume|Permukaan',
};

function words(): Record<string, string> {
  const row = (TEXT[pageLocale()] ?? TEXT.en).split('|');
  return Object.fromEntries(WORDS.map((w, i) => [w, row[i]!]));
}

/* ---- Vectors and matrices (column-major) ---- */

const clamp = (v: number, lo: number, hi: number) => Math.max(lo, Math.min(hi, v));
const lerp = (a: number, b: number, t: number) => a + (b - a) * t;
const add = (a: Vec3, b: Vec3, k = 1): Vec3 => [a[0] + b[0] * k, a[1] + b[1] * k, a[2] + b[2] * k];
const dot = (a: Vec3, b: Vec3) => a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
const cross = (a: Vec3, b: Vec3): Vec3 => [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]];
const unit = (a: Vec3): Vec3 => {
  const n = Math.hypot(...a) || 1;
  return [a[0] / n, a[1] / n, a[2] / n];
};

function apply(m: ArrayLike<number>, p: Vec3): Vec3 {
  const row = (i: number) => m[i]! * p[0] + m[i + 4]! * p[1] + m[i + 8]! * p[2] + m[i + 12]!;
  return [row(0), row(1), row(2)];
}

function multiply(a: ArrayLike<number>, b: ArrayLike<number>): Float32Array {
  const out = new Float32Array(16);
  for (let c = 0; c < 4; c++) {
    for (let r = 0; r < 4; r++) {
      for (let k = 0; k < 4; k++) out[c * 4 + r]! += a[k * 4 + r]! * b[c * 4 + k]!;
    }
  }
  return out;
}

function eyeAt(target: Vec3, yaw: number, pitch: number, distance: number): Vec3 {
  const flat = Math.cos(pitch) * distance;
  return add(target, [Math.sin(yaw) * flat, Math.sin(pitch) * distance, Math.cos(yaw) * flat]);
}

function orbitOf(eye: Vec3, target: Vec3): { yaw: number; pitch: number; distance: number } {
  const d = add(eye, target, -1);
  const distance = Math.hypot(...d) || 1;
  return { yaw: Math.atan2(d[0], d[2]), pitch: clamp(Math.asin(d[1] / distance), -1.5, 1.5), distance };
}

function viewMatrix(eye: Vec3, target: Vec3): number[] {
  const z = unit(add(eye, target, -1));
  const x = unit(cross([0, 1, 0], z));
  const y = cross(z, x);
  return [x[0], y[0], z[0], 0, x[1], y[1], z[1], 0, x[2], y[2], z[2], 0, -dot(x, eye), -dot(y, eye), -dot(z, eye), 1];
}

/** Where a part's own motion has it at `phase` cycles, moved along by `shift`. */
export function poseMatrix(track: KinematicTrack | null | undefined, phase: number, shift: Vec3): Float32Array {
  const frames = track?.frames;
  let f = [0, 0, 0, 0, 0, 0, 1];
  if (frames?.length) {
    const at = (((phase % 1) + 1) % 1) * (frames.length - 1);
    const a = frames[Math.floor(at)]!;
    const b = frames[Math.min(Math.floor(at) + 1, frames.length - 1)]!;
    // A quaternion and its opposite are one turn; go the short way between them.
    const sign = a[3]! * b[3]! + a[4]! * b[4]! + a[5]! * b[5]! + a[6]! * b[6]! < 0 ? -1 : 1;
    f = a.map((v, i) => lerp(v, i < 3 ? b[i]! : b[i]! * sign, at % 1));
  }
  const n = Math.hypot(f[3]!, f[4]!, f[5]!, f[6]!) || 1;
  const [x, y, z, w] = [f[3]! / n, f[4]! / n, f[5]! / n, f[6]! / n];
  return new Float32Array([
    1 - 2 * (y * y + z * z), 2 * (x * y + z * w), 2 * (x * z - y * w), 0,
    2 * (x * y - z * w), 1 - 2 * (x * x + z * z), 2 * (y * z + x * w), 0,
    2 * (x * z + y * w), 2 * (y * z - x * w), 1 - 2 * (x * x + y * y), 0,
    f[0]! + shift[0], f[1]! + shift[1], f[2]! + shift[2], 1,
  ]);
}

/* ---- Reading a scene ---- */

interface Part extends ScenePart3D {
  explode_dir: Vec3;
  rgb: Vec3;
  center: Vec3;
}

interface Scene {
  spec: MeshScene3D;
  parts: Part[];
  callouts: Callout3D[];
  grouped: boolean;
  slice: { normal: Vec3; offset: number; from: number; open: number } | null;
  radius: number;
  /** Where the middle goes and how much larger the whole gets when fully taken apart. */
  spread: { shift: Vec3; grow: number };
  home: { yaw: number; pitch: number; distance: number; target: Vec3 };
  fov: number;
  moves: boolean;
  explodes: boolean;
}

const isVec = (v: unknown): v is Vec3 => Array.isArray(v) && v.length === 3 && v.every(Number.isFinite);

export function parseColor(raw: string | undefined | null, fallback: Vec3): Vec3 {
  const text = (raw ?? '').trim();
  const hex = /^#([0-9a-f]{3}|[0-9a-f]{6})$/i.exec(text)?.[1];
  if (hex) {
    const full = hex.length === 3 ? [...hex].map((c) => c + c).join('') : hex;
    return [0, 2, 4].map((i) => parseInt(full.slice(i, i + 2), 16) / 255) as Vec3;
  }
  const nums = /^rgba?\(([^)]+)\)$/i.exec(text)?.[1]?.split(/[\s,/]+/).map(Number);
  return nums && nums.length >= 3 && nums.slice(0, 3).every(Number.isFinite)
    ? (nums.slice(0, 3).map((v) => v / 255) as Vec3)
    : fallback;
}

function readScene(spec: MeshScene3D): Scene {
  const parts: Part[] = [];
  const box = (): [Vec3, Vec3] => [[Infinity, Infinity, Infinity], [-Infinity, -Infinity, -Infinity]];
  const grow = (b: [Vec3, Vec3], p: Vec3) => {
    for (let k = 0; k < 3; k++) {
      b[0][k] = Math.min(b[0][k]!, p[k]!);
      b[1][k] = Math.max(b[1][k]!, p[k]!);
    }
  };
  const middle = (b: [Vec3, Vec3]): Vec3 => add(b[0], b[1]).map((v) => v / 2) as Vec3;
  const reach = (b: [Vec3, Vec3]) => Math.hypot(...add(b[1], b[0], -1)) / 2;
  const [whole, apart] = [box(), box()];
  for (const p of Array.isArray(spec?.parts) ? spec.parts : []) {
    const count = p?.positions?.length ?? 0;
    const sound =
      count >= 9 && count % 3 === 0 && p.normals?.length === count && p.indices?.length >= 3 &&
      p.positions.every(Number.isFinite) && p.indices.every((i) => i >= 0 && i * 3 < count);
    if (!sound) continue;
    const step = isVec(p.explode_dir) ? p.explode_dir : ([0, 0, 0] as Vec3);
    const own = box();
    for (let i = 0; i < count; i += 3) {
      const at: Vec3 = [p.positions[i]!, p.positions[i + 1]!, p.positions[i + 2]!];
      grow(own, at);
      grow(apart, add(at, step));
    }
    grow(whole, own[0]);
    grow(whole, own[1]);
    parts.push({ ...p, explode_dir: step, rgb: parseColor(p.color, [0.6, 0.65, 0.7]), center: middle(own) });
  }
  const radius = parts.length ? reach(whole) || 1 : 1;
  const center: Vec3 = parts.length ? middle(whole) : [0, 0, 0];
  const grouped = parts.some((p) => p.cutaway_group);
  const plane = spec?.slice_plane;
  let slice: Scene['slice'] = null;
  if (plane && isVec(plane.normal) && parts.length) {
    const normal = unit(plane.normal);
    let from = -Infinity;
    for (const p of parts) {
      if (grouped && !p.cutaway_group) continue;
      for (let i = 0; i < p.positions.length; i += 3) {
        from = Math.max(from, dot(normal, [p.positions[i]!, p.positions[i + 1]!, p.positions[i + 2]!]));
      }
    }
    slice = { normal, offset: Number(plane.offset) || 0, from: from + radius * 0.01, open: clamp(plane.open ?? 1, 0, 1) };
  }
  const cam = spec?.camera;
  const placed = cam && isVec(cam.eye) && isVec(cam.target);
  const target = placed ? cam.target : center;
  return {
    spec,
    parts,
    callouts: (spec?.callouts ?? []).filter(
      (c) => isVec(c?.anchor) && isVec(c.camera_eye) && isVec(c.camera_target) && parts.some((p) => p.id === c.part_id),
    ),
    grouped,
    slice,
    radius,
    spread: parts.length
      ? { shift: add(middle(apart), center, -1), grow: Math.max(1, reach(apart) / radius) }
      : { shift: [0, 0, 0], grow: 1 },
    home: { ...orbitOf(placed ? cam.eye : add(center, [0.5, 0.5, 1], radius * 3.4), target), target },
    fov: ((clamp(cam?.fov ?? 32, 10, 90) || 32) * Math.PI) / 180,
    moves: parts.some((p) => (p.kinematic?.frames?.length ?? 0) > 1),
    explodes: parts.length > 1 && parts.some((p) => Math.hypot(...p.explode_dir) > radius * 0.02),
  };
}

/** The cutting plane's offset and the cut parts' opacity when the cut is this open. */
export function cutAt(slice: { offset: number; from: number }, grouped: boolean, open: number): { offset: number; opacity: number } {
  const arrive = grouped ? CUT_OPEN : 1;
  return {
    offset: lerp(slice.from, slice.offset, clamp(open / arrive, 0, 1)),
    opacity: lerp(1, 0.08, clamp((open - arrive) / (1 - CUT_OPEN), 0, 1)),
  };
}

/* ---- Drawing ---- */

interface Draw {
  part: Part;
  model: Float32Array;
  /** Plane in world space, or null when this part is whole. */
  plane: [number, number, number, number] | null;
  opacity: number;
  focus: boolean;
}

interface Frame {
  draws: Draw[];
  viewProj: Float32Array;
  eye: Vec3;
  ink: Vec3;
  paper: Vec3;
  hatch: number;
  width: number;
  height: number;
}

interface Painter {
  load(parts: Part[]): void;
  draw(frame: Frame): void;
  free(): void;
}

const luminance = (c: Vec3) => dot(c, [0.2126, 0.7152, 0.0722]);

function webglPainter(gl: WebGL2RenderingContext, spec: MeshScene3D): Painter | null {
  const program = gl.createProgram();
  for (const [type, source] of [[gl.VERTEX_SHADER, spec.vertex_glsl], [gl.FRAGMENT_SHADER, spec.fragment_glsl]] as const) {
    const shader = gl.createShader(type);
    if (!program || !shader || !source) return null;
    gl.shaderSource(shader, source);
    gl.compileShader(shader);
    gl.attachShader(program, shader);
    gl.deleteShader(shader);
  }
  gl.linkProgram(program);
  if (!gl.getProgramParameter(program, gl.LINK_STATUS)) {
    console.warn('[scene3d]', gl.getProgramInfoLog(program));
    gl.deleteProgram(program);
    return null;
  }
  // The compiler names each stage's block for itself; both hold the one layout.
  const blocks = Number(gl.getProgramParameter(program, gl.ACTIVE_UNIFORM_BLOCKS));
  for (let i = 0; i < blocks; i++) gl.uniformBlockBinding(program, i, 0);
  const uniforms = gl.createBuffer();
  const data = new Float32Array(UNIFORM.floats);
  gl.bindBuffer(gl.UNIFORM_BUFFER, uniforms);
  gl.bufferData(gl.UNIFORM_BUFFER, data.byteLength, gl.DYNAMIC_DRAW);

  let loaded = new Map<string, { vao: WebGLVertexArrayObject; buffers: WebGLBuffer[]; count: number }>();
  const unload = () => {
    for (const m of loaded.values()) {
      gl.deleteVertexArray(m.vao);
      m.buffers.forEach((b) => gl.deleteBuffer(b));
    }
    loaded = new Map();
  };
  return {
    load(parts) {
      unload();
      for (const p of parts) {
        const vao = gl.createVertexArray()!;
        gl.bindVertexArray(vao);
        const buffers = [p.positions, p.normals, p.ao?.length === p.positions.length / 3 ? p.ao : null].flatMap((values, at) => {
          if (!values) {
            gl.vertexAttrib1f(at, 1);
            return [];
          }
          const buffer = gl.createBuffer()!;
          gl.bindBuffer(gl.ARRAY_BUFFER, buffer);
          gl.bufferData(gl.ARRAY_BUFFER, new Float32Array(values), gl.STATIC_DRAW);
          gl.enableVertexAttribArray(at);
          gl.vertexAttribPointer(at, at === 2 ? 1 : 3, gl.FLOAT, false, 0, 0);
          return [buffer];
        });
        const index = gl.createBuffer()!;
        gl.bindBuffer(gl.ELEMENT_ARRAY_BUFFER, index);
        gl.bufferData(gl.ELEMENT_ARRAY_BUFFER, new Uint32Array(p.indices), gl.STATIC_DRAW);
        loaded.set(p.id, { vao, buffers: [...buffers, index], count: p.indices.length });
      }
      gl.bindVertexArray(null);
    },
    draw(f) {
      gl.viewport(0, 0, f.width, f.height);
      gl.clearColor(0, 0, 0, 0);
      gl.depthMask(true);
      gl.clear(gl.COLOR_BUFFER_BIT | gl.DEPTH_BUFFER_BIT);
      gl.enable(gl.DEPTH_TEST);
      gl.enable(gl.POLYGON_OFFSET_FILL);
      gl.blendFuncSeparate(gl.SRC_ALPHA, gl.ONE_MINUS_SRC_ALPHA, gl.ONE, gl.ONE_MINUS_SRC_ALPHA);
      gl.useProgram(program);
      gl.bindBufferBase(gl.UNIFORM_BUFFER, 0, uniforms);
      data.set(f.viewProj, UNIFORM.viewProj);
      data.set([...f.eye, 1], UNIFORM.eye);
      data.set([...f.ink, 1], UNIFORM.ink);
      data.set([...f.paper, 1], UNIFORM.paper);
      // Faded parts last, over what they reveal.
      for (const d of [...f.draws].sort((a, b) => b.opacity - a.opacity)) {
        const mesh = loaded.get(d.part.id);
        if (!mesh) continue;
        const faded = d.opacity < 1;
        (faded ? gl.enable : gl.disable).call(gl, gl.BLEND);
        (faded ? gl.enable : gl.disable).call(gl, gl.CULL_FACE);
        gl.depthMask(!faded);
        // Where two parts share a surface the inner one wins, and nothing flickers.
        gl.polygonOffset(d.part.cutaway_group ? 1 : 0, d.part.cutaway_group ? 8 : 0);
        data.set(d.model, UNIFORM.model);
        data.set(d.plane ?? [0, 0, 1, 0], UNIFORM.clipPlane);
        data.set([...d.part.rgb, d.opacity], UNIFORM.color);
        data.set([d.plane ? 1 : 0, f.hatch, d.focus ? 1 : 0, luminance(f.paper) < 0.4 ? 1 : 0], UNIFORM.flags);
        gl.bufferSubData(gl.UNIFORM_BUFFER, 0, data);
        gl.bindVertexArray(mesh.vao);
        gl.drawElements(gl.TRIANGLES, mesh.count, gl.UNSIGNED_INT, 0);
      }
      gl.bindVertexArray(null);
    },
    free() {
      unload();
      gl.deleteBuffer(uniforms);
      gl.deleteProgram(program);
      gl.getExtension('WEBGL_lose_context')?.loseContext();
    },
  };
}

/** Flat-shaded triangles, farthest first. */
function flatPainter(ctx: CanvasRenderingContext2D): Painter {
  let parts: Part[] = [];
  return {
    load(next) {
      parts = next;
    },
    draw(f) {
      ctx.clearRect(0, 0, f.width, f.height);
      const faces: { depth: number; at: number[]; fill: string; opacity: number }[] = [];
      const light = unit([0.42, 0.78, 0.46]);
      for (const d of f.draws) {
        if (!parts.includes(d.part)) continue;
        const { positions: v, indices, rgb } = d.part;
        for (let i = 0; i + 2 < indices.length; i += 3) {
          const [a, b, c] = [0, 1, 2].map((k) => {
            const at = indices[i + k]! * 3;
            return apply(d.model, [v[at]!, v[at + 1]!, v[at + 2]!]);
          }) as [Vec3, Vec3, Vec3];
          const mid = add(add(a, b), c).map((x) => x / 3) as Vec3;
          if (d.plane && dot([d.plane[0], d.plane[1], d.plane[2]], mid) > d.plane[3]) continue;
          const n = unit(cross(add(b, a, -1), add(c, a, -1)));
          const front = dot(n, add(f.eye, mid, -1)) > 0;
          // The far wall shows only through a cut.
          if (!front && !d.plane) continue;
          const shade = front ? 0.45 + 0.55 * Math.max(0, dot(n, light)) : 0.8;
          const at = [a, b, c].flatMap((p) => {
            const m = f.viewProj;
            const w = m[3]! * p[0] + m[7]! * p[1] + m[11]! * p[2] + m[15]!;
            const q = apply(m, p);
            // The projection is upside down for the compiled shaders, as canvas rows are.
            return w > 0 ? [((q[0] / w) * 0.5 + 0.5) * f.width, ((q[1] / w) * 0.5 + 0.5) * f.height] : [];
          });
          if (at.length < 6) continue;
          const fill = `rgb(${rgb.map((x) => Math.round(clamp(x * shade, 0, 1) * 255)).join(',')})`;
          faces.push({ depth: Math.hypot(...add(f.eye, mid, -1)), at, fill, opacity: d.opacity });
        }
      }
      faces.sort((a, b) => b.depth - a.depth);
      ctx.lineWidth = 1;
      for (const face of faces) {
        ctx.globalAlpha = face.opacity;
        ctx.fillStyle = ctx.strokeStyle = face.fill;
        ctx.beginPath();
        ctx.moveTo(face.at[0]!, face.at[1]!);
        ctx.lineTo(face.at[2]!, face.at[3]!);
        ctx.lineTo(face.at[4]!, face.at[5]!);
        ctx.closePath();
        ctx.fill();
        // Closes the hairline between neighbours.
        ctx.stroke();
      }
      ctx.globalAlpha = 1;
    },
    free() {
      parts = [];
    },
  };
}

/* ---- The viewport ---- */

function el<K extends keyof HTMLElementTagNameMap>(tag: K, name: string, text = ''): HTMLElementTagNameMap[K] {
  const node = document.createElement(tag);
  node.className = name;
  if (text) node.textContent = text;
  return node;
}

export function prefersStill(): boolean {
  return typeof window !== 'undefined' && !!window.matchMedia?.('(prefers-reduced-motion: reduce)')?.matches;
}

/** Eased values; `yaw` is unwrapped, so easing never spins the long way round. */
interface Pose {
  yaw: number;
  pitch: number;
  distance: number;
  target: Vec3;
  shift: Vec3;
  grow: number;
  cut: number;
  explode: number;
}

export function mountScene3D(host: HTMLElement, raw: MeshScene3D, opts: Scene3DMountOptions = {}): Scene3DController {
  const ui = words();
  const still = () => opts.reducedMotion ?? prefersStill();
  let scene = readScene(raw);

  const view = el('div', 'scene3d-view');
  view.tabIndex = 0;
  view.setAttribute('role', 'img');
  const marker = el('span', 'scene3d-marker');
  marker.hidden = true;
  const note = el('div', 'scene3d-note');
  note.setAttribute('aria-live', 'polite');
  note.hidden = true;
  const metrics = el('div', 'scene3d-metrics');
  const dock = el('div', 'scene3d-dock');
  const cutField = el('label', 'scene3d-cut');
  const cutInput = el('input', 'scene3d-range');
  cutInput.type = 'range';
  cutInput.min = '0';
  cutInput.max = '1';
  cutInput.step = '0.005';
  cutField.append(el('span', 'scene3d-name', ui.cut), cutInput);
  const motion = el('div', 'scene3d-motion');
  const button = () => {
    const b = el('button', 'scene3d-btn');
    b.type = 'button';
    return b;
  };
  const explodeBtn = button();
  const playBtn = button();
  motion.append(explodeBtn, playBtn);
  const chips = el('div', 'scene3d-chips');
  chips.setAttribute('role', 'group');
  chips.setAttribute('aria-label', ui.parts!);
  dock.append(cutField, motion, chips);
  host.replaceChildren(view, metrics, note, dock);

  let canvas: HTMLCanvasElement;
  let painter: Painter | null = null;
  let size = { width: 1, height: 1, ratio: 1, dock: 0, note: 0 };
  let focus: string | null = null;
  let playing = false;
  let phase = 0;
  let touched = false;
  let frameId = 0;
  let last = 0;
  let destroyed = false;

  const atHome = (): Pose => ({
    ...scene.home,
    shift: scene.spread.shift,
    grow: scene.spread.grow,
    cut: scene.slice?.open ?? 0,
    explode: 0,
  });
  let pose = atHome();
  let goal = atHome();

  const setUpPainter = () => {
    painter?.free();
    const fresh = () => {
      canvas = el('canvas', 'scene3d-canvas');
      view.replaceChildren(canvas, marker);
      return canvas;
    };
    const context = <T>(kind: string, attributes?: object): T | null => {
      try {
        return fresh().getContext(kind, attributes) as T | null;
      } catch {
        return null;
      }
    };
    painter = null;
    if (scene.spec?.vertex_glsl && scene.spec.fragment_glsl) {
      const gl = context<WebGL2RenderingContext>('webgl2', { antialias: true, alpha: true });
      painter = gl && webglPainter(gl, scene.spec);
      if (painter) {
        canvas.addEventListener('webglcontextlost', (ev) => {
          ev.preventDefault();
          if (!destroyed) painter = null;
        });
        canvas.addEventListener('webglcontextrestored', () => {
          if (destroyed) return;
          setUpPainter();
          draw();
        });
      }
    }
    if (!painter) {
      const ctx = context<CanvasRenderingContext2D>('2d');
      painter = ctx && flatPainter(ctx);
      view.dataset.renderer = ctx ? 'flat' : 'none';
    } else {
      view.dataset.renderer = 'webgl2';
    }
    painter?.load(scene.parts);
    measure();
  };

  const measure = () => {
    const width = host.clientWidth || 640;
    const height = host.clientHeight || 360;
    const ratio = Math.min(2, globalThis.devicePixelRatio || 1);
    size = { width, height, ratio, dock: Math.min(dock.offsetHeight || 0, height * 0.4), note: size.note };
    noteRoom();
    const [w, h] = [Math.round(width * ratio), Math.round(height * ratio)];
    if (canvas.width !== w) canvas.width = w;
    if (canvas.height !== h) canvas.height = h;
  };

  /** Beside the model there is room for the note; in a narrow frame the model moves down for it. */
  const noteRoom = () => {
    size.note = !note.hidden && size.width < 560 ? Math.min(note.offsetHeight || 0, size.height * 0.25) : 0;
  };

  /** The camera as drawn: taking the model apart moves it back, or along with the part in focus. */
  const camera = () => {
    const target = add(pose.target, pose.shift, pose.explode);
    const distance = pose.distance * lerp(1, pose.grow, pose.explode);
    const eye = eyeAt(target, pose.yaw, pose.pitch, distance);
    const aspect = size.width / size.height;
    // Fit what is between the note and the dock, and the narrow side of a tall frame.
    const clear = 1 - (size.dock + size.note) / size.height;
    const f = (clear * Math.min(1, aspect / clear)) / Math.tan(scene.fov / 2);
    const [near, far] = [distance * 0.02, distance + scene.radius * scene.spread.grow * 4];
    const lift = (size.dock - size.note) / size.height;
    // Depth runs 0 to 1 and Y is negated: the shader compiler's output undoes both.
    const projection = [f / aspect, 0, 0, 0, 0, -f, 0, 0, 0, lift, far / (near - far), -1, 0, 0, (near * far) / (near - far), 0];
    return { eye, viewProj: multiply(projection, viewMatrix(eye, target)) };
  };

  const themeColors = (): { ink: Vec3; paper: Vec3 } => {
    const css = getComputedStyle(host);
    const read = (name: string, fallback: Vec3) => parseColor(css.getPropertyValue(name), fallback);
    return { ink: read('--dk-fg', [0.96, 0.95, 0.91]), paper: read('--dk-surface', [0.11, 0.19, 0.16]) };
  };
  let theme = themeColors();

  const draw = () => {
    if (destroyed) return;
    const { eye, viewProj } = camera();
    const cut = scene.slice && pose.cut > 0.001 ? cutAt(scene.slice, scene.grouped, pose.cut) : null;
    const draws = scene.parts.map((part): Draw => {
      const shift = add([0, 0, 0], part.explode_dir, pose.explode);
      const isCut = !!cut && (!scene.grouped || !!part.cutaway_group);
      const n = scene.slice?.normal;
      return {
        part,
        model: poseMatrix(part.kinematic, phase, shift),
        // The plane goes with the part, so taking the model apart does not cut it anywhere else.
        plane: isCut && n ? [...n, cut.offset + dot(n, shift)] : null,
        opacity: isCut ? cut.opacity : 1,
        focus: part.id === focus,
      };
    });
    painter?.draw({
      draws, viewProj, eye, ...theme, hatch: 13 / scene.radius,
      width: canvas.width, height: canvas.height,
    });
    const callout = scene.callouts.find((c) => c.part_id === focus);
    marker.hidden = !callout;
    if (callout) {
      const model = draws.find((d) => d.part.id === focus)!.model;
      const p = apply(model, callout.anchor);
      const w = viewProj[3]! * p[0] + viewProj[7]! * p[1] + viewProj[11]! * p[2] + viewProj[15]!;
      const q = apply(viewProj, p);
      // Behind the camera, the division would mirror it back onto the screen.
      marker.hidden = w <= 0;
      marker.style.transform = `translate(${((q[0] / w) * 0.5 + 0.5) * size.width}px, ${((q[1] / w) * 0.5 + 0.5) * size.height}px)`;
    }
  };

  /** Moves the pose toward its goal; true while there is still a way to go. */
  const ease = (dt: number): boolean => {
    let moving = false;
    const to = (from: number, end: number, seconds: number, scale: number) => {
      const next = still() || Math.abs(end - from) < scale * 5e-4 ? end : lerp(from, end, 1 - Math.exp(-dt / seconds));
      moving ||= next !== end;
      return next;
    };
    const glide = 0.13;
    const along = (from: Vec3, end: Vec3) => from.map((v, i) => to(v, end[i]!, glide, scene.radius)) as Vec3;
    pose = {
      yaw: to(pose.yaw, goal.yaw, glide, 1),
      pitch: to(pose.pitch, goal.pitch, glide, 1),
      distance: to(pose.distance, goal.distance, glide, scene.radius),
      target: along(pose.target, goal.target),
      shift: along(pose.shift, goal.shift),
      grow: to(pose.grow, goal.grow, glide, 1),
      cut: to(pose.cut, goal.cut, 0.05, 1),
      explode: to(pose.explode, goal.explode, 0.16, 1),
    };
    return moving;
  };

  const tick = (now: number) => {
    frameId = 0;
    if (destroyed) return;
    const dt = clamp((now - last) / 1000, 0, 0.05);
    last = now;
    const moving = ease(dt);
    if (playing) phase = (phase + dt / cycle()) % 1;
    draw();
    if (moving || playing) frameId = requestAnimationFrame(tick);
  };
  const cycle = () => Math.max(0.1, scene.parts.find((p) => p.kinematic)?.kinematic?.period ?? 4);
  const wake = () => {
    if (destroyed) return;
    if (still()) {
      ease(0);
      draw();
    } else if (!frameId) {
      last = performance.now();
      frameId = requestAnimationFrame(tick);
    }
  };

  const syncDock = () => {
    cutField.hidden = !scene.slice;
    cutInput.value = String(goal.cut);
    explodeBtn.hidden = !scene.explodes;
    explodeBtn.textContent = goal.explode > 0 ? ui.join! : ui.explode!;
    playBtn.hidden = !scene.moves;
    playBtn.textContent = still() ? ui.step! : playing ? ui.pause! : ui.play!;
    motion.hidden = explodeBtn.hidden && playBtn.hidden;
    for (const chip of chips.children) chip.setAttribute('aria-pressed', String((chip as HTMLElement).dataset.part === focus));
    const callout = scene.callouts.find((c) => c.part_id === focus);
    note.hidden = !callout;
    note.replaceChildren(...(callout ? [el('strong', '', callout.label), ...(callout.note ? [el('span', '', callout.note)] : [])] : []));
    noteRoom();
  };

  const fillDock = () => {
    const title = scene.spec?.title || scene.parts.map((p) => p.label || p.id).join(', ');
    view.setAttribute('aria-label', `${title}. ${ui.hint}`);
    chips.replaceChildren(
      ...scene.callouts.map((c) => {
        const chip = button();
        chip.dataset.part = c.part_id;
        chip.textContent = c.label;
        chip.addEventListener('click', () => {
          controller.focusPart(focus === c.part_id ? null : c.part_id);
          opts.onInteract?.({ kind: 'click', id: c.part_id, target: c.label });
        });
        return chip;
      }),
    );
    chips.hidden = !scene.callouts.length;
    dock.hidden = !scene.slice && !scene.explodes && !scene.moves && !scene.callouts.length;
    const m = scene.spec?.metrics;
    const amount = (v: number, power: string) =>
      `${new Intl.NumberFormat(pageLocale(), { maximumSignificantDigits: 4 }).format(v)}${m?.units ? ` ${m.units}${power}` : ''}`;
    metrics.hidden = !m || !Number.isFinite(m.volume) || !Number.isFinite(m.surface_area);
    metrics.textContent = m && !metrics.hidden ? `${ui.volume} ${amount(m.volume, '³')} · ${ui.area} ${amount(m.surface_area, '²')}` : '';
    syncDock();
  };

  /** Points the goal at a view, turning the short way. */
  const aim = (to: { yaw: number; pitch: number; distance: number; target: Vec3 }, shift: Vec3, grow: number) => {
    const turn = to.yaw - goal.yaw;
    goal = { ...goal, ...to, yaw: goal.yaw + turn - Math.round(turn / (2 * Math.PI)) * 2 * Math.PI, shift, grow };
  };

  const controller: Scene3DController = {
    update(next) {
      if (destroyed) return;
      const before = scene.spec;
      scene = readScene(next);
      if (!scene.parts.some((p) => p.id === focus)) focus = null;
      if (!touched) {
        goal = atHome();
        pose = atHome();
      }
      if (!scene.moves) playing = false;
      fillDock();
      if (!painter || before?.fragment_glsl !== next?.fragment_glsl || before?.vertex_glsl !== next?.vertex_glsl) setUpPainter();
      else painter.load(scene.parts);
      measure();
      wake();
    },
    destroy() {
      destroyed = true;
      cancelAnimationFrame(frameId);
      resize?.disconnect();
      painter?.free();
      painter = null;
      host.replaceChildren();
    },
    refresh() {
      theme = themeColors();
      wake();
    },
    state(ahead = false) {
      const { yaw, pitch, distance, target, cut, explode } = ahead ? goal : pose;
      return { yaw, pitch, distance, target: [...target], cut, explode, focus, playing, phase };
    },
    setCut(open) {
      touched = true;
      goal.cut = scene.slice ? clamp(open, 0, 1) : 0;
      syncDock();
      wake();
    },
    setExplode(amount) {
      touched = true;
      goal.explode = scene.explodes ? clamp(amount, 0, 1) : 0;
      syncDock();
      wake();
    },
    focusPart(id) {
      const callout = scene.callouts.find((c) => c.part_id === id);
      if (!callout) return controller.reset();
      touched = true;
      focus = callout.part_id;
      const part = scene.parts.find((p) => p.id === focus)!;
      aim({ ...orbitOf(callout.camera_eye, callout.camera_target), target: callout.camera_target }, part.explode_dir, 1);
      // A shell is shown whole; anything else needs the cut at least this open.
      const need = clamp(callout.cutaway ?? 0, 0, 1);
      if (scene.slice) goal.cut = part.cutaway_group ? need : Math.max(goal.cut, need);
      syncDock();
      wake();
    },
    reset() {
      focus = null;
      aim(scene.home, scene.spread.shift, scene.spread.grow);
      syncDock();
      wake();
    },
    setSpinning(on) {
      if (still() && on) {
        // One step at a time, so nothing moves unasked.
        phase = (phase + 0.125) % 1;
      } else {
        playing = on && scene.moves;
      }
      syncDock();
      wake();
    },
    isSpinning: () => playing,
  };

  /* ---- Hands ---- */

  const orbit = (dx: number, dy: number) => {
    touched = true;
    const turn = (p: Pose): Pose => ({ ...p, yaw: p.yaw - dx, pitch: clamp(p.pitch + dy, -1.45, 1.45) });
    // The model stays under the finger: no easing.
    pose = turn(pose);
    goal = turn(goal);
    wake();
  };
  const zoom = (factor: number) => {
    touched = true;
    goal.distance = clamp(goal.distance * factor, scene.radius * 0.5, scene.radius * 12);
    wake();
  };
  const fingers = new Map<number, [number, number]>();
  view.addEventListener('pointerdown', (ev) => {
    fingers.set(ev.pointerId, [ev.clientX, ev.clientY]);
    try {
      view.setPointerCapture?.(ev.pointerId);
    } catch {
      // The pointer is already gone.
    }
  });
  view.addEventListener('pointermove', (ev) => {
    const from = fingers.get(ev.pointerId);
    if (!from) return;
    const to: [number, number] = [ev.clientX, ev.clientY];
    const other = [...fingers].find(([id]) => id !== ev.pointerId)?.[1];
    fingers.set(ev.pointerId, to);
    if (other) {
      const gap = (p: [number, number]) => Math.hypot(p[0] - other[0], p[1] - other[1]) || 1;
      zoom(gap(from) / gap(to));
    } else {
      orbit((to[0] - from[0]) * 0.008, (to[1] - from[1]) * 0.008);
    }
  });
  const lift = (ev: PointerEvent) => {
    if (fingers.delete(ev.pointerId) && !fingers.size) {
      opts.onInteract?.({ kind: 'orbit', id: 'view', angle: Math.round((goal.yaw * 180) / Math.PI) % 360 });
    }
  };
  view.addEventListener('pointerup', lift);
  view.addEventListener('pointercancel', lift);
  view.addEventListener(
    'wheel',
    (ev) => {
      // In a page that scrolls, the wheel is the page's until the model has been picked up.
      const scrolls = document.documentElement.scrollHeight > window.innerHeight + 1;
      if (scrolls && !ev.ctrlKey && document.activeElement !== view) return;
      ev.preventDefault();
      zoom(Math.exp(clamp(ev.deltaY, -120, 120) * (ev.ctrlKey ? 0.01 : 0.002)));
    },
    { passive: false },
  );
  view.addEventListener('dblclick', () => controller.reset());
  view.addEventListener('keydown', (ev) => {
    if (ev.metaKey || ev.ctrlKey || ev.altKey) return;
    const keys: Record<string, () => void> = {
      ArrowLeft: () => orbit(-0.12, 0),
      ArrowRight: () => orbit(0.12, 0),
      ArrowUp: () => orbit(0, -0.12),
      ArrowDown: () => orbit(0, 0.12),
      '+': () => zoom(0.85),
      '=': () => zoom(0.85),
      '-': () => zoom(1.18),
      r: () => controller.reset(),
      R: () => controller.reset(),
    };
    const act = keys[ev.key];
    if (!act) return;
    ev.preventDefault();
    act();
  });
  cutInput.addEventListener('input', () => controller.setCut(Number(cutInput.value)));
  cutInput.addEventListener('change', () => opts.onInteract?.({ kind: 'slider', id: 'cutaway', value: goal.cut }));
  explodeBtn.addEventListener('click', () => {
    controller.setExplode(goal.explode > 0 ? 0 : 1);
    opts.onInteract?.({ kind: 'explode', id: 'explode', explode: goal.explode });
  });
  playBtn.addEventListener('click', () => {
    controller.setSpinning(!playing);
    opts.onInteract?.({ kind: 'spin', id: 'motion', spinning: playing });
  });

  const resized = () => {
    if (destroyed) return;
    measure();
    draw();
  };
  const resize = typeof ResizeObserver === 'function' ? new ResizeObserver(resized) : null;
  resize?.observe(host);

  fillDock();
  setUpPainter();
  draw();
  return controller;
}
