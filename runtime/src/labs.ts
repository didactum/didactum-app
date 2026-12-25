/**
 * Lazy sibling of the Study Kit: `<didactum-lab type="physics|trace|reaction|nodes">`.
 * The page declares the domain (formulas, traced steps, species, a node graph) as JSON;
 * this file draws it, lets the learner drive it, and can sabotage one part for them to find.
 */
import { compileExpression, isReservedName, type Compiled, type Scope } from './expression.js';
import { kitText, pageLocale, type Locale } from './i18n.js';
import type { DidactumSdk } from './types.js';

const sdk = (): Partial<DidactumSdk> | undefined => (window as any).Didactum;

const WORDS = 'fix broken fixed predict memory output balanced limiting left target failed'.split(' ');
const ROWS: Record<Locale, string> = {
  en: 'Fix the broken lab|Something is broken. Which part?|Fixed.|Which line runs next?|Memory|Output|Balanced|Limiting reactant: {name}|Left over|On target|This lab could not load.',
  es: 'Repara el laboratorio roto|Algo está roto. ¿Qué parte?|Reparado.|¿Qué línea se ejecuta ahora?|Memoria|Salida|Balanceada|Reactivo limitante: {name}|Sobra|En el blanco|No se pudo cargar este laboratorio.',
  'zh-Hans': '修好坏掉的实验|有个地方坏了。是哪一处？|修好了。|下一步执行哪一行？|内存|输出|已配平|限量反应物：{name}|剩余|命中目标|这个实验无法加载。',
  hi: 'ख़राब लैब ठीक करें|कुछ ख़राब है। कौन-सा भाग?|ठीक हो गया।|अगली कौन-सी पंक्ति चलेगी?|मेमोरी|आउटपुट|संतुलित|सीमांत अभिकारक: {name}|शेष|निशाने पर|यह लैब लोड नहीं हो सकी।',
  ar: 'أصلح المختبر المعطّل|هناك خلل. أي جزء؟|تم الإصلاح.|أي سطر يُنفَّذ تاليًا؟|الذاكرة|المخرجات|موزونة|المادة المحددة للتفاعل: {name}|المتبقي|أصبت الهدف|تعذّر تحميل هذا المختبر.',
  fr: 'Réparer le labo cassé|Quelque chose est cassé. Quelle partie ?|Réparé.|Quelle ligne s’exécute ensuite ?|Mémoire|Sortie|Équilibrée|Réactif limitant : {name}|Reste|Dans la cible|Impossible de charger ce labo.',
  pt: 'Conserte o laboratório|Algo está quebrado. Qual parte?|Consertado.|Qual linha roda agora?|Memória|Saída|Balanceada|Reagente limitante: {name}|Sobra|No alvo|Não foi possível carregar este laboratório.',
  de: 'Repariere das defekte Labor|Etwas ist kaputt. Welcher Teil?|Repariert.|Welche Zeile läuft als Nächstes?|Speicher|Ausgabe|Ausgeglichen|Limitierendes Edukt: {name}|Übrig|Treffer|Dieses Labor konnte nicht geladen werden.',
  ja: '壊れた実験を直す|どこかが壊れています。どの部分？|直りました。|次に実行される行は？|メモリ|出力|釣り合いました|制限反応物：{name}|残り|命中|この実験を読み込めませんでした。',
  ko: '고장 난 실험 고치기|어딘가 고장 났어요. 어느 부분일까요?|고쳤어요.|다음에 실행될 줄은?|메모리|출력|균형 완료|한계 반응물: {name}|남은 양|명중|이 실험을 불러올 수 없어요.',
  ru: 'Почините сломанный опыт|Что-то сломано. Какая часть?|Исправлено.|Какая строка выполнится следующей?|Память|Вывод|Уравнено|Лимитирующий реагент: {name}|Остаток|В цель|Не удалось загрузить этот опыт.',
  id: 'Perbaiki lab yang rusak|Ada yang rusak. Bagian mana?|Sudah diperbaiki.|Baris mana yang jalan berikutnya?|Memori|Keluaran|Setara|Pereaksi pembatas: {name}|Sisa|Tepat sasaran|Lab ini tidak bisa dimuat.',
};
const word = (key: string): string => ROWS[pageLocale()].split('|')[WORDS.indexOf(key)];

