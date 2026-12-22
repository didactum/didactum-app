/**
 * Offline Study Kit: custom elements explainers use without writing their own scripts.
 * Works without the SDK too (exported standalone pages), just without reporting.
 */
import * as BRAND from './brand.generated.js';
import { compileExpression, isReservedName, type Compiled, type Scope } from './expression.js';
import { kitText } from './i18n.js';
import { appendRichText, renderMath } from './math.js';
import { LAZY_ELEMENTS } from './protocol.generated.js';
import type { DidactumSdk, ProgressReport } from './types.js';

const sdk = (): Partial<DidactumSdk> | undefined => (window as any).Didactum;
const fin = Number.isFinite;
const isArr = Array.isArray;
const qs = <T extends Element = Element>(el: ParentNode, s: string): T | null => el.querySelector<T>(s);
const qsa = <T extends Element = Element>(el: ParentNode, s: string): T[] => [...el.querySelectorAll<T>(s)];
const hasMod = (e: KeyboardEvent | MouseEvent): boolean => e.metaKey || e.ctrlKey || e.altKey;
const isFirst = (el: Element): boolean => qs(document, el.localName) === el;
const on = (el: EventTarget, ev: string, fn: EventListener, opts?: AddEventListenerOptions): (() => void) => {
  el.addEventListener(ev, fn, opts);
  return () => el.removeEventListener(ev, fn, opts);
};

function report(progress: ProgressReport): void {
  // A missing or slow host must not turn into an "unhandled rejection" glitch.
  sdk()?.reportProgress?.(progress)?.catch?.(() => {});
}

const ask = (prompt: string, context?: Record<string, unknown>): void => {
  sdk()?.askTutor?.(prompt, context)?.catch?.(() => {});
};

type Child = Node | string;

const setAttrs = (node: Element, attrs: Record<string, string | number>) => {
  for (const [name, value] of Object.entries(attrs)) node.setAttribute(name, String(value));
};

function h(tag: string, attrs: Record<string, string | number> = {}, ...children: Child[]): HTMLElement {
  const node = document.createElement(tag);
  setAttrs(node, attrs);
  node.append(...children);
  return node;
}

const button = (
  label: string,
  className: string,
  onClick?: () => void,
  attrs?: Record<string, string | number>,
): HTMLButtonElement => {
  const node = h('button', { type: 'button', class: className, ...attrs }, label) as HTMLButtonElement;
  if (onClick) node.addEventListener('click', onClick);
  return node;
};

const rich = (tag: string, className: string, text: string): HTMLElement => {
  const node = h(tag, { class: className });
  appendRichText(node, text);
  return node;
};

/** The JSON text an element carries: in `data-<attr>` or a child JSON script. */
function readRaw(host: Element, ...attrs: string[]): string | null {
  const raw = attrOf(host, ...attrs) ?? qs(host, ':scope > script[type="application/json"]')?.textContent;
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
  if (data && typeof data === 'object' && !isArr(data)) {
    const key = wrapperKeys.find((k) => isArr(data[k]));
    if (key) data = data[key];
  }
  if (!isArr(data)) throw new Error('expected a JSON array');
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
  return on(window, 'resize', fn);
};

const isIdle = (target: EventTarget | null): boolean => target === document.body || target === document.documentElement;

const clamp = (v: number, lo: number, hi: number): number => Math.min(Math.max(v, lo), hi);

const store = () => sdk()?.store;
const storeSlot = (el: Element, base: string, len: number): [string, number] => {
  const pos = qsa(document, el.localName).indexOf(el);
  const key = pos > 0 ? `${base}-${pos + 1}` : base;
  let saved: unknown;
  try {
    saved = store()?.get(key);
  } catch {}
  return [key, Number.isInteger(saved) ? clamp(saved as number, 0, len - 1) : 0];
};
const bindKey = (host: HTMLElement, defer: (fn: Cleanup) => void, fn: (e: KeyboardEvent) => void, deck = false) =>
  defer(
    on(document, 'keydown', (e) => {
      const target = e.target as Element;
      if (host.contains(target) || (isIdle(target) && isFirst(host) && (deck || !host.closest('didactum-deck')))) {
        fn(e as KeyboardEvent);
      }
    }),
  );

const onReady = (fn: () => void) =>
  document.readyState === 'loading' ? document.addEventListener('DOMContentLoaded', fn, { once: true }) : fn();

const APPEARANCE_EVENT = `${BRAND.MSG_PREFIX}appearance`;

function observeAppearance(fn: () => void, defer: (fn: Cleanup) => void): void {
  if (typeof MutationObserver === 'function') {
    const mo = new MutationObserver(fn);
    mo.observe(document.documentElement, { attributes: true, attributeFilter: ['data-theme', 'data-skin'] });
    defer(() => mo.disconnect());
  }
  defer(on(window, APPEARANCE_EVENT, fn));
}

type Cleanup = () => void;
type KitMount = (host: HTMLElement, defer: (fn: Cleanup) => void) => void;

function defineKit(name: string, mount: KitMount): void {
  if (customElements.get(name)) return;
  customElements.define(
    name,
    class extends HTMLElement {
      private started = false;
      private cleanups: Cleanup[] = [];

      connectedCallback(): void {
        // While parsing, the children are not there yet.
        onReady(() => {
          if (this.started || !this.isConnected) return;
          this.started = true;
          try {
            mount(this, (fn) => this.cleanups.push(fn));
          } catch (err) {
            const message = `${this.localName}: ${err instanceof Error ? err.message : err}`;
            this.replaceChildren(h('p', { class: 'callout warning', role: 'alert' }, message));
            sdk()?.reportFault?.(message);
          }
        });
      }

      disconnectedCallback(): void {
        this.cleanups.splice(0).forEach((fn) => fn());
      }
    },
  );
}

/* ---- quiz ---- */

interface Question {
  q: string;
  options: string[];
  answer: number;
  explanation: string;
  concept: string;
}

