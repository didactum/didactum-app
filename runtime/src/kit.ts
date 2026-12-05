/**
 * Offline Study Kit: custom elements explainers use without writing their own scripts.
 * Works without the SDK too (exported standalone pages), just without reporting.
 */
import { compileExpression, isReservedName, type Compiled, type Scope } from './expression.js';
import { kitText } from './i18n.js';
import { appendRichText, renderMath } from './math.js';
import type { DidactumSdk, ProgressReport } from './types.js';

const sdk = (): Partial<DidactumSdk> | undefined => (window as any).Didactum;

function report(progress: ProgressReport): void {
  // A missing or slow host must not turn into an "unhandled rejection" glitch.
  sdk()?.reportProgress?.(progress)?.catch?.(() => {});
}

type Child = Node | string;

function h(tag: string, attrs: Record<string, string> = {}, ...children: Child[]): HTMLElement {
  const node = document.createElement(tag);
  for (const [name, value] of Object.entries(attrs)) node.setAttribute(name, value);
  node.append(...children);
  return node;
}

const button = (label: string, className: string, onClick: () => void): HTMLButtonElement => {
  const node = h('button', { type: 'button', class: className }, label) as HTMLButtonElement;
  node.addEventListener('click', onClick);
  return node;
};

const rich = (tag: string, className: string, text: string): HTMLElement => {
  const node = h(tag, { class: className });
  appendRichText(node, text);
  return node;
};

/** The JSON text an element carries: in `data-<attr>` or a child JSON script. */
function readRaw(host: Element, attr: string): string | null {
  const raw =
    host.getAttribute(attr) ??
    host.querySelector(':scope > script[type="application/json"]')?.textContent;
  return raw && raw.trim() ? raw : null;
}

/**
 * The items an element carries: a bare JSON array, or an object wrapping one under any of
 * `wrapperKeys` (models love `{"questions":[...]}`). Empty when the element carries no data,
 * so the caller can fall back to inline markup.
 */
function readItems(host: Element, attr: string, wrapperKeys: readonly string[]): any[] {
  const raw = readRaw(host, attr);
  if (!raw) return [];
  let data: any = JSON.parse(raw);
  if (data && typeof data === 'object' && !Array.isArray(data)) {
    const key = wrapperKeys.find((k) => Array.isArray(data[k]));
    if (key) data = data[key];
  }
  if (!Array.isArray(data)) throw new Error('expected a JSON array');
  return data;
}

const text = (node: Element | null | undefined): string => node?.textContent?.trim() ?? '';
const attrOf = (node: Element, ...names: string[]): string | null => {
  for (const name of names) {
    const value = node.getAttribute(name);
    if (value !== null) return value;
  }
  return null;
};

abstract class KitElement extends HTMLElement {
  private started = false;

  connectedCallback(): void {
    const start = () => {
      if (this.started || !this.isConnected) return;
      this.started = true;
      try {
        this.build();
      } catch (err) {
        const message = `${this.localName}: ${err instanceof Error ? err.message : err}`;
        this.replaceChildren(h('p', { class: 'callout warning', role: 'alert' }, message));
        sdk()?.reportFault?.(message);
      }
    };
    // While parsing, the children are not there yet.
    if (document.readyState === 'loading') {
      document.addEventListener('DOMContentLoaded', start, { once: true });
    } else {
      start();
    }
  }

  protected abstract build(): void;
}

/* ---- quiz ---- */

interface Question {
  q: string;
  options: string[];
  answer: number;
  explanation: string;
  concept: string;
}

/** The index an `answer`-ish value points at: a 0-based number, option text, or a letter. */
function answerIndex(raw: unknown, options: string[]): number {
  if (typeof raw === 'number') return raw;
  const wanted = String(raw ?? '').trim();
  const byText = options.findIndex((o) => o.trim() === wanted);
  if (byText >= 0) return byText;
  if (/^\d+$/.test(wanted)) return Number(wanted);
  if (/^[A-Za-z]$/.test(wanted)) return wanted.toUpperCase().charCodeAt(0) - 65;
  return -1;
}

function toQuestion(raw: any, index: number): Question {
  const rawOptions = raw?.options ?? raw?.choices;
  const options = Array.isArray(rawOptions) ? rawOptions.map(String) : [];
  const prompt = raw?.q ?? raw?.prompt ?? raw?.question;
  const answer = answerIndex(raw?.answer ?? raw?.correctIndex ?? raw?.correct_index ?? raw?.correct, options);
  if (typeof prompt !== 'string' || options.length < 2 || !options[answer]) {
    throw new Error(`question ${index + 1} needs q, options and a matching answer`);
  }
  return {
    q: prompt,
    options,
    answer,
    explanation: String(raw.explanation ?? ''),
    concept: String(raw.concept ?? ''),
  };
}

