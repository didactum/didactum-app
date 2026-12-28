/**
 * `<didactum-math-lab>`: derive, step through, visualise and check one problem.
 *
 * The payload is compiled by the `math.lab` Stage form. Every number shown here comes from it:
 * the sliders pick a precomputed frame, and the only arithmetic done in the page places pixels.
 */
import { kitText, pageLocale, type Locale } from './i18n.js';

export const MATH_LAB_TAG = 'didactum-math-lab';

type Pair = [number, number];
type Mat2 = [number, number, number, number];

interface Step {
  operation: string;
  explanation: string;
  matrixSnapshots: { name: string; matrix: number[][] }[];
  residualError: number;
}

type View =
  | { kind: 'grid'; base: Mat2; offsets: number[]; frames: number[][] }
  | { kind: 'chain'; maps: { label: string; m: Mat2 }[] }
  | { kind: 'heat' }
  | {
      kind: 'riemann';
      rule: string;
      curve: Pair[];
      frames: { n: number; sum: number; error: number; strips: number[][] }[];
      start: number;
      reference: number;
    }
  | {
      kind: 'root';
      curve: Pair[];
      starts: number[];
      runs: { status: string; root: number | null; points: number[][] }[];
      start: number;
    }
  | {
      kind: 'descent';
      x: Pair;
      y: Pair;
      side: number;
      z: (number | null)[];
      rates: number[];
      runs: { status: string; path: number[][] }[];
      start: number;
    };

export interface MathLabSpec {
  title: string;
  derive: string[];
  steps: Step[];
  view: View;
  check: { ask: string; answer: number; tolerance: number; why: string };
}

const STRING_KEYS = [
  'derive', 'steps', 'visualize', 'check', 'error', 'answer', 'stepSize',
  'converged', 'diverged', 'zero_slope', 'left_domain', 'max_iterations', 'max_steps',
] as const;
type StringKey = (typeof STRING_KEYS)[number];

const ROWS: Record<Locale, string> = {
  en: 'Derive|Steps|Visualize|Check|Error|Your answer|Step size|Settled|Ran away|Flat slope|Left the domain|Still moving|Still moving',
  es: 'Deducir|Pasos|Visualizar|Comprobar|Error|Tu respuesta|Tamaño del paso|Se estabilizó|Se disparó|Pendiente nula|Salió del dominio|Sigue en marcha|Sigue en marcha',
  'zh-Hans': '推导|步骤|可视化|检验|误差|你的答案|步长|已收敛|发散|斜率为零|超出定义域|仍在移动|仍在移动',
  hi: 'व्युत्पत्ति|चरण|दृश्य|जाँच|त्रुटि|आपका उत्तर|कदम का आकार|स्थिर हुआ|भटक गया|ढाल शून्य|प्रांत से बाहर|अभी चल रहा है|अभी चल रहा है',
  ar: 'الاشتقاق|الخطوات|التصوّر|التحقق|الخطأ|إجابتك|حجم الخطوة|استقر|ابتعد بلا حدود|الميل صفر|خرج من المجال|لم يستقر بعد|لم يستقر بعد',
  fr: 'Démontrer|Étapes|Visualiser|Vérifier|Erreur|Ta réponse|Taille du pas|Stabilisé|A divergé|Pente nulle|Sorti du domaine|Toujours en route|Toujours en route',
  pt: 'Deduzir|Passos|Visualizar|Verificar|Erro|Sua resposta|Tamanho do passo|Estabilizou|Disparou|Inclinação nula|Saiu do domínio|Ainda em movimento|Ainda em movimento',
  de: 'Herleiten|Schritte|Ansehen|Prüfen|Fehler|Deine Antwort|Schrittweite|Eingependelt|Weggelaufen|Steigung null|Definitionsbereich verlassen|Noch unterwegs|Noch unterwegs',
  ja: '導出|手順|図で見る|確認|誤差|あなたの答え|ステップ幅|収束|発散|傾きがゼロ|定義域の外|まだ移動中|まだ移動中',
  ko: '유도|단계|시각화|확인|오차|내 답|보폭|수렴함|발산함|기울기 0|정의역을 벗어남|아직 이동 중|아직 이동 중',
  ru: 'Вывод|Шаги|Наглядно|Проверка|Погрешность|Ваш ответ|Размер шага|Сошлось|Разошлось|Нулевой наклон|Вышло из области|Ещё движется|Ещё движется',
  id: 'Turunkan|Langkah|Visualisasikan|Periksa|Galat|Jawaban Anda|Ukuran langkah|Sudah mapan|Menjauh tak terkendali|Kemiringan nol|Keluar dari domain|Masih bergerak|Masih bergerak',
};