// Sits on the kit's `.dk-lab` card and its `--dk-*` tokens, so every skin and theme applies.
const CSS = `
didactum-lab svg{display:block;width:100%;height:auto;margin-inline:auto}
svg.dkx-lab-stage{max-width:40rem}
didactum-lab .dkx-stat:empty{display:none}
didactum-lab table.dkx-lab-tally{display:table;width:auto;margin:.8rem auto 0;font-variant-numeric:tabular-nums}
didactum-lab input[type=range]{width:100%;min-height:2.75rem;accent-color:var(--dk-accent)}
.dkx-lab-code,.dkx-lab-stage,.dkx-lab-formulas,.dkx-lab-memory,.dkx-lab-out,.dkx-lab-species{direction:ltr;unicode-bidi:isolate}
.dkx-lab-part{min-height:2.75rem;padding:.3rem .6rem;border:1px solid transparent;border-radius:8px;background:none;color:var(--dk-fg);font:inherit;font-weight:400;text-align:start}
.dkx-lab-part:disabled{opacity:1;cursor:default}
didactum-lab[data-hunting] button[data-part]{border:1px dashed var(--dk-line);cursor:pointer}
didactum-lab .is-wrong{text-decoration:line-through;opacity:.6}
.dkx-lab-code{display:grid;margin:0;padding:0;list-style:none;font-family:ui-monospace,monospace;font-size:.9rem}
.dkx-lab-code button{width:100%;white-space:pre-wrap;overflow-wrap:anywhere}
.dkx-lab-code [aria-current]{background:var(--dk-bg);border-inline-start:3px solid var(--dk-accent);font-weight:700}
.dkx-lab-columns{display:flex;flex-wrap:wrap;gap:1rem}
.dkx-lab-columns>*{flex:1 1 15rem;min-width:0}
.dkx-lab-memory table{display:table;width:auto;font-variant-numeric:tabular-nums}
.dkx-lab-changed td:last-child{font-weight:700;color:var(--dk-accent)}
.dkx-lab-cell{display:inline-block;min-width:2rem;padding:.2rem .4rem;border:1px solid var(--dk-line);text-align:center}
.dkx-lab-out{white-space:pre-wrap}
.dkx-lab-path{fill:none;stroke:var(--dk-muted);stroke-width:2;stroke-dasharray:4 4;vector-effect:non-scaling-stroke}
.dkx-lab-species{display:flex;flex-wrap:wrap;align-items:center;justify-content:center;gap:.5rem;font-size:1.2rem}
.dkx-lab-step{min-width:2.75rem;min-height:2.75rem;padding:0}
.dkx-lab-node rect{fill:var(--dk-bg);stroke:var(--dk-line)}
didactum-lab[data-hunting] .dkx-lab-node{cursor:pointer}
didactum-lab[data-hunting] .dkx-lab-node rect{stroke:var(--dk-accent);stroke-dasharray:4 3}
.dkx-lab-node text,.dkx-lab-label{fill:var(--dk-fg);font-size:12px}
.dkx-lab-node .dkx-lab-value{font-size:16px;font-weight:700;font-variant-numeric:tabular-nums}
.dkx-lab-edge{stroke:var(--dk-muted);fill:none}
`;

type Child = Node | string;

function h(tag: string, attrs: Record<string, string | number> = {}, ...kids: Child[]): HTMLElement {
  const node = document.createElement(tag);
  for (const [k, v] of Object.entries(attrs)) node.setAttribute(k, String(v));
  node.append(...kids);
  return node;
}

function s(tag: string, attrs: Record<string, string | number> = {}, ...kids: Child[]): SVGElement {
  const node = document.createElementNS('http://www.w3.org/2000/svg', tag);
  for (const [k, v] of Object.entries(attrs)) node.setAttribute(k, String(v));
  node.append(...kids);
  return node;
}

const btn = (label: string, cls: string, fn?: () => void, attrs: Record<string, string | number> = {}): HTMLButtonElement => {
  const node = h('button', { type: 'button', class: cls, ...attrs }, label) as HTMLButtonElement;
  if (fn) node.addEventListener('click', fn);
  return node;
};

const fmt = (v: number): string => (Number.isFinite(v) ? String(Number(v.toFixed(Math.abs(v) < 10 ? 2 : 1))) : '—');

const need = (ok: unknown, message: string): void => {
  if (!ok) throw new Error(message);
};

interface Fault {
  part: string;
  with: string;
  why?: string;
  steps?: Step[];
}

/** What the shell hands a lab type, and what the type hands back. */
interface Context {
  spec: any;
  faults: Fault[];
  saved: any;
  save: (value: unknown) => void;
  grade: (correct: number, total: number) => void;
  hunting: () => boolean;
  say: (message: string, good?: boolean) => void;
  cleanup: (fn: () => void) => void;
}

interface Lab {
  body: HTMLElement;
  /** Ids a fault may name; the matching elements carry `data-part`. */
  parts: string[];
  /** Breaks the lab with `fault`, or repairs it with `null`, and redraws. */
  set: (fault: Fault | null) => void;
}

/** A labelled range input that shows its value. */
function slider(name: string, label: Child[], min: number, max: number, value: number, onInput: (v: number) => void): HTMLElement {
  const out = h('output', {}, fmt(value));
  const input = h('input', { type: 'range', min, max, step: (max - min) / 200 || 1, 'data-name': name }) as HTMLInputElement;
  input.value = String(value);
  input.addEventListener('input', () => {
    out.textContent = fmt(Number(input.value));
    onInput(Number(input.value));
  });
  return h('label', { class: 'dkx-slider' }, ...label, ' ', out, input);
}

/* ---- physics ---- */