/** `<question>` with `<choice>` children, for pages that wrote markup instead of JSON. */
function inlineQuestions(host: Element): any[] {
  return Array.from(host.querySelectorAll(':scope > question')).map((node) => {
    const choices = Array.from(node.querySelectorAll(':scope > choice, :scope > option, :scope > li'));
    const marked = choices.findIndex((c) => c.hasAttribute('correct') || c.hasAttribute('data-correct'));
    const promptNode = node.querySelector(':scope > prompt, :scope > p, :scope > q');
    const own = Array.from(node.childNodes)
      .filter((n) => n.nodeType === Node.TEXT_NODE)
      .map((n) => n.textContent ?? '')
      .join(' ')
      .trim();
    return {
      q: attrOf(node, 'data-q', 'prompt', 'q') ?? (text(promptNode) || own),
      options: choices.map((c) => text(c)),
      answer: marked >= 0 ? marked : (attrOf(node, 'data-answer', 'answer', 'correct') ?? ''),
      explanation:
        attrOf(node, 'data-explanation', 'explanation') ?? text(node.querySelector(':scope > explanation')),
      concept: attrOf(node, 'data-concept', 'concept') ?? '',
    };
  });
}

class Quiz extends KitElement {
  protected build(): void {
    let items = readItems(this, 'data-questions', ['questions', 'items']);
    if (!items.length) items = inlineQuestions(this);
    if (!items.length) throw new Error('no questions found');
    const questions = items.map(toQuestion);
    const render = () => {
      const missed: Question[] = [];
      let answered = 0;
      const summary = h('div', { class: 'dk-summary', 'aria-live': 'polite' });

      const finish = () => {
        const totalCount = questions.length;
        const correctCount = totalCount - missed.length;
        const score = correctCount / totalCount;
        summary.append(
          h('p', {}, kitText('scored', { correct: correctCount, total: totalCount, percent: Math.round(score * 100) })),
          button(kitText('tryAgain'), 'dk-button', render),
        );
        report({
          kind: 'quiz_submit',
          score,
          correctCount,
          totalCount,
          missedConcepts: [...new Set(missed.map((m) => m.concept).filter(Boolean))],
        });
      };

      const blocks = questions.map((question, index) => {
        const feedback = h('div', { class: 'dk-feedback', 'aria-live': 'polite' });
        const choices = question.options.map((option, choice) => {
          const node = button('', 'dk-option', () => {
            const right = choice === question.answer;
            for (const other of choices) other.disabled = true;
            node.classList.add(right ? 'is-correct' : 'is-wrong');
            choices[question.answer].classList.add('is-correct');
            const verdict = kitText(right ? 'correct' : 'notQuite');
            feedback.append(
              h('strong', {}, verdict),
              ' ',
              rich('span', '', question.explanation),
            );
            if (!right) missed.push(question);
            if (++answered === questions.length) finish();
          });
          appendRichText(node, option);
          return node;
        });
        return h(
          'div',
          { class: 'dk-question', role: 'group', 'aria-label': kitText('question', { n: index + 1 }) },
          rich('p', 'dk-prompt', question.q),
          ...choices,
          feedback,
        );
      });
      this.replaceChildren(...blocks, summary);
    };
    render();
  }
}

/* ---- flashcards ---- */

const RATINGS = ['again', 'hard', 'good', 'easy'] as const;

class Flashcards extends KitElement {
  private onKey: ((event: KeyboardEvent) => void) | null = null;
  private onBodyKey = (event: KeyboardEvent) => {
    // With nothing focused, the keys drive the first deck on the page.
    const idle = event.target === document.body || event.target === document.documentElement;
    if (idle && document.querySelector(this.localName) === this) this.onKey?.(event);
  };

  disconnectedCallback(): void {
    document.removeEventListener('keydown', this.onBodyKey);
  }

  override connectedCallback(): void {
    super.connectedCallback();
    document.addEventListener('keydown', this.onBodyKey);
  }