function say(key: StringKey): string {
  return ROWS[pageLocale()].split('|')[STRING_KEYS.indexOf(key)];
}

/** Matches `truth::linalg::format_number`. */
export function formatNumber(v: number): string {
  if (!Number.isFinite(v) || v === 0) return '0';
  const size = Math.abs(v);
  if (size < 1e-4 || size >= 1e7) return v.toExponential(3).replace(/\.?0+e/, 'e');
  return v.toFixed(4).replace(/\.?0+$/, '').replace(/^-0$/, '0');
}

/** A matrix cell: what elimination leaves of a zero reads as 0. */
const entry = (v: number) => formatNumber(Math.abs(v) < 1e-10 ? 0 : v);

function el<K extends keyof HTMLElementTagNameMap>(
  tag: K,
  attrs: Record<string, string> = {},
  text?: string,
): HTMLElementTagNameMap[K] {
  const node = document.createElement(tag);
  for (const [k, v] of Object.entries(attrs)) node.setAttribute(k, v);
  if (text !== undefined) node.textContent = text;
  return node;
}

/** A labelled range input over `count` stops; `text` names the value at a stop. */
function slider(label: string, count: number, at: number, text: (i: number) => string, onPick: (i: number) => void) {
  const row = el('label', { class: 'ml-slider' });
  const input = el('input', { type: 'range', min: '0', max: String(count - 1), step: '1', 'aria-label': label });
  const value = el('output', { dir: 'ltr' }, text(at));
  input.value = String(at);
  const show = (i: number) => {
    value.textContent = text(i);
    input.setAttribute('aria-valuetext', text(i));
  };
  show(at);
  input.addEventListener('input', () => {
    const i = Number(input.value);
    show(i);
    onPick(i);
  });
  row.append(el('span', {}, label), input, value);
  return {
    row,
    set(i: number) {
      input.value = String(i);
      show(i);
    },
  };
}

interface Theme {
  fg: string;
  muted: string;
  line: string;
  accent: string;
  good: string;
  bad: string;
}

function themeOf(node: Element): Theme {
  const style = getComputedStyle(node);
  const read = (name: string, fallback: string) => style.getPropertyValue(name).trim() || fallback;
  return {
    fg: read('--dk-fg', '#f2efe4'),
    muted: read('--dk-muted', '#a9bbb0'),
    line: read('--dk-line', '#3a4f46'),
    accent: read('--dk-accent', '#f7d16c'),
    good: read('--dk-good', '#8fd694'),
    bad: read('--dk-bad', '#ff9b8a'),
  };
}

/** A window of world coordinates mapped onto the canvas, y upwards. */
interface Frame {
  g: CanvasRenderingContext2D;
  x: (v: number) => number;
  y: (v: number) => number;
  w: number;
  h: number;
  theme: Theme;
}

function frameFor(g: CanvasRenderingContext2D, w: number, h: number, xs: Pair, ys: Pair, theme: Theme): Frame {
  const pad = 10;
  return {
    g,
    w,
    h,
    theme,
    x: (v) => pad + ((v - xs[0]) / (xs[1] - xs[0] || 1)) * (w - 2 * pad),
    y: (v) => h - pad - ((v - ys[0]) / (ys[1] - ys[0] || 1)) * (h - 2 * pad),
  };
}