function physics({ spec, faults, saved, save, hunting, cleanup }: Context): Lab {
  const params = Object.entries<any>(spec.params ?? {}).map(([name, p]) => {
    need(/^[A-Za-z_]\w*$/.test(name) && !isReservedName(name) && name !== 't' && name !== 'y', `parameter "${name}" is reserved`);
    const min = Number(p.min ?? 0);
    const max = Number(p.max ?? 10);
    need(Number.isFinite(min) && max > min, `parameter "${name}" needs min < max`);
    const start = Number(saved?.[name] ?? p.value ?? min);
    return { name, label: String(p.label ?? name), min, max, value: Math.min(Math.max(start, min), max) };
  });
  const names = ['t', 'y', ...params.map((p) => p.name)];
  const compile = (source: unknown): Compiled => compileExpression(String(source ?? ''), names);
  const readouts: { label: string; expr: string }[] = spec.readouts ?? [];
  const sources = new Map<string, string>([
    ['x', String(spec.x ?? '')],
    ['y', String(spec.y ?? '')],
    ...readouts.map((r) => [String(r.label), String(r.expr)] as [string, string]),
  ]);
  const compiled = new Map([...sources].map(([k, v]) => [k, compile(v)]));
  const broken = new Map(faults.filter((f) => sources.has(f.part)).map((f) => [f, compile(f.with)]));
  const duration = compile(spec.duration ?? 4);

  const scope: Scope = Object.fromEntries(params.map((p) => [p.name, p.value]));
  let fault: Fault | null = null;
  let t = 0;
  let raf = 0;
  const run = (part: string, at: Scope): number => (fault?.part === part ? broken.get(fault)! : compiled.get(part)!)(at);
  const length = (): number => Math.min(Math.max(duration({ ...scope, t: 0, x: 0, y: 0 }) || 0, 0.01), 1e4);
  const point = (time: number): Scope => {
    const at: Scope = { ...scope, t: time, x: 0, y: 0 };
    at.x = run('x', at);
    at.y = run('y', at);
    return at;
  };
  const path = (): Scope[] => {
    const end = length();
    return Array.from({ length: 121 }, (_, i) => point((end * i) / 120)).filter((p) => Number.isFinite(p.x) && Number.isFinite(p.y));
  };

  // The frame is fixed once, so a slider visibly changes the flight instead of the scale.
  const target = spec.target ? { x: Number(spec.target.x), y: Number(spec.target.y), r: Math.abs(Number(spec.target.r)) || 1 } : null;
  let view: number[] = Array.isArray(spec.view) ? spec.view.map(Number) : [];
  if (view.length !== 4) {
    const rim = target ? [-1, 1].map((d) => ({ x: target.x + d * target.r, y: target.y + d * target.r })) : [];
    const seen = [...path(), ...rim, { x: 0, y: 0 }];
    const xs = seen.map((p) => p.x);
    const ys = seen.map((p) => p.y);
    const [x0, x1, y0, y1] = [Math.min(...xs), Math.max(...xs), Math.min(...ys), Math.max(...ys)];
    const px = (x1 - x0) * 0.2 || 1;
    const py = (y1 - y0) * 0.2 || 1;
    view = [x0 - px, x1 + px, y0 - py, y1 + py];
    // Metres against metres keep their true shape; wildly different axes keep their own scales.
    const [w, ht] = [view[1] - view[0], view[3] - view[2]];
    const skew = w / ht / (480 / 260);
    if (skew > 1 && skew < 6) view[3] = view[2] + ht * skew;
    else if (skew < 1 && skew > 1 / 6) view[1] = view[0] + w / skew;
  }
  const [x0, x1, y0, y1] = view;
  need(x1 > x0 && y1 > y0, 'view is [xmin, xmax, ymin, ymax]');
  const W = 480;
  const H = 260;
  const sx = (x: number) => ((x - x0) / (x1 - x0)) * W;
  const sy = (y: number) => H - ((y - y0) / (y1 - y0)) * H;

  const trail = s('path', { class: 'dkx-lab-path' });
  const dot = s('circle', { class: 'dkx-point', r: 7 });
  const goal = target
    ? s('ellipse', { class: 'dkx-target', cx: sx(target.x), cy: sy(target.y), rx: (target.r / (x1 - x0)) * W, ry: (target.r / (y1 - y0)) * H })
    : null;
  const ground = s('line', { class: 'dkx-axis', x1: 0, x2: W, y1: sy(0), y2: sy(0) });
  const stage = s('svg', { viewBox: `0 0 ${W} ${H}`, class: 'dkx-lab-stage', role: 'img', 'aria-label': `y = ${sources.get('y')}` }, ground, trail, dot);
  if (goal) stage.insertBefore(goal, trail);

  const outputs = readouts.map(() => h('span', { class: 'dkx-stat dkx-lab-readout' }));
  const hit = h('span', { class: 'dkx-stat dkx-right', 'aria-live': 'polite' });
  const formulas = h('div', { class: 'dkx-lab-formulas dkx-row' });
  const scrub = h('input', { type: 'range', class: 'dkx-lab-time', min: 0, max: 1000, step: 1, value: 0, 'aria-label': 't' }) as HTMLInputElement;

  const frame = () => {
    const at = point(t * length());
    dot.setAttribute('cx', String(sx(at.x) || 0));
    dot.setAttribute('cy', String(sy(at.y) || 0));
    readouts.forEach((r, i) => (outputs[i].textContent = `${r.label} ${fmt(run(String(r.label), at))}`));
    scrub.value = String(Math.round(t * 1000));
  };
  const draw = () => {
    const flight = path();
    trail.setAttribute('d', flight.map((p, i) => `${i ? 'L' : 'M'}${sx(p.x).toFixed(1)} ${sy(p.y).toFixed(1)}`).join(''));
    const onTarget = !!target && flight.some((p) => Math.hypot(p.x - target.x, p.y - target.y) <= target.r);
    goal?.classList.toggle('dkx-hit', onTarget);
    hit.textContent = onTarget ? word('target') : '';
    formulas.replaceChildren(
      ...[...sources].map(([part, source]) =>
        btn(`${part} = ${fault?.part === part ? fault.with : source}`, 'dkx-lab-part', undefined, { 'data-part': part, ...(hunting() ? {} : { disabled: '' }) }),
      ),
    );
    frame();
  };

  const stop = () => {
    cancelAnimationFrame(raf);
    raf = 0;
    play.textContent = '▶';
    play.setAttribute('aria-label', 'Play');
  };
  const play = btn('▶', 'dk-button dkx-lab-step', () => {
    if (raf) return stop();
    if (window.matchMedia?.('(prefers-reduced-motion: reduce)')?.matches) {
      t = 1;
      return frame();
    }
    if (t >= 1) t = 0;
    let last = performance.now();
    const tick = (now: number) => {
      t = Math.min(t + Math.max(0, now - last) / 1000 / Math.min(length(), 8), 1);
      last = now;
      frame();
      if (t < 1) raf = requestAnimationFrame(tick);
      else stop();
    };
    play.textContent = '⏸';
    play.setAttribute('aria-label', 'Pause');
    raf = requestAnimationFrame(tick);
  }, { 'aria-label': 'Play' });
  cleanup(stop);
  scrub.addEventListener('input', () => {
    stop();
    t = Number(scrub.value) / 1000;
    frame();
  });

  const sliders = params.map((p) =>
    slider(p.name, [p.label], p.min, p.max, p.value, (v) => {
      scope[p.name] = v;
      save(Object.fromEntries(params.map((q) => [q.name, scope[q.name]])));
      sdk()?.reportStageContext?.({ params: Object.fromEntries(params.map((q) => [q.name, scope[q.name]])) });
      draw();
    }),
  );
  const body = h(
    'div',
    {},
    stage as unknown as HTMLElement,
    h('div', { class: 'dkx-player-bar' }, play, scrub),
    ...sliders,
    h('div', { class: 'dkx-row' }, ...outputs, hit),
    formulas,
  );
  draw();
  return {
    body,
    parts: [...sources.keys()],
    set: (next) => {
      stop();
      fault = next;
      t = 0;
      draw();
    },
  };
}

