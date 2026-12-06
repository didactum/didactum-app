/**
 * Offline Study Kit: custom elements explainers use without writing their own scripts.
 * Works without the SDK too (exported standalone pages), just without reporting.
 */
import { BRAND } from './brand.generated.js';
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

const setAttrs = (node: Element, attrs: Record<string, string>) => {
  for (const [name, value] of Object.entries(attrs)) node.setAttribute(name, value);
};

function h(tag: string, attrs: Record<string, string> = {}, ...children: Child[]): HTMLElement {
  const node = document.createElement(tag);
  setAttrs(node, attrs);
  node.append(...children);
  return node;
}

const button = (label: string, className: string, onClick?: () => void): HTMLButtonElement => {
  const node = h('button', { type: 'button', class: className }, label) as HTMLButtonElement;
  if (onClick) node.addEventListener('click', onClick);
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

const observeSize = (el: Element, fn: () => void): (() => void) => {
  if (typeof ResizeObserver === 'function') {
    const ro = new ResizeObserver(fn);
    ro.observe(el);
    return () => ro.disconnect();
  }
  window.addEventListener('resize', fn);
  return () => window.removeEventListener('resize', fn);
};

const isIdle = (target: EventTarget | null): boolean =>
  target === document.body || target === document.documentElement;

const clamp = (v: number, lo: number, hi: number): number => Math.min(Math.max(v, lo), hi);

const storeSlot = (el: Element, base: string, len: number): [string, number] => {
  const pos = [...document.querySelectorAll(el.localName)].indexOf(el);
  const key = pos > 0 ? `${base}-${pos + 1}` : base;
  const saved = sdk()?.store?.get(key);
  return [key, Number.isInteger(saved) ? clamp(saved as number, 0, len - 1) : 0];
};

const onReady = (fn: () => void) =>
  document.readyState === 'loading' ? document.addEventListener('DOMContentLoaded', fn, { once: true }) : fn();

abstract class KitElement extends HTMLElement {
  private started = false;

  connectedCallback(): void {
    // While parsing, the children are not there yet.
    onReady(() => {
      if (this.started || !this.isConnected) return;
      this.started = true;
      try {
        this.build();
      } catch (err) {
        const message = `${this.localName}: ${err instanceof Error ? err.message : err}`;
        this.replaceChildren(h('p', { class: 'callout warning', role: 'alert' }, message));
        sdk()?.reportFault?.(message);
      }
    });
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
  return [...host.querySelectorAll(':scope > question')].map((node) => {
    const choices = [...node.querySelectorAll(':scope > choice, :scope > option, :scope > li')];
    const marked = choices.findIndex((c) => c.hasAttribute('correct') || c.hasAttribute('data-correct'));
    const promptNode = node.querySelector(':scope > prompt, :scope > p, :scope > q');
    const own = [...node.childNodes]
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
    // With nothing focused, the keys drive the first deck on the page (a slideshow owns them).
    if (isIdle(event.target) && document.querySelector(this.localName) === this && !this.closest('didactum-deck')) this.onKey?.(event);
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
      items = [...this.querySelectorAll(':scope > card')].map((node) => {
        const field = (k: string) => text(node.querySelector(`:scope > ${k}`)) || (attrOf(node, k) ?? '');
        return { front: field('front'), back: field('back'), hint: field('hint') };
      });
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
    const steps = [
      ...this.querySelectorAll<HTMLElement>(':scope > section, :scope > [data-title], :scope > article, :scope > step'),
    ];
    if (!steps.length) throw new Error('needs <section> children');
    const stepTitle = (step: HTMLElement, index: number) =>
      attrOf(step, 'data-title', 'title') || kitText('step', { n: index + 1 });
    const [key, initial] = storeSlot(this, 'step', steps.length);
    let current = initial;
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
      const next = clamp(index, 0, steps.length - 1);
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
    const formula = attrOf(this, 'data-fn', 'fn') ?? '';
    const parameters = readParameters(
      attrOf(this, 'data-params', 'params') ??
        this.querySelector(':scope > script[type="application/json"]')?.textContent ??
        null,
    );
    const fn: Compiled = compileExpression(
      formula,
      parameters.map((p) => p.name),
    );
    // `data-xmin` is canonical; a bare `xmin` is what models write.
    const read = (name: string) => attrOf(this, `data-${name}`, name);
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

      const axisY = clamp(py(0), 0, HEIGHT);
      const axisX = clamp(px(0), 0, WIDTH);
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

/* ---- slideshow ---- */

// Presentation engine distilled from slideshow-skill by Eduardo De Bastiani (MIT License,
// Copyright (c) 2026, github.com/eduardo-de-bastiani/slideshow-skill): one logical state
// (slide + manual build), `#slide.build` addresses, a proportionally scaled reference stage,
// and clicker-safe keys.

const NEXT = ['ArrowRight', 'ArrowDown', ' ', 'PageDown'];
const PREV = ['ArrowLeft', 'ArrowUp', 'PageUp'];
const WIDGETS = 'didactum-quiz,didactum-flashcards,didactum-stepper,didactum-plot,didactum-perspectives';
// Clicks and Space on these belong to them, never to the deck.
const OWN = `a,button,input,select,textarea,label,summary,[contenteditable],${WIDGETS}`;

const DECK_CMD_EVENT = `${BRAND.MSG_PREFIX}deck_cmd`;
const STEP_SETTLE_MS = 500;

class Deck extends KitElement {
  private onKey: ((event: KeyboardEvent) => void) | null = null;
  private onHash: (() => void) | null = null;
  private onCmd: ((action: string) => void) | null = null;
  private reportTimer: ReturnType<typeof setTimeout> | null = null;
  private cleanFit: (() => void) | null = null;
  private onDocKey = (event: KeyboardEvent) => {
    const target = event.target as Element;
    if (this.contains(target) || (isIdle(target) && this.owner())) this.onKey?.(event);
  };
  private hashed = () => this.onHash?.();
  private onDeckCmd = (event: Event) => {
    if (this.owner()) this.onCmd?.((event as CustomEvent<string>).detail);
  };

  /** The first deck on the page owns the address bar and idle keys. */
  private owner(): boolean {
    return document.querySelector(this.localName) === this;
  }

  override connectedCallback(): void {
    super.connectedCallback();
    document.addEventListener('keydown', this.onDocKey);
    window.addEventListener('hashchange', this.hashed);
    window.addEventListener(DECK_CMD_EVENT, this.onDeckCmd);
  }

  disconnectedCallback(): void {
    document.removeEventListener('keydown', this.onDocKey);
    window.removeEventListener('hashchange', this.hashed);
    window.removeEventListener(DECK_CMD_EVENT, this.onDeckCmd);
    if (this.reportTimer) {
      clearTimeout(this.reportTimer);
      this.reportTimer = null;
    }
    this.cleanFit?.();
    this.cleanFit = null;
    if (this.owner()) sdk()?.reportDeckState?.(null);
  }

  protected build(): void {
    const slides = [...this.querySelectorAll<HTMLElement>(':scope > didactum-slide')];
    const n = slides.length;
    if (!n) throw new Error('needs <didactum-slide> children');
    const [rw, rh] = (this.getAttribute('ratio') ?? '').split(':').map(Number);
    const H = 720;
    const W = rw > 0 && rh > 0 ? Math.round((H * rw) / rh) : 1280;
    const level = (el: Element) => Number(el.getAttribute('data-build')) || 0;
    const steps = slides.map((s) => Math.max(0, ...[...s.querySelectorAll('[data-build]')].map(level)));
    const title = (s: HTMLElement, k: number) =>
      s.dataset.title || text(s.querySelector('h1,h2,h3')) || kitText('step', { n: k + 1 });

    const stage = h('div', { class: 'dk-stage' });
    stage.append(...slides);
    // Keep the W x H reference stage centered at exact W x H on every viewport.
    const fit = () => {
      const w = this.clientWidth;
      const v = this.clientHeight;
      if (!w || !v) return;
      const scale = Math.min(w / W, v / H);
      this.style.setProperty('--stage-scale', String(scale));
      stage.style.width = `${W}px`;
      stage.style.transform = `translate(${(w - W * scale) / 2}px,${(v - H * scale) / 2}px) scale(${scale})`;
    };
    const count = h('span', { 'aria-live': 'polite' });
    const bar = h('div', { class: 'dk-bar' });
    const notes = h('div', { class: 'dk-notes' });
    const grid = h('div', { class: 'dk-grid' });
    notes.hidden = grid.hidden = true;
    const icon = (glyph: string, label: string, act: () => void) => {
      const node = button(glyph, '', act);
      setAttrs(node, { 'aria-label': label, title: label });
      return node;
    };
    const expand = (on?: boolean) => {
      this.classList.toggle('is-expanded', on);
      fit();
    };
    const full = () => {
      if (this.classList.contains('is-expanded')) return expand(false);
      if (document.fullscreenElement) return void document.exitFullscreen?.()?.catch?.(() => {});
      try {
        const p = this.requestFullscreen?.();
        if (p?.catch) p.catch(() => expand(true));
        else if (!p) expand(true);
      } catch {
        expand(true);
      }
    };
    const askSlide = () => {
      const slideTitle = title(slides[at], at);
      sdk()
        ?.askTutor?.(`Explain slide ${at + 1}: "${slideTitle}"`, {
          slideIndex: at,
          slideCount: n,
          slideTitle,
        })
        ?.catch?.(() => {});
    };
    const askBtn = icon('✦', 'Ask Tutor about this slide', askSlide);
    askBtn.className = 'dk-ask';
    this.replaceChildren(
      stage,
      notes,
      grid,
      bar,
      h(
        'div',
        { class: 'dk-hud' },
        count,
        askBtn,
        icon('▦', 'Overview (G)', () => overview(grid.hidden)),
        icon('✎', 'Notes (N)', () => (notes.hidden = !notes.hidden)),
        icon('⛶', 'Fullscreen (F)', full),
      ),
    );
    setAttrs(this, { role: 'region', 'aria-roledescription': 'slideshow' });
    this.tabIndex = -1;

    let at = 0;
    let step = 0;
    const seen = new Set<number>();
    const scheduleStepReport = (slideIdx: number) => {
      if (this.reportTimer) clearTimeout(this.reportTimer);
      this.reportTimer = setTimeout(() => {
        this.reportTimer = null;
        if (!seen.has(slideIdx)) {
          seen.add(slideIdx);
          report({ kind: 'step_complete', step: slideIdx + 1, total: n });
        }
      }, STEP_SETTLE_MS);
    };
    const show = (slide: number, build: number) => {
      const moved = slide !== at;
      at = clamp(slide, 0, n - 1);
      step = clamp(build, 0, steps[at]);
      slides.forEach((s, k) => {
        s.classList.toggle('is-active', k === at);
        s.setAttribute('aria-label', `${k + 1} / ${n}: ${title(s, k)}`);
      });
      // Future builds keep their room but stay out of sight, focus and assistive tech.
      slides[at].querySelectorAll('[data-build]').forEach((el) => {
        const on = level(el) <= step;
        el.classList.toggle('dk-in', on);
        el.toggleAttribute('inert', !on);
        el.setAttribute('aria-hidden', String(!on));
      });
      count.textContent = `${at + 1} / ${n}`;
      bar.style.width = `${((at + 1) / n) * 100}%`;
      const aside = slides[at].querySelector('[data-notes]');
      const slideTitle = title(slides[at], at);
      const noteText = text(aside);
      notes.replaceChildren(...(aside ? [...aside.childNodes].map((c) => c.cloneNode(true)) : ['—']));
      if (this.owner()) {
        try {
          history.replaceState(null, '', `#${at + 1}${step ? `.${step}` : ''}`);
        } catch {
          // Sandboxed frames may refuse history access; navigation still works.
        }
        sdk()?.reportDeckState?.({
          slideIndex: at,
          slideCount: n,
          buildStep: step,
          buildCount: steps[at],
          title: slideTitle,
          notes: noteText,
        });
      }
      if (moved) sdk()?.store?.set('deck', at);
      scheduleStepReport(at);
    };
    const next = () => (step < steps[at] ? show(at, step + 1) : at < n - 1 && show(at + 1, 0));
    const prev = () => (step > 0 ? show(at, step - 1) : at > 0 && show(at - 1, steps[at - 1]));
    this.onCmd = (a) =>
      ({
        next,
        prev,
        overview: () => overview(grid.hidden),
        notes: () => (notes.hidden = !notes.hidden),
      } as Record<string, () => unknown>)[a]?.();
    const parse = (hash: string): [number, number] | null => {
      const m = /^#(\d+)(?:\.(\d+))?$/.exec(hash);
      if (m) return +m[1] >= 1 && +m[1] <= n ? [+m[1] - 1, +(m[2] ?? 0)] : null;
      const k = slides.findIndex((s) => hash && s.dataset.slideId === decodeURIComponent(hash.slice(1)));
      return k < 0 ? null : [k, 0];
    };

    const overview = (open: boolean) => {
      grid.hidden = !open;
      if (!open) return;
      grid.replaceChildren(
        ...slides.map((s, k) => {
          // A settled, inert copy: widgets become placeholders and ids stay unique.
          const copy = s.cloneNode(true) as HTMLElement;
          copy.querySelectorAll('script,[data-notes]').forEach((el) => el.remove());
          copy.querySelectorAll(WIDGETS).forEach((el) => el.replaceWith(h('div', { class: 'dk-ph' })));
          copy.querySelectorAll('[id]').forEach((el) => el.removeAttribute('id'));
          copy.classList.add('is-active');
          copy.style.cssText = `width:${W}px;transform:scale(${192 / W})`;
          const mini = h('span', { class: 'dk-mini', style: `aspect-ratio:${W}/${H}` }, copy);
          const thumb = button('', 'dk-thumb', () => {
            overview(false);
            show(k, 0);
            this.focus({ preventScroll: true });
          });
          thumb.append(mini, `${k + 1}. ${title(s, k)}`);
          if (k === at) thumb.setAttribute('aria-current', 'true');
          return thumb;
        }),
      );
      grid.querySelector<HTMLElement>('[aria-current]')?.focus();
    };

    this.onKey = (event) => {
      const target = event.target as Element;
      if (event.defaultPrevented || event.metaKey || event.ctrlKey || event.altKey) return;
      if (target.closest('input,textarea,select,[contenteditable]')) return;
      const key = event.key;
      // A focused control turns Space into its own click.
      if (key === ' ' && target.closest(OWN)) return;
      const forward = NEXT.includes(key);
      let act: (() => unknown) | null = null;
      const k = key.toLowerCase();
      if (forward || PREV.includes(key)) act = event.repeat ? () => {} : forward ? next : prev;
      else if (key === 'Home') act = () => show(0, 0);
      else if (key === 'End') act = () => show(n - 1, steps[n - 1]);
      else if (key === 'Escape' && (!grid.hidden || !notes.hidden || this.classList.contains('is-expanded')))
        act = () => (!grid.hidden || !notes.hidden ? (grid.hidden = notes.hidden = true) : expand(false));
      else if (k === 'g') act = () => overview(grid.hidden);
      else if (k === 'n') act = () => (notes.hidden = !notes.hidden);
      else if (k === 'f') act = full;
      if (!act) return;
      event.preventDefault();
      act();
    };
    this.onHash = () => {
      const wanted = this.owner() && parse(location.hash);
      if (wanted && (wanted[0] !== at || wanted[1] !== step)) show(...wanted);
    };

    // Plain clicks on the slide advance; the left fifth steps back. Controls keep their clicks.
    stage.addEventListener('click', (event) => {
      const target = event.target as Element;
      if (event.button || event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) return;
      if (target.closest(OWN) || String(window.getSelection?.() ?? '')) return;
      this.focus({ preventScroll: true });
      const box = stage.getBoundingClientRect();
      if (event.clientX - box.left < box.width / 5) prev();
      else next();
    });
    let x0 = 0;
    stage.addEventListener('touchstart', (event) => (x0 = event.touches[0].clientX), { passive: true });
    stage.addEventListener('touchend', (event) => {
      const dx = event.changedTouches[0].clientX - x0;
      if (Math.abs(dx) > 40) (dx < 0 ? next : prev)();
    });

    stage.style.height = `${H}px`;
    this.cleanFit = observeSize(this, fit);
    fit();

    const saved = sdk()?.store?.get('deck');
    at = -1;
    show(...((this.owner() && parse(location.hash)) || [Number.isInteger(saved) ? saved : 0, 0]));
  }
}

/* ---- perspectives ---- */

let perspSeq = 0;

class Perspectives extends KitElement {
  protected build(): void {
    const panels = [
      ...this.querySelectorAll<HTMLElement>(':scope > section, :scope > [data-title], :scope > article, :scope > [data-label]'),
    ];
    if (!panels.length) throw new Error('needs <section> children');
    const uid = `dkp-${++perspSeq}`;
    let [key, current] = storeSlot(this, 'persp', panels.length);

    const tabs = panels.map((panel, i) => {
      const label = attrOf(panel, 'data-label', 'data-title', 'title') || kitText('step', { n: i + 1 });
      const tid = `${uid}t${i}`;
      const pid = (panel.id ||= `${uid}p${i}`);
      setAttrs(panel, { role: 'tabpanel', 'aria-labelledby': tid });
      const tab = button(label, 'dk-persp-tab', () => show(i, false));
      setAttrs(tab, { id: tid, role: 'tab', 'aria-controls': pid });
      return tab;
    });

    const show = (index: number, focusTab: boolean) => {
      const next = clamp(index, 0, panels.length - 1);
      const changed = next !== current;
      current = next;
      panels.forEach((panel, i) => {
        const on = i === current;
        panel.hidden = !on;
        tabs[i].setAttribute('aria-selected', String(on));
        tabs[i].tabIndex = on ? 0 : -1;
      });
      if (changed) {
        sdk()?.store?.set(key, current);
        window.dispatchEvent(new Event('resize'));
      }
      if (focusTab) tabs[current].focus();
    };

    const bar = h('div', { class: 'dk-persp-tabs', role: 'tablist' }, ...tabs);
    bar.addEventListener('keydown', (e) => {
      const n = panels.length;
      const d = e.key === 'ArrowRight' ? 1 : e.key === 'ArrowLeft' ? -1 : 0;
      const next = d ? (current + d + n) % n : e.key === 'Home' ? 0 : e.key === 'End' ? n - 1 : -1;
      if (next < 0) return;
      e.preventDefault();
      show(next, true);
    });

    this.prepend(bar);
    show(current, false);
  }
}

/* ---- animate ---- */

interface AnimateState {
  t: number;
  dt: number;
  w: number;
  h: number;
  progress: number;
  colors: Record<string, string>;
  playing: boolean;
}

interface AnimateOptions {
  duration?: number;
  loop?: boolean;
  autoplay?: boolean;
  reducedMotionT?: number;
  player?: HTMLElement | string;
  captions?: { at: number; text: string }[];
}

interface AnimateHandle {
  play(): void;
  pause(): void;
  seek(t: number): void;
  setSpeed(s: number): void;
  destroy(): void;
}

const TOKENS = 'bg surface fg muted accent good bad line'.split(' ');
const SPEEDS = [0.5, 1, 2];

function animate(
  canvas: HTMLCanvasElement,
  draw: (ctx: CanvasRenderingContext2D, state: AnimateState) => void,
  opts: AnimateOptions = {},
): AnimateHandle {
  const ctx = canvas.getContext('2d');
  const dur = Math.max(0, opts.duration || 0);
  const loop = opts.loop ?? true;
  const reduced = Boolean(window.matchMedia?.('(prefers-reduced-motion: reduce)')?.matches);
  const captions = [...(opts.captions ?? [])].sort((a, b) => a.at - b.at);

  const initW = canvas.width || 600;
  const initH = canvas.height || 360;
  let cw = initW;
  let ch = initH;
  let t = reduced ? (opts.reducedMotionT ?? dur * 0.65) : 0;
  let speed = 1;
  let playing = false;
  let destroyed = !ctx;
  let raf = 0;
  let last: number | null = null;
  let lastCap = '';
  const cleanups: (() => void)[] = [];
  const on = (el: EventTarget, ev: string, fn: EventListener) => {
    el.addEventListener(ev, fn);
    cleanups.push(() => el.removeEventListener(ev, fn));
  };

  const size = () => {
    const dpr = Math.min(window.devicePixelRatio || 1, 3);
    const r = canvas.getBoundingClientRect();
    cw = Math.max(1, Math.round(r.width || canvas.clientWidth || initW));
    ch = Math.max(1, Math.round(r.height || canvas.clientHeight || initH));
    const bw = Math.round(cw * dpr);
    const bh = Math.round(ch * dpr);
    if (canvas.width !== bw || canvas.height !== bh) {
      canvas.width = bw;
      canvas.height = bh;
    }
    ctx!.setTransform?.(dpr, 0, 0, dpr, 0, 0);
  };

  let playBtn: HTMLButtonElement | null = null;
  let scrubber: HTMLInputElement | null = null;
  let speedBtn: HTMLButtonElement | null = null;
  let captionEl: HTMLElement | null = null;

  const syncUi = () => {
    if (playBtn) {
      playBtn.textContent = playing ? '⏸' : '▶';
      playBtn.setAttribute('aria-label', playing ? 'Pause' : 'Play');
    }
    if (scrubber) scrubber.value = String(t);
    if (speedBtn) speedBtn.textContent = `${speed}×`;
    if (captionEl) {
      let next = '';
      for (const c of captions) if (c.at <= t) next = c.text;
      if (next !== lastCap) captionEl.textContent = lastCap = next;
    }
  };

  const render = (dt: number) => {
    if (destroyed) return;
    const cs = getComputedStyle(canvas);
    const rs = getComputedStyle(document.documentElement);
    const colors: Record<string, string> = {};
    for (const k of TOKENS) {
      const p = `--dk-${k}`;
      colors[k] = (cs.getPropertyValue(p) || rs.getPropertyValue(p)).trim();
    }
    draw(ctx!, { t, dt, w: cw, h: ch, progress: dur ? clamp(t / dur, 0, 1) : 0, colors, playing });
    syncUi();
  };

  const tick = (now: number) => {
    raf = 0;
    if (!playing || destroyed) return;
    const dt = (last === null ? 0 : clamp((now - last) / 1000, 0, 0.1)) * speed;
    last = now;
    t += dt;
    if (dur && t >= dur) loop ? (t %= dur) : ((t = dur), (playing = false));
    render(dt);
    if (playing) raf = requestAnimationFrame(tick);
  };

  const play = () => {
    if (destroyed || playing) return;
    if (dur && !loop && t >= dur) t = 0;
    playing = true;
    last = null;
    syncUi();
    raf = requestAnimationFrame(tick);
  };

  const pause = () => {
    playing = false;
    if (raf) cancelAnimationFrame(raf);
    raf = 0;
    syncUi();
  };

  const seek = (target: number) => {
    if (destroyed) return;
    t = clamp(target, 0, dur || 1e9);
    last = null;
    render(0);
  };

  const setSpeed = (s: number) => {
    if (destroyed) return;
    speed = s > 0 && Number.isFinite(s) ? s : 1;
    syncUi();
  };

  if (ctx) {
    const host =
      typeof opts.player === 'string'
        ? document.querySelector<HTMLElement>(opts.player)
        : (opts.player ?? canvas.closest<HTMLElement>('.dk-player'));
    if (host) {
      const add = <T extends HTMLElement>(el: T): T => {
        host.append(el);
        cleanups.push(() => el.remove());
        return el;
      };
      captionEl =
        host.querySelector('.dk-caption') ??
        (captions.length ? add(h('p', { class: 'dk-caption', 'aria-live': 'polite' })) : null);
      let bar = host.querySelector<HTMLElement>('.dk-player-bar');
      if (bar) {
        [playBtn = null, speedBtn = null] = bar.querySelectorAll('button');
        scrubber = bar.querySelector('input');
      } else {
        playBtn = button('', 'dk-button dk-quiet');
        speedBtn = button('', 'dk-button dk-quiet');
        speedBtn.setAttribute('aria-label', 'Speed');
        bar = add(h('div', { class: 'dk-player-bar' }, playBtn));
        if (dur) {
          scrubber = h('input', {
            type: 'range',
            min: '0',
            max: String(dur),
            step: 'any',
            'aria-label': 'Timeline',
          }) as HTMLInputElement;
          bar.append(scrubber);
        }
        bar.append(speedBtn);
      }
      if (playBtn) on(playBtn, 'click', () => (playing ? pause() : play()));
      if (scrubber) on(scrubber, 'input', () => seek(Number(scrubber!.value)));
      if (speedBtn) on(speedBtn, 'click', () => setSpeed(SPEEDS[(SPEEDS.indexOf(speed) + 1) % 3]));
    }

    on(document, 'visibilitychange', () => {
      if (document.hidden && playing) pause();
    });
    cleanups.push(
      observeSize(canvas, () => {
        size();
        render(0);
      }),
    );
    const mo = new MutationObserver(() => render(0));
    mo.observe(document.documentElement, { attributes: true });
    cleanups.push(() => mo.disconnect());

    size();
    playing = !reduced && (opts.autoplay ?? true) && !document.hidden;
    render(0);
    if (playing) raf = requestAnimationFrame(tick);
  }

  const destroy = () => {
    if (destroyed) return;
    destroyed = true;
    pause();
    cleanups.splice(0).forEach((fn) => fn());
  };

  return { play, pause, seek, setSpeed, destroy };
}

/* ---- registration ---- */

for (const [name, element] of [
  ['didactum-quiz', Quiz],
  ['didactum-flashcards', Flashcards],
  ['didactum-stepper', Stepper],
  ['didactum-plot', Plot],
  ['didactum-deck', Deck],
  ['didactum-perspectives', Perspectives],
] as const) {
  if (!customElements.get(name)) customElements.define(name, element);
}

Object.defineProperty(window, 'DidactumKit', {
  value: Object.freeze({ renderMath, animate }),
  configurable: true,
});

// `math` is a common class name: leave an element that wraps its own markup alone.
onReady(() =>
  document.querySelectorAll('.math, [data-math]').forEach((node) => {
    if (node.childElementCount === 0) renderMath(node);
  }),
);