function path(f: Frame, points: Pair[], color: string, width = 1.5, dash: number[] = []): void {
  f.g.beginPath();
  points.forEach(([x, y], i) => (i ? f.g.lineTo(f.x(x), f.y(y)) : f.g.moveTo(f.x(x), f.y(y))));
  f.g.setLineDash(dash);
  f.g.strokeStyle = color;
  f.g.lineWidth = width;
  f.g.stroke();
  f.g.setLineDash([]);
}

function dot(f: Frame, x: number, y: number, color: string, r = 4): void {
  f.g.beginPath();
  f.g.arc(f.x(x), f.y(y), r, 0, 2 * Math.PI);
  f.g.fillStyle = color;
  f.g.fill();
}

/** The plane after `m`: its grid, the image of the unit circle and of e₁, e₂. */
function drawMap(f: Frame, m: Mat2): void {
  const [a, b, c, d] = m;
  const map = (x: number, y: number): Pair => [a * x + b * y, c * x + d * y];
  for (let k = -4; k <= 4; k++) {
    path(f, [map(k, -4), map(k, 4)], f.theme.line, k === 0 ? 1.6 : 0.7);
    path(f, [map(-4, k), map(4, k)], f.theme.line, k === 0 ? 1.6 : 0.7);
  }
  const circle = Array.from({ length: 65 }, (_, i) => (i / 64) * 2 * Math.PI);
  path(f, circle.map((t) => [Math.cos(t), Math.sin(t)]), f.theme.muted, 1, [4, 4]);
  path(f, circle.map((t) => map(Math.cos(t), Math.sin(t))), f.theme.accent, 2);
  for (const [to, color, name] of [
    [map(1, 0), f.theme.good, 'e₁'],
    [map(0, 1), f.theme.bad, 'e₂'],
  ] as [Pair, string, string][]) {
    path(f, [[0, 0], to], color, 2.5);
    dot(f, to[0], to[1], color);
    f.g.fillStyle = color;
    f.g.fillText(name, f.x(to[0]) + 6, f.y(to[1]) - 6);
  }
}

function windowFor(maps: Mat2[]): number {
  let reach = 1.5;
  for (const [a, b, c, d] of maps) reach = Math.max(reach, Math.hypot(a, b) * 1.15, Math.hypot(c, d) * 1.15);
  return reach;
}

/** A square window of half-width `reach`, widened to the canvas so circles stay round. */
function squareFrame(g: CanvasRenderingContext2D, w: number, h: number, reach: number, theme: Theme): Frame {
  const wide = (reach * Math.max(1, w - 20)) / Math.max(1, h - 20);
  return frameFor(g, w, h, [-wide, wide], [-reach, reach], theme);
}

export class DidactumMathLabElement extends HTMLElement {
  private spec: MathLabSpec | null = null;
  private paint: (() => void) | null = null;
  private canvas: HTMLCanvasElement | null = null;
  private tween = 0;
  private watchers: { disconnect(): void }[] = [];

  connectedCallback(): void {
    if (!this.spec) {
      const source = this.querySelector('script[type="application/json"]')?.textContent;
      try {
        const spec = JSON.parse(source ?? '') as MathLabSpec;
        if (spec?.view && Array.isArray(spec.steps) && spec.check) this.build(spec);
      } catch {
        return;
      }
    }
    this.watch();
  }

  disconnectedCallback(): void {
    cancelAnimationFrame(this.tween);
    this.watchers.forEach((w) => w.disconnect());
    this.watchers = [];
  }

  private watch(): void {
    if (!this.spec || this.watchers.length) return;
    const redraw = () => this.paint?.();
    const theme = new MutationObserver(redraw);
    theme.observe(document.documentElement, { attributes: true, attributeFilter: ['data-theme', 'data-skin', 'class', 'style'] });
    this.watchers.push(theme);
    if (typeof ResizeObserver !== 'undefined' && this.canvas) {
      const size = new ResizeObserver(redraw);
      size.observe(this.canvas);
      this.watchers.push(size);
    }
    redraw();
  }