/* ---- trace ---- */

interface Step {
  line: number;
  vars?: Record<string, unknown>;
  heap?: Record<string, unknown>;
  out?: string;
}

/** `"@id"` points into the heap; everything else reads as it would in code. */
const show = (v: unknown): string => (typeof v === 'string' && v.startsWith('@') ? `→ ${v.slice(1)}` : JSON.stringify(v));

function trace({ spec, faults, saved, save, grade, hunting, say }: Context): Lab {
  const code: string[] = (spec.code ?? []).map(String);
  need(code.length, 'trace needs "code" lines');
  const check = (steps: unknown): Step[] => {
    need(Array.isArray(steps) && steps.length, 'trace needs "steps"');
    (steps as Step[]).forEach((step, i) => need(code[step?.line - 1] !== undefined, `step ${i + 1} needs a "line" of the code`));
    return steps as Step[];
  };
  const steps = check(spec.steps);
  faults.forEach((f) => f.steps && check(f.steps));

  let fault: Fault | null = null;
  // -1 is before the first line has run.
  let at = Number.isInteger(saved) ? Math.min(Math.max(saved, -1), steps.length - 1) : -1;
  const asked = new Map<number, boolean>();
  let reported = false;
  const run = (): Step[] => fault?.steps ?? steps;

  const list = h('ol', { class: 'dkx-lab-code' });
  const memory = h('div', { class: 'dkx-lab-memory' });
  const output = h('pre', { class: 'dkx-lab-out' });
  const prompt = h('p', { class: 'dkx-count' });
  const count = h('span', { class: 'dkx-count' });
  const prev = btn(kitText('previous'), 'dk-button dk-quiet', () => go(at - 1));
  const next = btn(kitText('next'), 'dk-button', () => {
    say('');
    go(at + 1);
  });

  const predict = (line: number, button: HTMLElement) => {
    const coming = run()[at + 1];
    if (hunting() || !coming) return;
    const right = coming.line === line;
    if (!asked.has(at + 1)) asked.set(at + 1, right);
    say(kitText(right ? 'correct' : 'notQuite'), right);
    if (right) go(at + 1);
    else button.classList.add('is-wrong');
  };

  const draw = () => {
    const now = run()[at];
    const before = run()[at - 1]?.vars ?? {};
    const ended = at >= run().length - 1;
    list.replaceChildren(
      ...code.map((text, i) => {
        const line = i + 1;
        const button = btn(fault?.part === String(line) ? fault.with : text, 'dkx-lab-part', undefined, { 'data-part': line });
        if (now?.line === line) button.setAttribute('aria-current', 'step');
        button.disabled = !hunting() && ended;
        button.addEventListener('click', () => predict(line, button));
        return h('li', {}, button);
      }),
    );
    const rows = Object.entries(now?.vars ?? {}).map(([name, value]) =>
      h('tr', JSON.stringify(before[name]) !== JSON.stringify(value) ? { class: 'dkx-lab-changed' } : {}, h('th', {}, name), h('td', {}, show(value))),
    );
    const heap = Object.entries(now?.heap ?? {}).map(([id, value]) => {
      const cells =
        value && typeof value === 'object'
          ? Object.entries(value).map(([k, v]) => h('span', { class: 'dkx-lab-cell' }, Array.isArray(value) ? show(v) : `${k}: ${show(v)}`))
          : [h('span', { class: 'dkx-lab-cell' }, show(value))];
      return h('p', {}, `${id} `, ...cells);
    });
    memory.replaceChildren(h('strong', {}, word('memory')), h('table', {}, ...rows), ...heap);
    const printed = now?.out ?? '';
    output.textContent = printed;
    output.hidden = !printed;
    output.setAttribute('aria-label', word('output'));
    prompt.textContent = hunting() || ended ? '' : word('predict');
    count.textContent = kitText('step', { n: `${at + 1}/${run().length}` });
    prev.disabled = at < 0;
    next.disabled = ended;
  };

  const go = (index: number) => {
    at = Math.min(Math.max(index, -1), run().length - 1);
    if (!fault) {
      save(at);
      sdk()?.reportStageContext?.({ step: at + 1, stepCount: steps.length });
      if (at === steps.length - 1 && asked.size && !reported) {
        reported = true;
        grade([...asked.values()].filter(Boolean).length, asked.size);
      }
    }
    if (at < 0) {
      asked.clear();
      reported = false;
    }
    draw();
  };

  const body = h(
    'div',
    {},
    prompt,
    h('div', { class: 'dkx-lab-columns' }, list, h('div', {}, memory, output)),
    h('div', { class: 'dkx-row' }, prev, count, next),
  );
  draw();
  return {
    body,
    parts: code.map((_, i) => String(i + 1)),
    set: (value) => {
      // A fault is hunted from the point where its line has had its effect.
      const resume = fault ? at : null;
      fault = value;
      if (value) {
        const first = run().findIndex((step) => String(step.line) === value.part);
        at = first < 0 ? run().length - 1 : first;
      } else if (resume !== null) at = Math.min(resume, steps.length - 1);
      draw();
    },
  };
}