/** The first non-empty string (or number) among `keys`: models mix key spellings. */
function firstText(raw: any, keys: readonly string[]): string | undefined {
  for (const key of keys) {
    const v = raw?.[key];
    const t = typeof v === 'string' || typeof v === 'number' ? String(v).trim() : '';
    if (t) return t;
  }
}

/** The index an `answer`-ish value points at: a 0-based number, option text, or a letter. */
function answerIndex(raw: unknown, options: string[]): number {
  if (typeof raw === 'number') return raw;
  const wanted = String(raw ?? '').trim();
  const byText = options.findIndex((o) => o.toLowerCase() === wanted.toLowerCase());
  return byText >= 0 ? byText : /^\d+$/.test(wanted) ? +wanted : /^[A-Za-z]$/.test(wanted) ? wanted.toUpperCase().charCodeAt(0) - 65 : -1;
}

function toQuestion(raw: any, index: number): Question {
  const rawOptions = raw?.options ?? raw?.choices ?? raw?.answers;
  const options = isArr(rawOptions) ? rawOptions.map((o) => firstText(o, ['text', 'label', 'value']) ?? String(o)) : [];
  const prompt = firstText(raw, ['q', 'prompt', 'question', 'text']);
  const key = ['answer', 'correctIndex', 'correct_index', 'correct', 'correctAnswer'].find((k) => raw?.[k] !== undefined);
  let answer = key ? answerIndex(raw[key], options) : -1;
  if (!options[answer]) answer = (rawOptions ?? []).findIndex((o: any) => o?.correct === true || o?.isCorrect === true);
  if (!prompt || options.length < 2 || !options[answer]) {
    throw new Error(`question ${index + 1} needs q, options and a matching answer`);
  }
  return { q: prompt, options, answer, explanation: firstText(raw, ['explanation', 'why']) ?? '', concept: firstText(raw, ['concept', 'topic']) ?? '' };
}

/** `<question>` with `<choice>` children, for pages that wrote markup instead of JSON. */
function inlineQuestions(host: Element): any[] {
  return qsa(host, ':scope > question').map((node) => {
    const choices = qsa(node, ':scope > choice, :scope > option, :scope > li');
    const marked = choices.findIndex((c) => c.hasAttribute('correct') || c.hasAttribute('data-correct'));
    const own = [...node.childNodes]
      .filter((n) => n.nodeType === Node.TEXT_NODE)
      .map((n) => n.textContent ?? '')
      .join(' ')
      .trim();
    return {
      q: attrOf(node, 'data-q', 'prompt', 'q') ?? (text(qs(node, ':scope > prompt, :scope > p, :scope > q')) || own),
      options: choices.map(text),
      answer: marked >= 0 ? marked : (attrOf(node, 'data-answer', 'answer', 'correct') ?? ''),
      explanation: attrOf(node, 'data-explanation', 'explanation') ?? text(qs(node, ':scope > explanation')),
      concept: attrOf(node, 'data-concept', 'concept') ?? '',
    };
  });
}