  private build(spec: MathLabSpec): void {
    this.spec = spec;
    const root = el('div', { class: 'ml' });
    root.append(el('h3', { class: 'ml-title', dir: 'auto' }, spec.title));

    const names: StringKey[] = ['derive', 'steps', 'visualize', 'check'];
    const panels = [this.derivePanel(spec), this.stepsPanel(spec), this.viewPanel(spec), this.checkPanel(spec)];
    const list = el('div', { class: 'ml-tabs', role: 'tablist' });
    const tabs = names.map((name) => el('button', { type: 'button', role: 'tab' }, say(name)));
    const open = (at: number) => {
      tabs.forEach((tab, i) => {
        tab.setAttribute('aria-selected', String(i === at));
        tab.tabIndex = i === at ? 0 : -1;
        panels[i].hidden = i !== at;
      });
      this.paint?.();
    };
    tabs.forEach((tab, i) => {
      tab.addEventListener('click', () => open(i));
      tab.addEventListener('keydown', (event) => {
        const move = event.key === 'ArrowRight' ? 1 : event.key === 'ArrowLeft' ? -1 : 0;
        if (!move) return;
        event.preventDefault();
        event.stopPropagation();
        const next = (i + move + tabs.length) % tabs.length;
        open(next);
        tabs[next].focus();
      });
      list.append(tab);
    });
    panels.forEach((panel) => panel.setAttribute('role', 'tabpanel'));
    root.append(list, ...panels);
    this.replaceChildren(root);
    open(0);
  }

  private derivePanel(spec: MathLabSpec): HTMLElement {
    const panel = el('section');
    const list = el('ol', { class: 'ml-derive', lang: 'en', dir: 'ltr' });
    spec.derive.forEach((line) => list.append(el('li', {}, line)));
    panel.append(list);
    return panel;
  }

  private stepsPanel(spec: MathLabSpec): HTMLElement {
    const panel = el('section');
    const count = spec.steps.length;
    if (!count) return panel;
    const body = el('div', { class: 'ml-step', 'aria-live': 'polite' });
    let at = 0;
    const scrub = slider(kitText('step', { n: '' }).trim(), count, 0, (i) => `${i + 1} / ${count}`, (i) => show(i));
    const previous = el('button', { type: 'button' }, kitText('previous'));
    const next = el('button', { type: 'button' }, kitText('next'));
    const show = (i: number) => {
      at = Math.min(count - 1, Math.max(0, i));
      scrub.set(at);
      previous.disabled = at === 0;
      next.disabled = at === count - 1;
      const step = spec.steps[at];
      const text = el('div', { lang: 'en', dir: 'ltr' });
      text.append(el('h4', {}, step.operation), el('p', {}, step.explanation));
      const tables = el('div', { class: 'ml-matrices', dir: 'ltr' });
      for (const snap of step.matrixSnapshots) {
        const figure = el('figure');
        const table = el('table');
        for (const row of snap.matrix) {
          const tr = el('tr');
          row.forEach((v) => tr.append(el('td', {}, entry(v))));
          table.append(tr);
        }
        figure.append(el('figcaption', {}, snap.name), table);
        tables.append(figure);
      }
      const error = el('p', { class: 'ml-error' }, `${say('error')}: `);
      error.append(el('bdi', { dir: 'ltr' }, formatNumber(step.residualError)));
      body.replaceChildren(text, tables, error);
    };
    previous.addEventListener('click', () => show(at - 1));
    next.addEventListener('click', () => show(at + 1));
    const bar = el('div', { class: 'ml-bar' });
    bar.append(previous, scrub.row, next);
    panel.append(bar, body);
    show(0);
    return panel;
  }