/* ---- reaction ---- */

/** Atoms in a formula: groups, hydrates (`CuSO4·5H2O`), state marks and `^` charges. */
export function atoms(formula: string): Map<string, number> {
  const total = new Map<string, number>();
  const clean = formula.replace(/\((?:s|l|g|aq)\)|\^.*$|[+-]+$|\s/g, '');
  for (const piece of clean.split(/[·.*]/)) {
    const [, times = '', body = ''] = /^(\d*)(.*)$/.exec(piece)!;
    const stack: Map<string, number>[] = [new Map()];
    const add = (into: Map<string, number>, el: string, n: number) => into.set(el, (into.get(el) ?? 0) + n);
    const token = /([A-Z][a-z]?)(\d*)|([([])|([)\]])(\d*)/y;
    while (token.lastIndex < body.length) {
      const m = token.exec(body);
      need(m, `cannot read the formula "${formula}"`);
      const [, el, n, open, close, k] = m!;
      if (el) add(stack[stack.length - 1], el, Number(n || 1));
      else if (open) stack.push(new Map());
      else if (close) {
        need(stack.length > 1, `unbalanced brackets in "${formula}"`);
        for (const [inner, v] of stack.pop()!) add(stack[stack.length - 1], inner, v * Number(k || 1));
      }
    }
    need(stack.length === 1 && stack[0].size, `cannot read the formula "${formula}"`);
    for (const [el, v] of stack[0]) add(total, el, v * Number(times || 1));
  }
  return total;
}

const pretty = (formula: string): Child[] =>
  formula.split(/(?<=[A-Za-z)\]])(\d+)/).map((bit, i) => (i % 2 ? h('sub', {}, bit) : bit));