function buildQuiz(host: HTMLElement, defer: (fn: Cleanup) => void): void {
  let items = readItems(host, 'data-questions', ['questions', 'items', 'quiz']);
  if (!items.length) items = inlineQuestions(host);
  if (!items.length) throw new Error('no questions found');
  const questions = items.map(toQuestion);
  const [slot] = storeSlot(host, 'quiz', 1);
  const sig = JSON.stringify(questions.map((q) => [q.q, q.options, q.answer]));
  let hash = 0;
  for (let i = 0; i < sig.length; i++) hash = (Math.imul(hash, 31) + sig.charCodeAt(i)) | 0;
  const key = `${slot}-${(hash >>> 0).toString(36)}`;
  let choiceSets: HTMLButtonElement[][] = [];
  let finished = false;
  let picks: number[][] = questions.map(() => []);
  const render = (fresh: boolean) => {
    const missed: Question[] = [];
    const concepts = () => [...new Set(missed.map((m) => m.concept).filter(Boolean))];
    finished = false;
    sdk()?.reportStageContext?.({ missedConcepts: [] });
    let answered = 0;
    const summary = h('div', { class: 'dk-summary', 'aria-live': 'polite' });

    const finish = (live: boolean) => {
      finished = true;
      const totalCount = questions.length;
      const correctCount = totalCount - missed.length;
      const score = correctCount / totalCount;
      const missedConcepts = concepts();
      const actions = [button(kitText('tryAgain'), missed.length ? 'dk-button dk-quiet' : 'dk-button', () => render(true))];
      if (missed.length) {
        actions.push(
          button(kitText('reviewMissed'), 'dk-button dk-ask', () =>
            ask(`Review missed quiz questions: ${missed.map((m) => m.q).join('; ')}`, { missedConcepts }),
          ),
        );
      }
      summary.append(
        h('p', {}, kitText('scored', { correct: correctCount, total: totalCount, percent: Math.round(score * 100) })),
        h('div', { class: 'dk-row' }, ...actions),
      );
      if (live) {
        report({
          kind: 'quiz_submit',
          score,
          correctCount,
          totalCount,
          missedConcepts,
        });
      }
    };

    const feedbacks: HTMLElement[] = [];
    const choose = (index: number, choice: number, live: boolean) => {
      const question = questions[index];
      const choices = choiceSets[index];
      const node = choices[choice];
      const feedback = feedbacks[index];
      if (!node || node.disabled) return;
      if (live) {
        picks[index].push(choice);
        try {
          store()?.set(key, picks);
        } catch {}
      }
      const right = choice === question.answer;
      node.classList.add(right ? 'is-correct' : 'is-wrong');
      feedback.replaceChildren();
      if (!right) {
        // A wrong tap closes only that option; the learner reasons through the rest.
        node.disabled = true;
        feedback.append(h('strong', {}, kitText('notQuite')));
        if (!missed.includes(question)) {
          missed.push(question);
          sdk()?.reportStageContext?.({ missedConcepts: concepts() });
        }
        return;
      }
      for (const other of choices) other.disabled = true;
      feedback.append(h('strong', {}, kitText('correct')), ' ', rich('span', '', question.explanation));
      if (++answered === questions.length) finish(live);
    };

    const blocks = questions.map((question, index) => {
      const feedback = h('div', { class: 'dk-feedback', 'aria-live': 'polite' });
      feedbacks.push(feedback);
      const choices = question.options.map((option, choice) => {
        const node = button('', 'dk-option', () => choose(index, choice, true));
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
    host.replaceChildren(...blocks, summary);
    choiceSets = blocks.map((block) => qsa<HTMLButtonElement>(block, '.dk-option'));
    if (fresh) {
      picks = questions.map(() => []);
      try {
        store()?.delete(key);
      } catch {}
    } else {
      let saved: unknown;
      try {
        saved = store()?.get(key);
      } catch {}
      if (
        isArr(saved) &&
        saved.length === questions.length &&
        saved.every(
          (row, i) =>
            isArr(row) &&
            row.every((c) => Number.isInteger(c) && (c as number) >= 0 && (c as number) < questions[i].options.length),
        )
      ) {
        picks = saved.map((row) => [...row]);
        picks.forEach((row, i) => row.forEach((c) => choose(i, c, false)));
      } else {
        picks = questions.map(() => []);
      }
    }
  };
  // 1-4 answer the open question; Enter or R retries a finished round.
  const onKey = (event: KeyboardEvent) => {
    if (hasMod(event)) return;
    const n = Number(event.key);
    if (!finished && n >= 1 && n <= 4) {
      const pick = choiceSets.find((set) => set.some((c) => !c.disabled))?.[n - 1];
      if (pick && !pick.disabled) {
        event.preventDefault();
        pick.click();
      }
    } else if (finished && ((event.key === 'Enter' && !(event.target instanceof HTMLButtonElement)) || event.key.toLowerCase() === 'r')) {
      event.preventDefault();
      render(true);
    }
  };
  bindKey(host, defer, onKey);
  render(false);
};

/* ---- flashcards ---- */

const RATINGS = ['again', 'hard', 'good', 'easy'] as const;

function buildFlashcards(host: HTMLElement, defer: (fn: Cleanup) => void): void {
  let items = readItems(host, 'data-cards', ['cards', 'flashcards', 'items']);
  if (!items.length) {
    items = qsa(host, ':scope > card').map((node) => {
      const field = (k: string) => text(qs(node, `:scope > ${k}`)) || (attrOf(node, k) ?? '');
      return { front: field('front'), back: field('back'), hint: field('hint') };
    });
  }
  if (!items.length) throw new Error('no cards found');
  const cards = items.map((raw: any, index) => {
    const front = firstText(raw, ['front', 'question', 'term', 'q', 'prompt']);
    const back = firstText(raw, ['back', 'answer', 'definition', 'a', 'explanation']);
    if (front === undefined || back === undefined) {
      throw new Error(`card ${index + 1} needs front and back`);
    }
    return { id: String(raw.id ?? index), front, back, hint: firstText(raw, ['hint']) ?? '' };
  });
  let queue = [...cards];
  let flipped = false;
  let hinted = false;

  const flip = () => {
    flipped = !flipped;
    draw(true);
  };
  const showHint = () => {
    hinted = true;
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
      host.replaceChildren(h('p', { class: 'dk-summary' }, kitText('deckComplete')), restart);
      if (focus) restart.focus();
      return;
    }
    const face = button('', 'dk-card', flip, { 'data-side': flipped ? 'back' : 'front' });
    face.append(rich('span', '', flipped ? card.back : card.front));

    const controls = h('div', { class: 'dk-row' });
    if (flipped) {
      controls.append(
        ...RATINGS.map((rating, i) =>
          button(kitText(rating), `dk-button dk-${rating}`, () => rate(rating), { 'aria-keyshortcuts': String(i + 1) }),
        ),
      );
    } else if (card.hint) {
      controls.append(
        hinted
          ? rich('p', 'dk-hint', card.hint)
          : button(kitText('showHint'), 'dk-button dk-quiet', showHint, { 'aria-keyshortcuts': 'h' }),
      );
    }
    host.replaceChildren(face, controls, h('p', { class: 'dk-count' }, kitText('left', { n: queue.length })));
    if (focus) face.focus();
  };

  const onKey = (event: KeyboardEvent) => {
    if (hasMod(event) || !queue.length) return;
    const rating = RATINGS[Number(event.key) - 1];
    if (rating && flipped) {
      event.preventDefault();
      rate(rating);
    } else if (event.key === ' ' && !(event.target instanceof HTMLButtonElement)) {
      // A focused button already turns Space into a click.
      event.preventDefault();
      flip();
    } else if (event.key.toLowerCase() === 'h' && !flipped && !hinted && queue[0].hint) {
      event.preventDefault();
      showHint();
    }
  };
  // With nothing focused, the keys drive the first deck on the page (a slideshow owns them).
  bindKey(host, defer, onKey);
  host.tabIndex = -1;
  draw(false);
}

/* ---- stepper ---- */

function buildStepper(host: HTMLElement, defer: (fn: Cleanup) => void): void {
  // Steps given as data: [{ title, content }].
  for (const item of readItems(host, 'data-steps', ['steps', 'items'])) {
    const section = h('section', { 'data-title': String(item?.title ?? '') });
    appendRichText(section, String(item?.content ?? item?.html ?? item?.body ?? ''));
    host.append(section);
  }
  const steps = qsa<HTMLElement>(host, ':scope > section, :scope > [data-title], :scope > article, :scope > step');
  if (!steps.length) throw new Error('needs <section> children');
  if (attrOf(host, 'data-mode') === 'order') return buildOrder(host, steps);
  const stepTitle = (step: HTMLElement, index: number) =>
    attrOf(step, 'data-title', 'title') || kitText('step', { n: index + 1 });
  const [key, initial] = storeSlot(host, 'step', steps.length);
  let current = initial;
  const done = new Set<number>();

  const title = h('h3', { class: 'dk-step-title', 'aria-live': 'polite' });
  const dots = steps.map((step, index) => button('', 'dk-dot', () => show(index), { 'aria-label': stepTitle(step, index) }));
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
    if (next !== current) store()?.set(key, next);
    current = next;
    sdk()?.reportStageContext?.({ step: current + 1, stepCount: steps.length });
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

  host.prepend(h('div', { class: 'dk-dots' }, ...dots), title);
  host.append(h('div', { class: 'dk-row' }, back, forward));
  // Arrows follow the reading direction: in RTL the right arrow goes back.
  bindKey(host, defer, (event) => {
    const target = event.target as Element;
    if (hasMod(event) || event.defaultPrevented || (event.key !== 'ArrowLeft' && event.key !== 'ArrowRight')) return;
    if (target.matches?.('input,select,textarea,[contenteditable]')) return;
    const dir = host.closest('[dir]')?.getAttribute('dir');
    const rtl = dir ? dir === 'rtl' : getComputedStyle(host).direction === 'rtl';
    const forwardKey = rtl ? 'ArrowLeft' : 'ArrowRight';
    event.preventDefault();
    if (event.key === forwardKey) {
      if (!forward.disabled) forward.click();
    } else show(current - 1);
  });
  show(current);
};

/** `data-mode="order"`: the steps arrive shuffled and the learner puts them in sequence. */
function buildOrder(host: HTMLElement, steps: HTMLElement[]): void {
  const label = (step: HTMLElement, i: number) => attrOf(step, 'data-title', 'title') || text(step) || kitText('step', { n: i + 1 });
  const items = steps.map((step, i) => ({ i, label: label(step, i) }));
  // A fixed rotation keeps the shuffle stable across renders and never equals the answer.
  let order = items.map((_, k) => items[(k + 1) % items.length]);
  if (items.length < 2) order = items;
  const pos = qsa(document, host.localName).indexOf(host);
  const key = pos > 0 ? `order-${pos + 1}` : 'order';
  const saved = store()?.get(key) as { order?: unknown; solved?: unknown } | undefined;
  const savedOrder = saved?.order;
  if (Array.isArray(savedOrder) && savedOrder.length === items.length && items.every((it) => savedOrder.includes(it.i))) {
    order = savedOrder.map((i) => items[i as number]);
  }
  const persist = (solved: boolean) => store()?.set(key, { order: order.map((item) => item.i), solved });
  const list = h('ol', { class: 'dk-order' });
  const verdict = h('p', { class: 'dk-feedback', 'aria-live': 'polite' });
  const draw = () => {
    list.replaceChildren(
      ...order.map((item, pos) =>
        h(
          'li',
          { class: 'dk-order-item' },
          h('span', {}, item.label),
          button('↑', 'dk-button dk-quiet', () => move(pos, -1), { 'aria-label': kitText('previous'), ...(pos === 0 ? { disabled: '' } : {}) }),
          button('↓', 'dk-button dk-quiet', () => move(pos, 1), { 'aria-label': kitText('next'), ...(pos === order.length - 1 ? { disabled: '' } : {}) }),
        ),
      ),
    );
  };
  const move = (pos: number, by: number) => {
    const to = pos + by;
    if (to < 0 || to >= order.length) return;
    [order[pos], order[to]] = [order[to], order[pos]];
    verdict.textContent = '';
    persist(false);
    draw();
  };
  const check = button(kitText('finish'), 'dk-button', () => {
    const right = order.every((item, pos) => item.i === pos);
    verdict.textContent = kitText(right ? 'correct' : 'notQuite');
    if (right) {
      report({ kind: 'step_complete', step: steps.length, total: steps.length });
      check.disabled = true;
      persist(true);
    }
  });
  host.replaceChildren(list, h('div', { class: 'dk-row' }, check), verdict);
  draw();
  if (saved?.solved === true && order.every((item, p) => item.i === p)) {
    check.disabled = true;
    verdict.textContent = kitText('correct');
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
const toNumber = (raw: unknown): number => ((raw ?? '') === '' ? NaN : Number(raw));

function readParameters(raw: string | null): Parameter[] {
  if (!raw || !raw.trim()) return [];
  const data = JSON.parse(raw);
  const list: any[] = isArr(data)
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
    const value = fin(given) ? given : 1;
    const lo = toNumber(p.min);
    const hi = toNumber(p.max);
    const min = fin(lo) ? lo : Math.min(-10, value);
    const max = fin(hi) ? hi : Math.max(10, value);
    const given_step = toNumber(p.step);
    const step = given_step > 0 ? given_step : (max - min) / 100 || 0.1;
    return { name, label: String(p.label ?? name), min, max, step, value };
  });
}

function svg(tag: string, attrs: Record<string, string | number>, text?: string): SVGElement {
  const node = document.createElementNS('http://www.w3.org/2000/svg', tag);
  setAttrs(node, attrs);
  if (text !== undefined) node.textContent = text;
  return node;
}

function buildPlot(host: HTMLElement, defer: (fn: Cleanup) => void): void {
  const formula = attrOf(host, 'data-fn', 'fn') ?? '';
  const shown = formula
    .replace(/\^(\d+)(?![\d.])/g, (_, n: string) => [...n].map((c) => '⁰¹²³⁴⁵⁶⁷⁸⁹'[+c]).join(''))
    .replace(/\*/g, '·')
    .replace(/-/g, '−');
  const parameters = readParameters(readRaw(host, 'data-params', 'params'));
  const fn: Compiled = compileExpression(
    formula,
    parameters.map((p) => p.name),
  );
  // `data-xmin` is canonical; a bare `xmin` is what models write.
  const read = (name: string) => attrOf(host, `data-${name}`, name);
  const num = (name: string, fallback: number) => {
    const value = parseFloat(read(name) ?? '');
    return fin(value) ? value : fallback;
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
    'aria-label': kitText('graphOf', { formula: shown }),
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
    const finite = ys.filter(fin).sort((a, b) => a - b);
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

  // `data-target="x,y"`: a point the learner steers the curve through with the sliders.
  const target = (read('target') ?? '').split(',').map(toNumber);
  const hasTarget = target.length === 2 && target.every(fin);
  const hit = hasTarget ? svg('circle', { class: 'dk-target', r: 7 }) : null;
  let reached = false;
  const aim = () => {
    if (!hit) return;
    const [tx, ty] = target;
    const { y0, y1 } = window_;
    setAttrs(hit, { cx: ((tx - x0) / (x1 - x0)) * WIDTH, cy: HEIGHT - ((ty - y0) / (y1 - y0)) * HEIGHT });
    scope.x = tx;
    const tol = Math.abs(toNumber(read('tolerance')) || (y1 - y0) * 0.03);
    const now = Math.abs(fn(scope) - ty) <= tol;
    hit.classList.toggle('dk-hit', now);
    if (now && !reached) report_progress();
    reached = now;
  };
  const report_progress = () => report({ kind: 'step_complete', step: 1, total: 1 });
  const reportParams = () => sdk()?.reportStageContext?.({ params: Object.fromEntries(parameters.map((p) => [p.name, scope[p.name]])) });
  const hover = svg('g', { class: 'dk-hover', visibility: 'hidden' });
  const cross = svg('line', { class: 'dk-cross', y1: 0, y2: HEIGHT });
  const point = svg('circle', { class: 'dk-point', r: 4 });
  const readout = svg('text', { class: 'dk-readout', y: 24 });
  hover.append(cross, point, readout);
  let window_ = { y0: -1, y1: 1 };
  const fmt = (v: number) => String(+v.toPrecision(4));
  const track = (e: PointerEvent) => {
    const box = chart.getBoundingClientRect();
    if (!box.width) return;
    const frac = clamp((e.clientX - box.left) / box.width, 0, 1);
    const x = x0 + frac * (x1 - x0);
    scope.x = x;
    const y = fn(scope);
    const sx = frac * WIDTH;
    const { y0, y1 } = window_;
    setAttrs(cross, { x1: sx, x2: sx });
    const on_ = fin(y) && y >= y0 && y <= y1;
    point.setAttribute('visibility', on_ ? 'visible' : 'hidden');
    if (on_) setAttrs(point, { cx: sx, cy: HEIGHT - ((y - y0) / (y1 - y0)) * HEIGHT });
    setAttrs(readout, { x: sx > WIDTH / 2 ? sx - 8 : sx + 8, 'text-anchor': sx > WIDTH / 2 ? 'end' : 'start' });
    readout.textContent = `(${fmt(x)}, ${fin(y) ? fmt(y) : '—'})`;
    hover.setAttribute('visibility', 'visible');
  };
  const untrack = () => hover.setAttribute('visibility', 'hidden');
  for (const ev of ['pointermove', 'pointerdown']) on(chart, ev, track as EventListener);
  for (const ev of ['pointerleave', 'pointercancel']) on(chart, ev, untrack);

  const draw = () => {
    const ys = sample();
    include(ys);
    let y0 = num('ymin', fin(low) ? low : -1);
    let y1 = num('ymax', fin(high) ? high : 1);
    const pad = (y1 - y0) * 0.08 || 1;
    if (read('ymin') === null) y0 -= pad;
    if (read('ymax') === null) y1 += pad;
    // A flat window (ymin === ymax) would divide by zero and draw NaN paths.
    if (!(y1 - y0 > 1e-9)) {
      const mid = fin(y0) ? y0 : 0;
      y0 = mid - 1;
      y1 = mid + 1;
    }
    window_ = { y0, y1 };

    const px = (x: number) => ((x - x0) / (x1 - x0)) * WIDTH;
    const py = (y: number) => HEIGHT - ((y - y0) / (y1 - y0)) * HEIGHT;
    let path = '';
    let pen = false;
    ys.forEach((y, i) => {
      const far = !fin(y) || y < y0 - (y1 - y0) || y > y1 + (y1 - y0);
      if (far) {
        pen = false;
        return;
      }
      path += `${pen ? 'L' : 'M'}${((i / SAMPLES) * WIDTH).toFixed(1)} ${py(y).toFixed(1)}`;
      pen = true;
    });

    const axisY = clamp(py(0), 0, HEIGHT);
    const axisX = clamp(px(0), 0, WIDTH);
    const axis = (x1: number, y1: number, x2: number, y2: number) => svg('line', { x1, y1, x2, y2, class: 'dk-axis' });
    const label = (x: number, y: number, value: number, anchor: string) =>
      svg('text', { x, y, class: 'dk-tick', 'text-anchor': anchor }, String(+value.toPrecision(3)));
    chart.replaceChildren(
      axis(0, axisY, WIDTH, axisY),
      axis(axisX, 0, axisX, HEIGHT),
      svg('path', { d: path, class: 'dk-curve' }),
      label(4, HEIGHT - 4, x0, 'start'),
      label(WIDTH - 4, HEIGHT - 4, x1, 'end'),
      label(WIDTH / 2, 12, y1, 'middle'),
      label(WIDTH / 2, HEIGHT - 4, y0, 'middle'),
      ...(hit ? [hit] : []),
      hover,
    );
    aim();
  };

  const sliders = parameters.map((p) => {
    const shown = h('output', {}, String(p.value));
    const input = h('input', { type: 'range', min: p.min, max: p.max, step: p.step }) as HTMLInputElement;
    input.value = String(p.value);
    input.addEventListener('input', () => {
      scope[p.name] = Number(input.value);
      shown.textContent = input.value;
      draw();
      reportParams();
    });
    return h('label', { class: 'dk-slider' }, `${p.label} = `, shown, input);
  });

  draw();
  observeAppearance(draw, defer);
  if (parameters.length) reportParams();
  host.replaceChildren(h('p', { class: 'dk-count dk-formula' }, `y = ${shown}`), chart, ...sliders);
};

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

function buildDeck(host: HTMLElement, defer: (fn: Cleanup) => void): void {
  const slides = qsa<HTMLElement>(host, ':scope > didactum-slide');
  const n = slides.length;
  if (!n) throw new Error('needs <didactum-slide> children');
  const owner = () => isFirst(host);
  const [rw, rh] = (host.getAttribute('ratio') ?? '').split(':').map(Number);
  const H = 720;
  const W = rw > 0 && rh > 0 ? Math.round((H * rw) / rh) : 1280;
  const level = (el: Element) => Number(el.getAttribute('data-build')) || 0;
  const steps = slides.map((s) => Math.max(0, ...qsa(s, '[data-build]').map(level)));
  const title = (s: HTMLElement, k: number) =>
    s.dataset.title || text(qs(s, 'h1,h2,h3')) || kitText('step', { n: k + 1 });

  const stage = h('div', { class: 'dk-stage' });
  stage.append(...slides);
  // Keep the W x H reference stage centered at exact W x H on every viewport.
  const fit = () => {
    const w = host.clientWidth;
    const v = host.clientHeight;
    if (!w || !v) return;
    const scale = Math.min(w / W, v / H);
    host.style.setProperty('--stage-scale', String(scale));
    stage.style.width = `${W}px`;
    stage.style.transform = `translate(${(w - W * scale) / 2}px,${(v - H * scale) / 2}px) scale(${scale})`;
  };
  const count = h('span', { 'aria-live': 'polite' });
  const bar = h('div', { class: 'dk-bar' });
  const notes = h('div', { class: 'dk-notes' });
  const grid = h('div', { class: 'dk-grid' });
  notes.hidden = grid.hidden = true;
  const icon = (glyph: string, label: string, act: () => void, cls = '') =>
    button(glyph, cls, act, { 'aria-label': label, title: label });
  const expand = (on?: boolean) => {
    host.classList.toggle('is-expanded', on);
    fit();
  };
  const full = () => {
    if (host.classList.contains('is-expanded')) return expand(false);
    if (document.fullscreenElement) return void document.exitFullscreen?.()?.catch?.(() => {});
    try {
      Promise.resolve(host.requestFullscreen!()).catch(() => expand(true));
    } catch {
      expand(true);
    }
  };
  const toggleOverview = () => overview(grid.hidden);
  const toggleNotes = () => (notes.hidden = !notes.hidden);
  const askSlide = () => {
    const slideTitle = title(slides[at], at);
    ask(`Explain slide ${at + 1}: "${slideTitle}"`, { slideIndex: at, slideCount: n, slideTitle });
  };
  host.replaceChildren(
    stage,
    notes,
    grid,
    bar,
    h(
      'div',
      { class: 'dk-hud' },
      count,
      icon('✦', 'Ask Tutor about this slide', askSlide, 'dk-ask'),
      icon('▦', 'Overview (G)', toggleOverview),
      icon('✎', 'Notes (N)', toggleNotes),
      icon('⛶', 'Fullscreen (F)', full),
    ),
  );
  setAttrs(host, { role: 'region', 'aria-roledescription': 'slideshow' });
  host.tabIndex = -1;

  let at = 0;
  let step = 0;
  let reportTimer: ReturnType<typeof setTimeout> | null = null;
  const seen = new Set<number>();
  const scheduleStepReport = (slideIdx: number) => {
    if (reportTimer) clearTimeout(reportTimer);
    reportTimer = setTimeout(() => {
      reportTimer = null;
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
    qsa(slides[at], '[data-build]').forEach((el) => {
      const on = level(el) <= step;
      el.classList.toggle('dk-in', on);
      el.toggleAttribute('inert', !on);
      el.setAttribute('aria-hidden', String(!on));
    });
    count.textContent = `${at + 1} / ${n}`;
    bar.style.width = `${((at + 1) / n) * 100}%`;
    const aside = qs(slides[at], '[data-notes]');
    const slideTitle = title(slides[at], at);
    const noteText = text(aside);
    notes.replaceChildren(...(aside ? [...aside.childNodes].map((c) => c.cloneNode(true)) : ['—']));
    if (owner()) {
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
    if (moved) store()?.set('deck', at);
    scheduleStepReport(at);
  };
  const next = () => (step < steps[at] ? show(at, step + 1) : at < n - 1 && show(at + 1, 0));
  const prev = () => (step > 0 ? show(at, step - 1) : at > 0 && show(at - 1, steps[at - 1]));
  const cmds: Record<string, () => unknown> = { next, prev, overview: toggleOverview, notes: toggleNotes };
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
        qsa(copy, 'script,[data-notes]').forEach((el) => el.remove());
        qsa(copy, WIDGETS).forEach((el) => el.replaceWith(h('div', { class: 'dk-ph' })));
        qsa(copy, '[id]').forEach((el) => el.removeAttribute('id'));
        copy.classList.add('is-active');
        copy.style.cssText = `width:${W}px;transform:scale(${192 / W})`;
        const mini = h('span', { class: 'dk-mini', style: `aspect-ratio:${W}/${H}` }, copy);
        const thumb = button('', 'dk-thumb', () => {
          overview(false);
          show(k, 0);
          host.focus({ preventScroll: true });
        });
        thumb.append(mini, `${k + 1}. ${title(s, k)}`);
        if (k === at) thumb.setAttribute('aria-current', 'true');
        return thumb;
      }),
    );
    qs<HTMLElement>(grid, '[aria-current]')?.focus();
  };

  const onKey = (event: KeyboardEvent) => {
    const target = event.target as Element;
    if (event.defaultPrevented || hasMod(event) || target.closest('input,textarea,select,[contenteditable]')) return;
    const key = event.key;
    // A focused control turns Space into its own click.
    if (key === ' ' && target.closest(OWN)) return;
    const forward = NEXT.includes(key);
    const act =
      forward || PREV.includes(key)
        ? event.repeat ? () => {} : forward ? next : prev
        : key === 'Home' ? () => show(0, 0)
        : key === 'End' ? () => show(n - 1, steps[n - 1])
        : key === 'Escape' && (!grid.hidden || !notes.hidden || host.classList.contains('is-expanded'))
          ? () => (!grid.hidden || !notes.hidden ? (grid.hidden = notes.hidden = true) : expand(false))
        : ({ g: toggleOverview, n: toggleNotes, f: full } as Record<string, () => unknown>)[key.toLowerCase()];
    if (!act) return;
    event.preventDefault();
    act();
  };

  bindKey(host, defer, onKey, true);
  defer(
    on(window, 'hashchange', () => {
      const wanted = owner() && parse(location.hash);
      if (wanted && (wanted[0] !== at || wanted[1] !== step)) show(...wanted);
    }),
  );
  defer(on(window, DECK_CMD_EVENT, (e) => owner() && cmds[(e as CustomEvent<string>).detail]?.()));
  defer(() => {
    if (reportTimer) clearTimeout(reportTimer);
    if (owner()) sdk()?.reportDeckState?.(null);
  });

  // Plain clicks on the slide advance; the left fifth steps back. Controls keep their clicks.
  stage.addEventListener('click', (event) => {
    const target = event.target as Element;
    if (event.button || hasMod(event) || event.shiftKey) return;
    if (target.closest(OWN) || String(window.getSelection?.() ?? '')) return;
    host.focus({ preventScroll: true });
    const box = stage.getBoundingClientRect();
    (event.clientX - box.left < box.width / 5 ? prev : next)();
  });
  let x0 = 0;
  stage.addEventListener('touchstart', (event) => (x0 = event.touches[0].clientX), { passive: true });
  stage.addEventListener('touchend', (event) => {
    const dx = event.changedTouches[0].clientX - x0;
    if (Math.abs(dx) > 40) (dx < 0 ? next : prev)();
  });

  stage.style.height = `${H}px`;
  defer(observeSize(host, fit));
  fit();

  const saved = store()?.get('deck');
  at = -1;
  show(...((owner() && parse(location.hash)) || [Number.isInteger(saved) ? saved : 0, 0]));
};

/* ---- perspectives ---- */

let perspSeq = 0;

function buildPerspectives(host: HTMLElement): void {
  const panels = qsa<HTMLElement>(host, ':scope > :is(section,article,[data-title],[data-label])');
  if (!panels.length) throw new Error('needs <section> children');
  const uid = `dkp-${++perspSeq}`;
  let [key, current] = storeSlot(host, 'persp', panels.length);
  const tabs = panels.map((panel, i) => {
    const tid = `${uid}t${i}`;
    setAttrs(panel, { role: 'tabpanel', 'aria-labelledby': tid, id: (panel.id ||= `${uid}p${i}`) });
    return button(attrOf(panel, 'data-label', 'data-title', 'title') || kitText('step', { n: i + 1 }), 'dk-persp-tab', () => show(i), {
      id: tid,
      role: 'tab',
      'aria-controls': panel.id,
    });
  });
  const show = (index: number, focus?: boolean) => {
    const next = clamp(index, 0, panels.length - 1);
    const changed = next !== current;
    current = next;
    panels.forEach((p, i) => {
      const on = i === current;
      p.hidden = !on;
      tabs[i].setAttribute('aria-selected', String(on));
      tabs[i].tabIndex = on ? 0 : -1;
    });
    if (changed) {
      store()?.set(key, current);
      window.dispatchEvent(new Event('resize'));
    }
    if (focus) tabs[current].focus();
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
  host.prepend(bar);
  show(current);
};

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
  let cw = initW, ch = initH, t = reduced ? (opts.reducedMotionT ?? dur * 0.65) : 0, speed = 1;
  let playing = false, destroyed = !ctx, raf = 0, last: number | null = null, lastCap = '';
  const cleanups: (() => void)[] = [];
  const bind = (el: EventTarget, ev: string, fn: EventListener) => cleanups.push(on(el, ev, fn));

  const size = () => {
    const dpr = Math.min(window.devicePixelRatio || 1, 3);
    const r = canvas.getBoundingClientRect();
    cw = Math.max(1, Math.round(r.width || canvas.clientWidth || initW));
    ch = Math.max(1, Math.round(r.height || canvas.clientHeight || initH));
    const bw = Math.round(cw * dpr), bh = Math.round(ch * dpr);
    if (canvas.width !== bw || canvas.height !== bh) {
      canvas.width = bw;
      canvas.height = bh;
    }
    ctx!.setTransform?.(dpr, 0, 0, dpr, 0, 0);
  };

  let playBtn: HTMLButtonElement | null = null, speedBtn: HTMLButtonElement | null = null;
  let scrubber: HTMLInputElement | null = null, captionEl: HTMLElement | null = null;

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
    const gcs = getComputedStyle;
    const cs = gcs(canvas), rs = gcs(document.documentElement);
    const colors: Record<string, string> = {};
    for (const k of TOKENS) colors[k] = (cs.getPropertyValue(`--dk-${k}`) || rs.getPropertyValue(`--dk-${k}`)).trim();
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
    speed = s > 0 && fin(s) ? s : 1;
    syncUi();
  };

  if (ctx) {
    const host = typeof opts.player === 'string'
      ? qs<HTMLElement>(document, opts.player)
      : (opts.player ?? canvas.closest<HTMLElement>('.dk-player'));
    if (host) {
      const add = <T extends HTMLElement>(el: T): T => (host.append(el), cleanups.push(() => el.remove()), el);
      captionEl = qs(host, '.dk-caption') ?? (captions.length ? add(h('p', { class: 'dk-caption', 'aria-live': 'polite' })) : null);
      const bar = qs<HTMLElement>(host, '.dk-player-bar');
      if (bar) {
        [playBtn = null, speedBtn = null] = bar.querySelectorAll('button');
        scrubber = qs(bar, 'input');
      } else {
        playBtn = button('', 'dk-button dk-quiet');
        speedBtn = button('', 'dk-button dk-quiet', undefined, { 'aria-label': 'Speed' });
        scrubber = dur ? (h('input', { type: 'range', min: '0', max: String(dur), step: 'any', 'aria-label': 'Timeline' }) as HTMLInputElement) : null;
        add(h('div', { class: 'dk-player-bar' }, ...(scrubber ? [playBtn, scrubber, speedBtn] : [playBtn, speedBtn])));
      }
      if (playBtn) bind(playBtn, 'click', () => (playing ? pause() : play()));
      if (scrubber) bind(scrubber, 'input', () => seek(Number(scrubber!.value)));
      if (speedBtn) bind(speedBtn, 'click', () => setSpeed(SPEEDS[(SPEEDS.indexOf(speed) + 1) % 3]));
    }
    const repaint = () => render(0);
    bind(document, 'visibilitychange', () => document.hidden && playing && pause());
    cleanups.push(observeSize(canvas, () => (size(), repaint())));
    observeAppearance(repaint, (fn) => cleanups.push(fn));
    size();
    playing = !reduced && (opts.autoplay ?? true) && !document.hidden;
    repaint();
    if (playing) raf = requestAnimationFrame(tick);
  }

  return {
    play,
    pause,
    seek,
    setSpeed,
    destroy: () => {
      if (destroyed) return;
      destroyed = true;
      pause();
      cleanups.splice(0).forEach((fn) => fn());
    },
  };
}

/* ---- lazy siblings ---- */

// Tags owned by sibling bundles. A page that never uses them never downloads them.
const kitSrc = (document.currentScript as HTMLScriptElement | null)?.src ?? '';

onReady(() => {
  if (!/\/kit\.[\w.-]+\.js(\?|$)/.test(kitSrc)) return;
  for (const name of new Set(Object.keys(LAZY_ELEMENTS).filter((tag) => qs(document, tag)).map((tag) => LAZY_ELEMENTS[tag]))) {
    if (!qs(document, `script[data-didactum-lazy="${name}"]`)) {
      document.head.append(h('script', { src: kitSrc.replace(/\/kit\./, `/${name}.`), 'data-didactum-lazy': name }));
    }
  }
});

/* ---- registration ---- */

for (const [name, mount] of [
  ['quiz', buildQuiz],
  ['flashcards', buildFlashcards],
  ['stepper', buildStepper],
  ['plot', buildPlot],
  ['deck', buildDeck],
  ['perspectives', buildPerspectives],
] as const) {
  defineKit(`didactum-${name}`, mount);
}

Object.defineProperty(window, 'DidactumKit', {
  value: Object.freeze({ renderMath, animate }),
  configurable: true,
});

on(document, 'pointerdown', (e) => {
  const c = (e.target as Element | null)?.closest?.('.dk-game canvas');
  if (c instanceof HTMLElement) { c.tabIndex = c.tabIndex < 0 ? 0 : c.tabIndex; c.focus({ preventScroll: true }); }
});
on(document, 'keydown', (e) => {
  const a = document.activeElement;
  if (/^( |Arrow)/.test((e as KeyboardEvent).key) && a?.matches?.('canvas,.dk-game *') && !a.matches('input,textarea,select')) e.preventDefault();
});

// `math` is a common class name: leave an element that wraps its own markup alone.
onReady(() => qsa(document, '.math,[data-math]').forEach((node) => !node.childElementCount && renderMath(node)));

/* ---- highlight to ask ---- */

const ASK_MIN = 4;
const ASK_MAX = 280;
const ASK_DEBOUNCE_MS = 180;
const NOT_PROSE = 'input,textarea,select,button,[contenteditable],svg,canvas,.dk-option,.dk-card';

/** The heading a passage sits under: the last one before it in document order. */
function headingBefore(node: Node): string {
  let found = '';
  for (const heading of qsa(document, 'h1,h2,h3,h4,h5,h6')) {
    if (!(heading.compareDocumentPosition(node) & Node.DOCUMENT_POSITION_FOLLOWING) && heading !== node) continue;
    found = (heading.textContent ?? '').replace(/\s+/g, ' ').trim().slice(0, 120);
  }
  return found;
}

function installHighlightAsk(): void {
  let pill: HTMLButtonElement | null = null;
  let timer: ReturnType<typeof setTimeout> | null = null;
  let quote = '';
  let heading = '';

  const hide = () => {
    if (timer) clearTimeout(timer);
    timer = null;
    pill?.remove();
    pill = null;
  };

  const consider = () => {
    timer = null;
    const selection = getSelection();
    if (!selection || selection.isCollapsed || !selection.rangeCount || !sdk()?.askTutor) return hide();
    const text = selection.toString().replace(/\s+/g, ' ').trim();
    const range = selection.getRangeAt(0);
    const host = range.commonAncestorContainer;
    const element = host.nodeType === Node.ELEMENT_NODE ? (host as Element) : host.parentElement;
    if (text.length < ASK_MIN || text.length > ASK_MAX || !element || element.closest(NOT_PROSE)) return hide();
    const rect = range.getBoundingClientRect();
    if (!rect.width && !rect.height) return hide();
    quote = text;
    heading = headingBefore(range.startContainer);
    if (!pill) {
      pill = button(kitText('ask'), 'dk-ask-pill', () => {
        const context: Record<string, unknown> = { quote };
        if (heading) context.heading = heading;
        ask(heading ? `About “${quote}” (under “${heading}”)` : `About “${quote}”`, context);
        hide();
        getSelection()?.removeAllRanges();
      });
      // Pressing the pill must not collapse the selection it quotes.
      pill.addEventListener('mousedown', (e) => e.preventDefault());
      document.body.append(pill);
    }
    const width = pill.offsetWidth || 48;
    pill.style.left = `${clamp(rect.left + rect.width / 2 - width / 2 + scrollX, 4, document.documentElement.scrollWidth - width - 4)}px`;
    pill.style.top = `${Math.max(4, rect.top + scrollY - 34)}px`;
  };

  on(document, 'selectionchange', () => {
    if (timer) clearTimeout(timer);
    if (getSelection()?.isCollapsed) return hide();
    timer = setTimeout(consider, ASK_DEBOUNCE_MS);
  });
  on(window, 'scroll', hide, { capture: true, passive: true });
  on(document, 'keydown', (e) => (e as KeyboardEvent).key === 'Escape' && hide());
}

installHighlightAsk();