  private checkPanel(spec: MathLabSpec): HTMLElement {
    const panel = el('section');
    const form = el('form', { class: 'ml-check' });
    const input = el('input', { type: 'text', inputmode: 'decimal', dir: 'ltr', 'aria-label': say('answer'), placeholder: say('answer') });
    const feedback = el('p', { class: 'ml-feedback', 'aria-live': 'polite' });
    const submit = el('button', { type: 'submit' }, say('check'));
    form.append(el('p', { lang: 'en', dir: 'ltr' }, spec.check.ask), input, submit, feedback);
    form.addEventListener('submit', (event) => {
      event.preventDefault();
      const given = Number(input.value.trim().replace('−', '-').replace(',', '.'));
      if (!input.value.trim() || Number.isNaN(given)) return;
      const right = Math.abs(given - spec.check.answer) <= spec.check.tolerance;
      feedback.dataset.result = right ? 'right' : 'wrong';
      feedback.replaceChildren(el('strong', {}, kitText(right ? 'correct' : 'notQuite')));
      // A first miss keeps the reason back so they can try again.
      if (right || input.dataset.missed) feedback.append(' ', el('span', { lang: 'en', dir: 'ltr' }, spec.check.why));
      input.dataset.missed = '1';
    });
    panel.append(form);
    return panel;
  }

  private viewPanel(spec: MathLabSpec): HTMLElement {
    const panel = el('section');
    const canvas = el('canvas', { class: 'ml-canvas', role: 'img', 'aria-label': spec.title });
    const controls = el('div', { class: 'ml-controls' });
    const readout = el('p', { class: 'ml-readout', dir: 'ltr', 'aria-live': 'polite' });
    this.canvas = canvas;
    panel.append(canvas, controls, readout);

    /** Sizes the backing store to the screen and hands the context to `draw`. */
    const surface = (draw: (g: CanvasRenderingContext2D, w: number, h: number, theme: Theme) => void) => {
      let g: CanvasRenderingContext2D | null = null;
      try {
        g = canvas.getContext('2d');
      } catch {
        g = null;
      }
      const w = canvas.clientWidth || 480;
      const h = canvas.clientHeight || 300;
      if (!g || panel.hidden) return;
      const ratio = window.devicePixelRatio || 1;
      if (canvas.width !== Math.round(w * ratio) || canvas.height !== Math.round(h * ratio)) {
        canvas.width = Math.round(w * ratio);
        canvas.height = Math.round(h * ratio);
      }
      g.setTransform(ratio, 0, 0, ratio, 0, 0);
      g.clearRect(0, 0, w, h);
      g.font = '12px system-ui, sans-serif';
      draw(g, w, h, themeOf(this));
    };

    const view = spec.view;
    if (view.kind === 'grid') this.gridView(view, controls, readout, surface);
    else if (view.kind === 'chain') this.chainView(view, controls, readout, surface);
    else if (view.kind === 'riemann') this.riemannView(view, controls, readout, surface);
    else if (view.kind === 'root') this.rootView(view, controls, readout, surface);
    else if (view.kind === 'descent') this.descentView(view, controls, readout, surface);
    else this.heatView(spec.steps, controls, readout, surface);
    return panel;
  }

  /** Eases the 2×2 map being drawn towards `to`; at once when motion is reduced. */
  private glide(shown: Mat2, to: Mat2, draw: () => void): void {
    cancelAnimationFrame(this.tween);
    const from = [...shown];
    const still = window.matchMedia?.('(prefers-reduced-motion: reduce)').matches;
    let started = 0;
    const tick = (now: number) => {
      started ||= now;
      const t = still ? 1 : Math.min(1, (now - started) / 250);
      const eased = t * (2 - t);
      to.forEach((v, i) => (shown[i] = from[i] + (v - from[i]) * eased));
      draw();
      if (t < 1) this.tween = requestAnimationFrame(tick);
    };
    if (still) tick(0);
    else this.tween = requestAnimationFrame(tick);
  }