function reaction({ spec, faults, saved, save, grade, hunting }: Context): Lab {
  const left: string[] = (spec.reactants ?? []).map(String);
  const right: string[] = (spec.products ?? []).map(String);
  need(left.length && right.length, 'reaction needs "reactants" and "products"');
  const species = [...left, ...right];
  need(new Set(species).size === species.length, 'each species appears once');
  species.forEach(atoms);
  faults.forEach((f) => atoms(f.with));
  const coef = species.map((_, i) => (Number.isInteger(saved?.[i]) ? Math.min(Math.max(saved[i], 1), 12) : 1));
  const stock: Record<string, number> | null = spec.available ? { ...spec.available } : null;
  let fault: Fault | null = null;
  let reported = false;

  const equation = h('div', { class: 'dkx-lab-species' });
  const tally = h('table', { class: 'dkx-lab-tally' });
  const verdict = h('p', { class: 'dkx-summary dkx-right', 'aria-live': 'polite' });
  const result = h('p', { class: 'dkx-lab-yield dkx-count' });
  const name = (f: string): string => (fault?.part === f ? fault.with : f);

  const draw = () => {
    const term = (f: string, i: number) => {
      const step = (by: number) => {
        coef[i] += by;
        save(coef);
        draw();
        if (verdict.textContent && !hunting() && !reported) {
          reported = true;
          grade(1, 1);
        }
        equation.querySelector<HTMLElement>(`[aria-label="${f} ${by > 0 ? '+' : ''}${by}"]`)?.focus();
      };
      const control = (by: number) => {
        const b = btn(by > 0 ? '+' : '−', 'dk-button dk-quiet dkx-lab-step', () => step(by), { 'aria-label': `${f} ${by > 0 ? '+' : ''}${by}` });
        b.disabled = coef[i] + by < 1 || coef[i] + by > 12;
        return b;
      };
      const label = btn('', 'dkx-lab-part', undefined, { 'data-part': f, ...(hunting() ? {} : { disabled: '' }) });
      label.append(...pretty(name(f)));
      return h('span', {}, control(-1), h('strong', {}, ` ${coef[i]} `), control(1), label);
    };
    const side = (list: string[], offset: number): Child[] =>
      list.flatMap((f, i) => [...(i ? ['+'] : []), term(f, i + offset)]);
    equation.replaceChildren(...side(left, 0), h('span', {}, '→'), ...side(right, left.length));

    const sum = (list: string[], offset: number) => {
      const out = new Map<string, number>();
      list.forEach((f, i) => atoms(name(f)).forEach((n, el) => out.set(el, (out.get(el) ?? 0) + n * coef[i + offset])));
      return out;
    };
    const [a, b] = [sum(left, 0), sum(right, left.length)];
    const elements = [...new Set([...a.keys(), ...b.keys()])];
    tally.replaceChildren(
      ...elements.map((el) => {
        const same = a.get(el) === b.get(el);
        return h(
          'tr',
          {},
          h('th', {}, el),
          h('td', {}, String(a.get(el) ?? 0)),
          h('td', { class: same ? 'dkx-right' : 'dkx-wrong' }, same ? '=' : '≠'),
          h('td', {}, String(b.get(el) ?? 0)),
        );
      }),
    );
    const balanced = elements.every((el) => a.get(el) === b.get(el));
    verdict.textContent = balanced ? word('balanced') : '';
    result.replaceChildren();
    if (balanced && stock && !fault) {
      const amount = (f: string) => Math.max(0, Number(stock[f]) || 0);
      const extent = Math.min(...left.map((f, i) => amount(f) / coef[i]));
      const limiting = left.find((f, i) => amount(f) / coef[i] === extent)!;
      const made = right.map((f, i) => `${f} ${fmt(extent * coef[left.length + i])}`);
      const spare = left
        .map((f, i) => [f, amount(f) - extent * coef[i]] as const)
        .filter(([, n]) => n > 1e-9)
        .map(([f, n]) => `${word('left')}: ${f} ${fmt(n)}`);
      result.append(h('strong', {}, word('limiting').replace('{name}', limiting)), h('br'), [...made, ...spare].join(' · '));
    }
  };

  const supply = stock
    ? left.map((f) =>
        slider(f, pretty(f), 0, Math.max(12, Number(stock[f]) || 0), Number(stock[f]) || 0, (v) => {
          stock[f] = v;
          draw();
        }),
      )
    : [];
  const body = h('div', {}, equation, tally, verdict, ...supply, result);
  draw();
  return {
    body,
    parts: species,
    set: (value) => {
      fault = value;
      draw();
    },
  };
}

/* ---- nodes ---- */

interface NodeSpec {
  id: string;
  label: string;
  expr: string | null;
  min: number;
  max: number;
  value: number;
}