  protected build(): void {
    let items = readItems(this, 'data-cards', ['cards', 'flashcards', 'items']);
    if (!items.length) {
      items = Array.from(this.querySelectorAll(':scope > card')).map((node) => ({
        front: text(node.querySelector(':scope > front')) || (attrOf(node, 'front') ?? ''),
        back: text(node.querySelector(':scope > back')) || (attrOf(node, 'back') ?? ''),
        hint: text(node.querySelector(':scope > hint')) || (attrOf(node, 'hint') ?? ''),
      }));
    }
    if (!items.length) throw new Error('no cards found');
    const cards = items.map((raw: any, index) => {
      const front = raw?.front ?? raw?.question ?? raw?.term;
      const back = raw?.back ?? raw?.answer ?? raw?.definition;
      if (typeof front !== 'string' || typeof back !== 'string') {
        throw new Error(`card ${index + 1} needs front and back`);
      }
      return { id: String(raw.id ?? index), front, back, hint: String(raw.hint ?? '') };
    });
    let queue = [...cards];
    let flipped = false;
    let hinted = false;

    const flip = () => {
      flipped = !flipped;
      draw(true);
    };
    const rate = (rating: (typeof RATINGS)[number]) => {
      const card = queue.shift()!;
      report({ kind: 'flashcard_rate', cardId: card.id, front: card.front, rating });
      // A forgotten card comes round again in this session.
      if (rating === 'again') queue.push(card);
      flipped = hinted = false;
      draw(true);
    };

    const draw = (focus: boolean) => {
      const card = queue[0];
      if (!card) {
        const restart = button(kitText('reviewAgain'), 'dk-button', () => {
          queue = [...cards];
          draw(true);
        });
        this.replaceChildren(h('p', { class: 'dk-summary' }, kitText('deckComplete')), restart);
        if (focus) restart.focus();
        return;
      }
      const face = button('', 'dk-card', flip);
      face.setAttribute('data-side', flipped ? 'back' : 'front');
      face.append(rich('span', '', flipped ? card.back : card.front));

      const controls = h('div', { class: 'dk-row' });
      if (flipped) {
        controls.append(
          ...RATINGS.map((rating, i) => {
            const label = kitText(rating);
            const node = button(label, `dk-button dk-${rating}`, () => rate(rating));
            node.setAttribute('aria-keyshortcuts', String(i + 1));
            return node;
          }),
        );
      } else if (card.hint) {
        controls.append(
          hinted
            ? rich('p', 'dk-hint', card.hint)
            : button(kitText('showHint'), 'dk-button dk-quiet', () => {
                hinted = true;
                draw(true);
              }),
        );
      }
      const left = h('p', { class: 'dk-count' }, kitText('left', { n: queue.length }));
      this.replaceChildren(face, controls, left);
      if (focus) face.focus();
    };

    this.onKey = (event) => {
      if (event.metaKey || event.ctrlKey || event.altKey || !queue.length) return;
      const rating = RATINGS[Number(event.key) - 1];
      if (rating && flipped) {
        event.preventDefault();
        rate(rating);
      } else if (event.key === ' ' && !(event.target instanceof HTMLButtonElement)) {
        // A focused button already turns Space into a click.
        event.preventDefault();
        flip();
      }
    };
    this.addEventListener('keydown', this.onKey);
    this.tabIndex = -1;
    draw(false);
  }
}

/* ---- stepper ---- */

class Stepper extends KitElement {
  protected build(): void {
    const raw = readRaw(this, 'data-steps');
    if (raw) {
      // Steps given as data: [{ title, content }].
      for (const item of readItems(this, 'data-steps', ['steps', 'items'])) {
        const section = h('section', { 'data-title': String(item?.title ?? '') });
        appendRichText(section, String(item?.content ?? item?.html ?? item?.body ?? ''));
        this.append(section);
      }
    }
    const steps = Array.from(
      this.querySelectorAll<HTMLElement>(':scope > section, :scope > step, :scope > [data-title], :scope > article'),
    );
    if (!steps.length) throw new Error('needs <section> children');
    const stepTitle = (step: HTMLElement, index: number) =>
      step.dataset.title || step.getAttribute('title') || kitText('step', { n: index + 1 });
    const position = Array.from(document.querySelectorAll(this.localName)).indexOf(this);
    const key = position > 0 ? `step-${position + 1}` : 'step';
    const saved = sdk()?.store?.get(key);
    let current = Number.isInteger(saved) ? Math.min(Math.max(saved, 0), steps.length - 1) : 0;
    const done = new Set<number>();

    const title = h('h3', { class: 'dk-step-title', 'aria-live': 'polite' });
    const dots = steps.map((step, index) => {
      const dot = button('', 'dk-dot', () => show(index));
      dot.setAttribute('aria-label', stepTitle(step, index));
      return dot;
    });
    const back = button(kitText('previous'), 'dk-button dk-quiet', () => show(current - 1));
    const forward = button('', 'dk-button', () => {
      if (!done.has(current)) {
        done.add(current);
        report({ kind: 'step_complete', step: current + 1, total: steps.length });
      }
      show(current + 1);
    });

    const show = (index: number) => {
      const next = Math.min(Math.max(index, 0), steps.length - 1);
      if (next !== current) sdk()?.store?.set(key, next);
      current = next;
      steps.forEach((step, i) => (step.hidden = i !== current));
      dots.forEach((dot, i) => {
        if (i === current) dot.setAttribute('aria-current', 'step');
        else dot.removeAttribute('aria-current');
      });
      title.textContent = stepTitle(steps[current], current);
      back.disabled = current === 0;
      const last = current === steps.length - 1;
      forward.textContent = last ? kitText(done.has(current) ? 'done' : 'finish') : kitText('next');
      forward.disabled = last && done.has(current);
    };

    this.prepend(h('div', { class: 'dk-dots' }, ...dots), title);
    this.append(h('div', { class: 'dk-row' }, back, forward));
    show(current);
  }
}