  private gridView(view: Extract<View, { kind: 'grid' }>, controls: HTMLElement, readout: HTMLElement, surface: Surface): void {
    const stops = view.offsets.length;
    const middle = view.offsets.indexOf(0);
    const pick = [middle, middle, middle, middle];
    const entries = () => pick.map((i, k) => view.base[k] + view.offsets[i]) as Mat2;
    const frame = () => view.frames[pick.reduce((index, i) => index * stops + i, 0)];
    const shown = entries();
    const reach = windowFor([view.base]) + 1;
    const draw = () =>
      surface((g, w, h, theme) => {
        const f = squareFrame(g, w, h, reach, theme);
        drawMap(f, shown);
        const [, , , , , kind, , , phi1, phi2] = frame();
        for (const phi of kind === 2 ? [phi1, phi2] : kind === 1 ? [phi1] : []) {
          const t = (phi * Math.PI) / 180;
          const far = reach * 3;
          path(f, [[-far * Math.cos(t), -far * Math.sin(t)], [far * Math.cos(t), far * Math.sin(t)]], theme.fg, 1, [8, 5]);
        }
      });
    const write = () => {
      const [det, s1, s2, , , kind, p, q] = frame();
      const n = formatNumber;
      const lambda = kind === 0 ? `${n(p)} ± ${n(q)}i` : kind === 3 ? n(p) : `${n(p)}, ${n(q)}`;
      readout.textContent = `det A = ${n(det)}   σ = ${n(s1)}, ${n(s2)}   λ = ${lambda}`;
    };
    ['a', 'b', 'c', 'd'].forEach((name, k) => {
      const control = slider(name, stops, pick[k], (i) => formatNumber(view.base[k] + view.offsets[i]), (i) => {
        pick[k] = i;
        write();
        this.glide(shown, entries(), draw);
      });
      controls.append(control.row);
    });
    controls.classList.add('ml-grid-controls');
    write();
    this.paint = draw;
  }

  private chainView(view: Extract<View, { kind: 'chain' }>, controls: HTMLElement, readout: HTMLElement, surface: Surface): void {
    const shown = [...view.maps[0].m] as Mat2;
    const reach = windowFor(view.maps.map((m) => m.m));
    const draw = () => surface((g, w, h, theme) => drawMap(squareFrame(g, w, h, reach, theme), shown));
    const show = (i: number) => {
      readout.textContent = view.maps[i].label;
      this.glide(shown, view.maps[i].m, draw);
    };
    const count = view.maps.length;
    controls.append(slider(kitText('step', { n: '' }).trim(), count, 0, (i) => `${i + 1} / ${count}`, show).row);
    readout.textContent = view.maps[0].label;
    this.paint = draw;
  }

  private heatView(steps: Step[], controls: HTMLElement, readout: HTMLElement, surface: Surface): void {
    let at = steps.length - 1;
    const draw = () =>
      surface((g, w, h, theme) => {
        const snaps = steps[at]?.matrixSnapshots ?? [];
        const each = w / Math.max(1, snaps.length);
        snaps.forEach((snap, k) => {
          const rows = snap.matrix.length;
          const cols = snap.matrix[0]?.length ?? 1;
          const cell = Math.min((each - 12) / cols, (h - 24) / rows);
          const max = Math.max(1e-9, ...snap.matrix.flat().map(Math.abs));
          snap.matrix.forEach((row, r) =>
            row.forEach((v, c) => {
              const x = k * each + 6 + c * cell;
              g.globalAlpha = (0.6 * Math.abs(v)) / max;
              g.fillStyle = v < 0 ? theme.bad : theme.accent;
              g.fillRect(x, 20 + r * cell, cell - 2, cell - 2);
              g.globalAlpha = 1;
              g.strokeStyle = theme.line;
              g.strokeRect(x, 20 + r * cell, cell - 2, cell - 2);
              if (cell >= 36) {
                g.fillStyle = theme.fg;
                g.fillText(entry(v), x + 4, 20 + r * cell + cell / 2, cell - 8);
              }
            }),
          );
          g.fillStyle = theme.fg;
          g.fillText(snap.name, k * each + 6, 14);
        });
      });
    const show = (i: number) => {
      at = i;
      readout.textContent = steps[i]?.operation ?? '';
      draw();
    };
    controls.append(slider(kitText('step', { n: '' }).trim(), steps.length, at, (i) => `${i + 1} / ${steps.length}`, show).row);
    readout.textContent = steps[at]?.operation ?? '';
    this.paint = draw;
  }