function nodes({ spec, faults, saved, save, hunting }: Context): Lab {
  const all: NodeSpec[] = (spec.nodes ?? []).map((n: any) => ({
    id: String(n.id),
    label: String(n.label ?? n.id),
    expr: n.expr === undefined ? null : String(n.expr),
    min: Number(n.min ?? 0),
    max: Number(n.max ?? 10),
    value: Number(saved?.[n.id] ?? n.value ?? n.min ?? 0),
  }));
  const ids = all.map((n) => n.id);
  need(all.length && new Set(ids).size === ids.length, 'nodes need unique ids');
  ids.forEach((id) => need(/^[A-Za-z_]\w*$/.test(id) && !isReservedName(id), `node id "${id}" is reserved`));
  const byId = new Map(all.map((n) => [n.id, n]));
  const rule = (expr: string) => ({
    run: compileExpression(expr, ids),
    from: [...new Set(expr.match(/[A-Za-z_]\w*/g) ?? [])].filter((id) => byId.has(id)),
  });
  const rules = new Map(all.filter((n) => n.expr !== null).map((n) => [n.id, rule(n.expr!)]));
  const broken = new Map(faults.filter((f) => byId.has(f.part)).map((f) => [f, rule(f.with)]));
  let fault: Fault | null = null;
  const ruleOf = (id: string) => (fault?.part === id ? broken.get(fault) : rules.get(id));

  /** Each node's column (longest path to it) and value, in dependency order. */
  const solve = () => {
    const done = new Map<string, { depth: number; value: number }>();
    const visit = (id: string, open: Set<string>): { depth: number; value: number } => {
      const known = done.get(id);
      if (known) return known;
      need(!open.has(id), `"${id}" depends on itself`);
      open.add(id);
      const r = ruleOf(id);
      const inputs = (r?.from ?? []).map((from) => [from, visit(from, open)] as const);
      const out = {
        depth: inputs.length ? Math.max(...inputs.map(([, v]) => v.depth)) + 1 : 0,
        value: r ? r.run(Object.fromEntries(inputs.map(([from, v]) => [from, v.value]))) : byId.get(id)!.value,
      };
      open.delete(id);
      done.set(id, out);
      return out;
    };
    ids.forEach((id) => visit(id, new Set()));
    return done;
  };
  // A rule that loops must fail at load, the sabotaged ones too.
  for (const f of [...broken.keys(), null]) {
    fault = f;
    solve();
  }

  const stage = s('svg', { class: 'dkx-lab-stage' });
  const draw = () => {
    const solved = solve();
    const columns: string[][] = [];
    ids.forEach((id) => (columns[solved.get(id)!.depth] ??= []).push(id));
    const rows = Math.max(...columns.map((c) => c.length));
    const W = columns.length * 170 - 40;
    const H = rows * 74;
    const place = new Map<string, [number, number]>();
    columns.forEach((column, x) => column.forEach((id, y) => place.set(id, [x * 170, ((H - column.length * 74) / 2) + y * 74 + 8])));
    const edges = ids.flatMap((id) =>
      (ruleOf(id)?.from ?? []).map((from) => {
        const [ax, ay] = place.get(from)!;
        const [bx, by] = place.get(id)!;
        return s('path', { class: 'dkx-lab-edge', d: `M${ax + 130} ${ay + 28}C${ax + 150} ${ay + 28} ${bx - 20} ${by + 28} ${bx} ${by + 28}m-6 -4l6 4l-6 4` });
      }),
    );
    const boxes = ids.map((id) => {
      const [x, y] = place.get(id)!;
      const n = byId.get(id)!;
      const value = fmt(solved.get(id)!.value);
      const attrs: Record<string, string | number> = { class: 'dkx-lab-node', 'data-part': id, transform: `translate(${x} ${y})` };
      if (hunting()) Object.assign(attrs, { role: 'button', tabindex: 0, 'aria-label': `${n.label} ${value}` });
      return s(
        'g',
        attrs,
        s('rect', { width: 130, height: 56, rx: 8 }),
        s('text', { x: 65, y: 20, 'text-anchor': 'middle' }, n.label.length > 20 ? `${n.label.slice(0, 19)}…` : n.label),
        s('text', { class: 'dkx-lab-value', x: 65, y: 43, 'text-anchor': 'middle' }, value),
      );
    });
    stage.setAttribute('viewBox', `-4 0 ${W + 8} ${H + 4}`);
    stage.style.maxWidth = `${(W + 8) * 1.4}px`;
    stage.replaceChildren(...edges, ...boxes);
  };
  const onKey = (e: KeyboardEvent) => {
    const node = (e.target as Element).closest('.dkx-lab-node');
    if (!node || !hunting() || (e.key !== 'Enter' && e.key !== ' ')) return;
    e.preventDefault();
    node.dispatchEvent(new MouseEvent('click', { bubbles: true }));
  };
  stage.addEventListener('keydown', onKey as EventListener);

  const sliders = all
    .filter((n) => n.expr === null && n.max > n.min)
    .map((n) =>
      slider(n.id, [n.label], n.min, n.max, n.value, (v) => {
        n.value = v;
        const values = Object.fromEntries(all.filter((m) => m.expr === null).map((m) => [m.id, m.value]));
        save(values);
        sdk()?.reportStageContext?.({ params: values });
        draw();
      }),
    );
  const body = h('div', {}, stage as unknown as HTMLElement, ...sliders);
  draw();
  return {
    body,
    parts: ids,
    set: (value) => {
      fault = value;
      draw();
    },
  };
}