/* ---- plot ---- */

interface Parameter {
  name: string;
  label: string;
  min: number;
  max: number;
  step: number;
  value: number;
}

const WIDTH = 400;
const HEIGHT = 260;
const SAMPLES = 320;

/** Models write numbers as strings; `""` and `null` are absent, not zero. */
const toNumber = (raw: unknown): number =>
  raw === undefined || raw === null || raw === '' ? NaN : Number(raw);

function readParameters(raw: string | null): Parameter[] {
  if (!raw || !raw.trim()) return [];
  const data = JSON.parse(raw);
  const list: any[] = Array.isArray(data)
    ? data
    : Object.entries(data).map(([name, v]) =>
        v !== null && typeof v === 'object' ? { name, ...(v as object) } : { name, value: v },
      );
  return list.map((p) => {
    const name = String(p.name);
    if (!/^[A-Za-z_]\w*$/.test(name) || isReservedName(name)) {
      throw new Error(`bad parameter name "${name}"`);
    }
    const given = toNumber(p.value ?? p.default);
    const value = Number.isFinite(given) ? given : 1;
    const lo = toNumber(p.min);
    const hi = toNumber(p.max);
    const min = Number.isFinite(lo) ? lo : Math.min(-10, value);
    const max = Number.isFinite(hi) ? hi : Math.max(10, value);
    const given_step = toNumber(p.step);
    const step = given_step > 0 ? given_step : (max - min) / 100 || 0.1;
    return { name, label: String(p.label ?? name), min, max, step, value };
  });
}

function svg(tag: string, attrs: Record<string, string | number>, text?: string): SVGElement {
  const node = document.createElementNS('http://www.w3.org/2000/svg', tag);
  for (const [name, value] of Object.entries(attrs)) node.setAttribute(name, String(value));
  if (text !== undefined) node.textContent = text;
  return node;
}