  private riemannView(view: Extract<View, { kind: 'riemann' }>, controls: HTMLElement, readout: HTMLElement, surface: Surface): void {
    let at = view.start;
    const ys = [0, ...view.curve.map((p) => p[1])];
    const xs: Pair = [view.curve[0]?.[0] ?? 0, view.curve[view.curve.length - 1]?.[0] ?? 1];
    const range: Pair = [Math.min(...ys), Math.max(...ys)];
    const rule = view.rule.toLowerCase();
    const draw = () =>
      surface((g, w, h, theme) => {
        const f = frameFor(g, w, h, xs, range, theme);
        for (const [x0, x1, y0, ym, y1] of view.frames[at].strips) {
          let top: Pair[];
          if (rule === 'trapezoid') top = [[x0, y0], [x1, y1]];
          else if (rule === 'simpson') {
            top = Array.from({ length: 13 }, (_, i) => {
              const t = i / 6 - 1;
              const y = ym + (t * (y1 - y0)) / 2 + (t * t * (y1 - 2 * ym + y0)) / 2;
              return [x0 + ((t + 1) * (x1 - x0)) / 2, y] as Pair;
            });
          } else {
            const height = rule === 'left' ? y0 : rule === 'right' ? y1 : ym;
            top = [[x0, height], [x1, height]];
          }
          const shape: Pair[] = [[x0, 0], ...top, [x1, 0], [x0, 0]];
          path(f, shape, theme.accent, 1);
          g.globalAlpha = 0.22;
          g.fillStyle = theme.accent;
          g.fill();
          g.globalAlpha = 1;
        }
        path(f, [[xs[0], 0], [xs[1], 0]], theme.line, 1);
        path(f, view.curve, theme.fg, 2);
      });
    const write = () => {
      const { n, sum, error } = view.frames[at];
      const f = formatNumber;
      readout.textContent = `N = ${n}   Σ = ${f(sum)}   ∫ = ${f(view.reference)}   ${say('error')} = ${f(error)}`;
    };
    controls.append(
      slider('N', view.frames.length, at, (i) => String(view.frames[i].n), (i) => {
        at = i;
        write();
        draw();
      }).row,
    );
    write();
    this.paint = draw;
  }

  private rootView(view: Extract<View, { kind: 'root' }>, controls: HTMLElement, readout: HTMLElement, surface: Surface): void {
    let run = view.start;
    let at = 0;
    const xs: Pair = [view.curve[0]?.[0] ?? -1, view.curve[view.curve.length - 1]?.[0] ?? 1];
    const ys = [0, ...view.curve.map((p) => p[1])];
    const range: Pair = [Math.min(...ys), Math.max(...ys)];
    const draw = () =>
      surface((g, w, h, theme) => {
        const f = frameFor(g, w, h, xs, range, theme);
        path(f, [[xs[0], 0], [xs[1], 0]], theme.line, 1);
        path(f, view.curve, theme.fg, 2);
        const current = view.runs[run];
        current.points.slice(0, at + 1).forEach(([x, fx, , next], i) => {
          const color = i === at ? theme.accent : theme.muted;
          path(f, [[x, 0], [x, fx]], color, 1, [3, 3]);
          path(f, [[x, fx], [next, 0]], color, i === at ? 2 : 1);
          dot(f, x, fx, color);
        });
        if (current.root !== null) dot(f, current.root, 0, theme.good, 5);
      });
    const write = () => {
      const current = view.runs[run];
      const point = current.points[at];
      const n = formatNumber;
      // How the run ends is said once its last step is showing.
      const end = at < current.points.length - 1 ? '' : `   · ${say(current.status as StringKey)}`;
      readout.textContent = point
        ? `x = ${n(point[0])}   f(x) = ${n(point[1])}   f′(x) = ${n(point[2])}   → ${n(point[3])}${end}`
        : `${say(current.status as StringKey)}${current.root === null ? '' : `   x = ${n(current.root)}`}`;
    };
    const length = () => Math.max(1, view.runs[run].points.length);
    const stepRow = el('div');
    const rebuild = () => {
      at = 0;
      const count = length();
      stepRow.replaceChildren(
        slider(kitText('step', { n: '' }).trim(), count, 0, (i) => `${i + 1} / ${count}`, (i) => {
          at = i;
          write();
          draw();
        }).row,
      );
      write();
    };
    controls.append(
      slider('x₀', view.starts.length, run, (i) => formatNumber(view.starts[i]), (i) => {
        run = i;
        rebuild();
        draw();
      }).row,
      stepRow,
    );
    rebuild();
    this.paint = draw;
  }