/* ---- shell ---- */

const TYPES: Record<string, (context: Context) => Lab> = { physics, trace, reaction, nodes };

function mountLab(host: HTMLElement, cleanup: (fn: () => void) => void): void {
  const raw = host.getAttribute('data-lab') ?? host.querySelector(':scope > script[type="application/json"]')?.textContent;
  const spec = JSON.parse(raw || 'null');
  need(spec && typeof spec === 'object', 'needs a JSON object in a child <script type="application/json">');
  const type = host.getAttribute('type') ?? spec.type;
  need(Object.prototype.hasOwnProperty.call(TYPES, type), 'type must be physics, trace, reaction or nodes');
  const faults: Fault[] = (Array.isArray(spec.sabotage) ? spec.sabotage : spec.sabotage ? [spec.sabotage] : []).map((f: any) => ({
    ...f,
    part: String(f?.part),
    with: String(f?.with ?? ''),
  }));

  const position = [...document.querySelectorAll(host.localName)].indexOf(host);
  const key = position > 0 ? `lab-${position + 1}` : 'lab';
  const concept = host.getAttribute('data-concept') ?? String(spec.concept ?? '');
  const grade = (correct: number, total: number) => {
    sdk()
      ?.reportProgress?.({
        kind: 'quiz_submit',
        score: correct / total,
        correctCount: correct,
        totalCount: total,
        missedConcepts: correct < total && concept ? [concept] : [],
      })
      ?.catch?.(() => {});
  };

  const status = h('p', { class: 'dkx-feedback dkx-summary', 'aria-live': 'polite' });
  const say = (message: string, good?: boolean) => {
    status.textContent = message;
    status.classList.toggle('dkx-right', good === true);
    status.classList.toggle('dkx-wrong', good === false);
  };
  let fault: Fault | null = null;
  const lab = TYPES[type]({
    spec,
    faults,
    saved: sdk()?.store?.get(key),
    save: (value) => sdk()?.store?.set(key, value),
    grade,
    hunting: () => fault !== null,
    say,
    cleanup,
  });
  faults.forEach((f) => need(lab.parts.includes(f.part) && f.with, `sabotage needs "part" (one of ${lab.parts.join(', ')}) and "with"`));

  let round = 0;
  let misses = 0;
  const wreck = btn(word('fix'), 'dk-button dk-quiet', () => {
    fault = faults[round++ % faults.length];
    misses = 0;
    wreck.hidden = true;
    host.setAttribute('data-hunting', '');
    lab.set(fault);
    say(word('broken'));
  });
  // Every type marks its suspects with `data-part`; one listener judges the accusation.
  const accuse = (event: Event) => {
    const suspect = (event.target as Element).closest('[data-part]');
    // Redrawing on repair detaches the target; a second look would judge a stale click.
    if (!fault || !suspect) return;
    if (suspect.getAttribute('data-part') !== fault.part) {
      misses++;
      suspect.classList.add('is-wrong');
      say(kitText('notQuite'), false);
      return;
    }
    const why = String(fault.why ?? '');
    fault = null;
    wreck.hidden = false;
    host.removeAttribute('data-hunting');
    lab.set(null);
    say(why ? `${word('fixed')} ${why}` : word('fixed'), true);
    grade(misses ? 0 : 1, 1);
  };
  host.addEventListener('click', accuse);

  if (!document.querySelector('style[data-didactum-labs]')) {
    document.head.append(h('style', { 'data-didactum-labs': '' }, CSS));
  }
  host.classList.add('dk-lab', 'dk-wide');
  const title = spec.title ? [h('h3', {}, String(spec.title))] : [];
  host.replaceChildren(...title, lab.body, status, ...(faults.length ? [h('div', { class: 'dkx-row' }, wreck)] : []));
}

const onReady = (fn: () => void) =>
  document.readyState === 'loading' ? document.addEventListener('DOMContentLoaded', fn, { once: true }) : fn();

if (!customElements.get('didactum-lab')) {
  customElements.define(
    'didactum-lab',
    class extends HTMLElement {
      private started = false;
      private cleanups: (() => void)[] = [];

      connectedCallback(): void {
        onReady(() => {
          if (this.started || !this.isConnected) return;
          this.started = true;
          try {
            mountLab(this, (fn) => this.cleanups.push(fn));
          } catch (err) {
            this.replaceChildren(h('p', { class: 'callout warning', role: 'alert' }, word('failed')));
            sdk()?.reportFault?.(`didactum-lab: ${err instanceof Error ? err.message : err}`);
          }
        });
      }

      disconnectedCallback(): void {
        // Only motion needs stopping: listeners live on the lab's own subtree.
        this.cleanups.forEach((fn) => fn());
      }
    },
  );
}