class Plot extends KitElement {
  protected build(): void {
    const formula = this.getAttribute('data-fn') ?? this.getAttribute('fn') ?? '';
    const parameters = readParameters(
      this.getAttribute('data-params') ??
        this.getAttribute('params') ??
        this.querySelector(':scope > script[type="application/json"]')?.textContent ??
        null,
    );
    const fn: Compiled = compileExpression(
      formula,
      parameters.map((p) => p.name),
    );
    // `data-xmin` is canonical; a bare `xmin` is what models write.
    const read = (name: string) => this.getAttribute(`data-${name}`) ?? this.getAttribute(name);
    const num = (name: string, fallback: number) => {
      const value = parseFloat(read(name) ?? '');
      return Number.isFinite(value) ? value : fallback;
    };
    const x0 = num('xmin', -10);
    const x1 = num('xmax', 10);
    if (!(x1 > x0)) throw new Error('xmax must exceed xmin');
    const scope: Scope = {};
    for (const p of parameters) scope[p.name] = p.value;
    let low = Infinity;
    let high = -Infinity;

    const chart = svg('svg', {
      viewBox: `0 0 ${WIDTH} ${HEIGHT}`,
      role: 'img',
      'aria-label': kitText('graphOf', { formula }),
    });

    const sample = (): number[] => {
      const ys: number[] = [];
      for (let i = 0; i <= SAMPLES; i++) {
        scope.x = x0 + ((x1 - x0) * i) / SAMPLES;
        ys.push(fn(scope));
      }
      return ys;
    };
    // The window only ever grows, so moving a slider visibly changes the curve.
    const include = (ys: number[]) => {
      const finite = ys.filter(Number.isFinite).sort((a, b) => a - b);
      if (!finite.length) return;
      // Ignore the extremes so one asymptote does not flatten everything else.
      low = Math.min(low, finite[Math.floor(finite.length * 0.02)]);
      high = Math.max(high, finite[Math.ceil(finite.length * 0.98) - 1]);
    };
    // Make room up front for where each slider can take the curve.
    for (const p of parameters) {
      for (const value of [p.min, p.max]) {
        scope[p.name] = value;
        include(sample());
      }
      scope[p.name] = p.value;
    }

    const draw = () => {
      const ys = sample();
      include(ys);
      let y0 = num('ymin', Number.isFinite(low) ? low : -1);
      let y1 = num('ymax', Number.isFinite(high) ? high : 1);
      const pad = (y1 - y0) * 0.08 || 1;
      if (read('ymin') === null) y0 -= pad;
      if (read('ymax') === null) y1 += pad;
      // A flat window (ymin === ymax) would divide by zero and draw NaN paths.
      if (!(y1 - y0 > 1e-9)) {
        const mid = Number.isFinite(y0) ? y0 : 0;
        y0 = mid - 1;
        y1 = mid + 1;
      }

      const px = (x: number) => ((x - x0) / (x1 - x0)) * WIDTH;
      const py = (y: number) => HEIGHT - ((y - y0) / (y1 - y0)) * HEIGHT;
      let path = '';
      let pen = false;
      ys.forEach((y, i) => {
        const far = !Number.isFinite(y) || y < y0 - (y1 - y0) || y > y1 + (y1 - y0);
        if (far) {
          pen = false;
          return;
        }
        path += `${pen ? 'L' : 'M'}${((i / SAMPLES) * WIDTH).toFixed(1)} ${py(y).toFixed(1)}`;
        pen = true;
      });

      const axisY = Math.min(Math.max(py(0), 0), HEIGHT);
      const axisX = Math.min(Math.max(px(0), 0), WIDTH);
      const label = (x: number, y: number, value: number, anchor: string) =>
        svg(
          'text',
          { x, y, class: 'dk-tick', 'text-anchor': anchor },
          String(+value.toPrecision(3)),
        );
      chart.replaceChildren(
        svg('line', { x1: 0, y1: axisY, x2: WIDTH, y2: axisY, class: 'dk-axis' }),
        svg('line', { x1: axisX, y1: 0, x2: axisX, y2: HEIGHT, class: 'dk-axis' }),
        svg('path', { d: path, class: 'dk-curve' }),
        label(4, HEIGHT - 4, x0, 'start'),
        label(WIDTH - 4, HEIGHT - 4, x1, 'end'),
        label(WIDTH / 2, 12, y1, 'middle'),
        label(WIDTH / 2, HEIGHT - 4, y0, 'middle'),
      );
    };

    const sliders = parameters.map((p) => {
      const shown = h('output', {}, String(p.value));
      const input = h('input', {
        type: 'range',
        min: String(p.min),
        max: String(p.max),
        step: String(p.step),
      }) as HTMLInputElement;
      input.value = String(p.value);
      input.addEventListener('input', () => {
        scope[p.name] = Number(input.value);
        shown.textContent = input.value;
        draw();
      });
      return h('label', { class: 'dk-slider' }, `${p.label} = `, shown, input);
    });

    draw();
    this.replaceChildren(h('p', { class: 'dk-count dk-formula' }, `y = ${formula}`), chart, ...sliders);
  }
}

/* ---- registration ---- */

for (const [name, element] of [
  ['didactum-quiz', Quiz],
  ['didactum-flashcards', Flashcards],
  ['didactum-stepper', Stepper],
  ['didactum-plot', Plot],
] as const) {
  if (!customElements.get(name)) customElements.define(name, element);
}

Object.defineProperty(window, 'DidactumKit', {
  value: Object.freeze({ renderMath }),
  configurable: true,
});

// `math` is a common class name: leave an element that wraps its own markup alone.
const renderAll = () =>
  document.querySelectorAll('.math, [data-math]').forEach((node) => {
    if (node.childElementCount === 0) renderMath(node);
  });
if (document.readyState === 'loading') {
  document.addEventListener('DOMContentLoaded', renderAll, { once: true });
} else {
  renderAll();
}