  private descentView(view: Extract<View, { kind: 'descent' }>, controls: HTMLElement, readout: HTMLElement, surface: Surface): void {
    let run = view.start;
    let at = 0;
    const values = view.z.filter((v): v is number => v !== null).sort((a, b) => a - b);
    // Colour by rank, so a steep bowl still shows its floor.
    const rank = (v: number) => {
      let lo = 0;
      let hi = values.length;
      while (lo < hi) {
        const mid = (lo + hi) >> 1;
        if (values[mid] < v) lo = mid + 1;
        else hi = mid;
      }
      return lo / Math.max(1, values.length - 1);
    };
    const draw = () =>
      surface((g, w, h, theme) => {
        const f = frameFor(g, w, h, view.x, view.y, theme);
        const dx = (view.x[1] - view.x[0]) / (view.side - 1);
        const dy = (view.y[1] - view.y[0]) / (view.side - 1);
        view.z.forEach((v, i) => {
          if (v === null) return;
          const x = view.x[0] + (i % view.side) * dx;
          const y = view.y[0] + Math.floor(i / view.side) * dy;
          g.globalAlpha = 0.04 + 0.5 * (1 - (Math.floor(rank(v) * 9) / 9));
          g.fillStyle = theme.accent;
          // Shared rounded edges: cells meet without overlapping, so no seams show.
          const [left, right] = [Math.round(f.x(x - dx / 2)), Math.round(f.x(x + dx / 2))];
          const [top, bottom] = [Math.round(f.y(y + dy / 2)), Math.round(f.y(y - dy / 2))];
          g.fillRect(left, top, right - left, bottom - top);
        });
        g.globalAlpha = 1;
        const points = view.runs[run].path.map(([x, y]) => [x, y] as Pair);
        path(f, points, theme.muted, 1, [3, 4]);
        path(f, points.slice(0, at + 1), theme.fg, 2);
        points.slice(0, at + 1).forEach(([x, y]) => dot(f, x, y, theme.fg, 2.5));
        const here = points[at];
        if (here) dot(f, here[0], here[1], theme.good, 5);
      });
    const write = () => {
      const current = view.runs[run];
      const [x, y, value, slope] = current.path[at];
      const n = formatNumber;
      const end = at < current.path.length - 1 ? '' : `   · ${say(current.status as StringKey)}`;
      readout.textContent = `(${n(x)}, ${n(y)})   f = ${n(value)}   |∇f| = ${n(slope)}${end}`;
    };
    const stepRow = el('div');
    const rebuild = () => {
      const count = view.runs[run].path.length;
      at = count - 1;
      stepRow.replaceChildren(
        slider(kitText('step', { n: '' }).trim(), count, at, (i) => `${i} / ${count - 1}`, (i) => {
          at = i;
          write();
          draw();
        }).row,
      );
      write();
    };
    controls.append(
      slider(say('stepSize'), view.rates.length, run, (i) => formatNumber(view.rates[i]), (i) => {
        run = i;
        rebuild();
        draw();
      }).row,
      stepRow,
    );
    rebuild();
    this.paint = draw;
  }
}

type Surface = (draw: (g: CanvasRenderingContext2D, w: number, h: number, theme: Theme) => void) => void;

export function registerMathLabElement(): void {
  if (typeof customElements !== 'undefined' && !customElements.get(MATH_LAB_TAG)) {
    customElements.define(MATH_LAB_TAG, DidactumMathLabElement);
  }
}
