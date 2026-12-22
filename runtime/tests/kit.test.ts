// @ts-expect-error no @types/node in runtime package; vitest runs on Node
import { execFileSync } from 'node:child_process';
// @ts-expect-error no @types/node in runtime package; vitest runs on Node
import { readFileSync } from 'node:fs';
// @ts-expect-error no @types/node in runtime package; vitest runs on Node
import { createServer } from 'node:http';
// @ts-expect-error no @types/node in runtime package; vitest runs on Node
import { resolve } from 'node:path';
// @ts-expect-error no @types/node in runtime package; vitest runs on Node
import { gzipSync } from 'node:zlib';
// @ts-expect-error no @types/jsdom in runtime package
import { JSDOM, ResourceLoader, VirtualConsole } from 'jsdom';
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';
import { compileExpression } from '../src/expression.js';
import { parseSafeSvg } from '../src/svgSafe.js';
import { validateStoreKey } from '../src/utils.js';

describe('study kit', () => {
  let reports: any[];
  let faults: string[];
  let stored: Record<string, unknown>;
  let asked: { prompt: string; context?: Record<string, unknown> }[];
  let deckStates: any[];

  beforeAll(async () => {
    await import('../src/kit.js');
  });

  beforeEach(() => {
    reports = [];
    faults = [];
    stored = {};
    asked = [];
    deckStates = [];
    (window as any).Didactum = {
      reportProgress: (r: unknown) => {
        reports.push(r);
        return Promise.reject(new Error('host gone'));
      },
      reportFault: (m: string) => faults.push(m),
      askTutor: (prompt: string, context?: Record<string, unknown>) => {
        asked.push({ prompt, context });
        return Promise.resolve({ ok: true, id: 'ask1' });
      },
      reportDeckState: (s: unknown) => deckStates.push(s),
      store: {
        get: (k: string) => {
          validateStoreKey(k);
          return stored[k];
        },
        set: (k: string, v: unknown) => {
          validateStoreKey(k);
          stored[k] = v;
        },
        delete: (k: string) => {
          validateStoreKey(k);
          delete stored[k];
        },
      },
    };
  });

  afterEach(() => {
    vi.useRealTimers();
    document.body.innerHTML = '';
    delete (window as any).Didactum;
  });

  const mount = (html: string) => {
    document.body.innerHTML = html;
    return document.body.firstElementChild as HTMLElement;
  };
  const press = (root: Element, label: string) => {
    const found = [...root.querySelectorAll('button')].find((b) => b.textContent === label);
    if (!found) throw new Error(`no button "${label}"`);
    found.click();
  };
  const key = (target: Element, name: string) =>
    target.dispatchEvent(new KeyboardEvent('keydown', { key: name, bubbles: true, cancelable: true }));

  it('scores a quiz, reports missed concepts once and can retry', () => {
    const quiz = mount(`<didactum-quiz><script type="application/json">[
      {"q":"1+1?","options":["2","3"],"answer":0,"concept":"adding"},
      {"q":"2+2?","options":["5","4"],"answer":"4","concept":"doubling","explanation":"<img src=x>"}
    ]</script></didactum-quiz>`);
    press(quiz, '2');
    expect(reports).toEqual([]);
    press(quiz, '5');
    // A wrong tap closes only that option and never reveals the answer.
    expect(quiz.querySelectorAll('.dk-question')[1].querySelector('.is-correct')).toBeNull();
    expect(reports).toEqual([]);
    press(quiz, '4');
    expect(reports).toEqual([
      { kind: 'quiz_submit', score: 0.5, correctCount: 1, totalCount: 2, missedConcepts: ['doubling'] },
    ]);
    expect(quiz.querySelector('img')).toBeNull();
    // Missed questions expose a compact Ask Tutor CTA right beside Try again inside .dk-summary.
    const reviewBtn = quiz.querySelector<HTMLButtonElement>('.dk-summary .dk-ask');
    expect(reviewBtn?.textContent).toBe('Review missed with Tutor');
    reviewBtn!.click();
    expect(asked).toHaveLength(1);
    expect(asked[0].prompt).toContain('2+2?');
    expect(asked[0].prompt).not.toContain('1+1?');
    expect(asked[0].context).toEqual({ missedConcepts: ['doubling'] });

    press(quiz, 'Try again');
    expect(quiz.querySelectorAll('.is-correct, .is-wrong, .dk-summary > *')).toHaveLength(0);
    expect(quiz.querySelectorAll('button:disabled')).toHaveLength(0);
    press(quiz, '2');
    expect(Object.values(stored)).toEqual([[[0], []]]);
    // Perfect score omits the Review missed button.
    press(quiz, '4');
    expect(quiz.querySelector('.dk-summary .dk-ask')).toBeNull();
  });

  it('a half-answered quiz comes back as it was and a finished one is not reported twice', () => {
    const html = `<didactum-quiz><script type="application/json">[
      {"q":"1+1?","options":["2","3"],"answer":0,"concept":"adding"},
      {"q":"2+2?","options":["5","4"],"answer":1,"concept":"doubling"}
    ]</script></didactum-quiz>`;
    const first = mount(html);
    press(first, '3');
    press(first, '2');

    const resumed = mount(html);
    const q1Buttons = [...resumed.querySelectorAll('.dk-question')[0].querySelectorAll('button')];
    const q2Buttons = [...resumed.querySelectorAll('.dk-question')[1].querySelectorAll('button')];
    expect(q1Buttons.map((b) => [b.className, b.disabled])).toEqual([
      ['dk-option is-correct', true],
      ['dk-option is-wrong', true],
    ]);
    expect(q2Buttons.map((b) => [b.className, b.disabled])).toEqual([
      ['dk-option', false],
      ['dk-option', false],
    ]);
    expect(reports).toEqual([]);

    press(resumed, '4');
    expect(reports).toEqual([
      { kind: 'quiz_submit', score: 0.5, correctCount: 1, totalCount: 2, missedConcepts: ['adding'] },
    ]);

    const finished = mount(html);
    expect(finished.querySelector('.dk-summary p')?.textContent).toContain('50%');
    expect(reports).toHaveLength(1);

    // A quiz with changed questions uses a new key and starts fresh.
    const changed = mount(`<didactum-quiz><script type="application/json">[
      {"q":"3+3?","options":["6","7"],"answer":0},
      {"q":"4+4?","options":["8","9"],"answer":0}
    ]</script></didactum-quiz>`);
    expect(changed.querySelectorAll('button:disabled')).toHaveLength(0);

    // Store errors never break the quiz.
    (window as any).Didactum.store = {
      get: () => {
        throw new Error('locked');
      },
      set: () => {
        throw new Error('full');
      },
      delete: () => {
        throw new Error('locked');
      },
    };
    const unsaved = mount(html);
    press(unsaved, '2');
    press(unsaved, '4');
    expect(unsaved.querySelector('.dk-summary p')?.textContent).toContain('100%');
  });

  it('reveals a flashcard hint on H without flipping and rates by key after flip', () => {
    const deck = mount(
      `<didactum-flashcards data-cards='[{"id":"c1","front":"F1","back":"B1","hint":"Think small"},{"front":"F2","back":"B2"}]'></didactum-flashcards>`,
    );
    key(deck, '3');
    expect(reports).toEqual([]);
    expect(deck.querySelector('.dk-hint')).toBeNull();
    key(deck, 'h');
    expect(deck.querySelector('.dk-hint')?.textContent).toBe('Think small');
    expect(deck.querySelector('.dk-card')?.getAttribute('data-side')).toBe('front');
    key(deck, ' ');
    expect(deck.textContent).toContain('B1');
    key(deck, '1');
    key(document.body, ' ');
    key(deck, '4');
    expect(reports).toEqual([
      { kind: 'flashcard_rate', cardId: 'c1', front: 'F1', rating: 'again' },
      { kind: 'flashcard_rate', cardId: '1', front: 'F2', rating: 'easy' },
    ]);
    expect(deck.textContent).toContain('F1');
    // Uppercase H from idle body also reveals the hint on the returned card.
    key(document.body, 'H');
    expect(deck.querySelector('.dk-hint')?.textContent).toBe('Think small');
  });

  it('order-mode stepper reports only when the learner sequences the steps correctly', () => {
    const root = mount(
      '<didactum-stepper data-mode="order"><section data-title="A">a</section><section data-title="B">b</section><section data-title="C">c</section></didactum-stepper>',
    );
    const names = () => [...root.querySelectorAll('.dk-order-item span')].map((n) => n.textContent);
    expect(names()).not.toEqual(['A', 'B', 'C']);
    press(root, 'Finish');
    expect(reports).toEqual([]);
    for (let guard = 0; guard < 6 && names().join() !== 'A,B,C'; guard++) {
      const items = [...root.querySelectorAll('.dk-order-item')];
      const wrong = names().findIndex((n, i) => n !== 'ABC'[i]);
      const from = names().indexOf('ABC'[wrong]);
      for (let k = from; k > wrong; k--) (items[k].querySelectorAll('button')[0] as HTMLButtonElement).click();
    }
    press(root, 'Finish');
    expect(reports).toEqual([{ kind: 'step_complete', step: 3, total: 3 }]);
    expect(stored.order).toEqual({ order: [0, 1, 2], solved: true });
    const again = mount(
      '<didactum-stepper data-mode="order"><section data-title="A">a</section><section data-title="B">b</section><section data-title="C">c</section></didactum-stepper>',
    );
    expect([...again.querySelectorAll('.dk-order-item span')].map((n) => n.textContent)).toEqual(['A', 'B', 'C']);
    expect(again.querySelector<HTMLButtonElement>('.dk-row button')?.disabled).toBe(true);
  });

  it('solve checks numerically within tolerance and scratchpad persists ink', async () => {
    (HTMLCanvasElement.prototype as any).getContext = () => null;
    await import('../src/solve.js');
    const solve = mount('<didactum-solve data-answer="3.14" data-tolerance="0.01" data-concept="pi">Pi?</didactum-solve>');
    const input = solve.querySelector('input') as HTMLInputElement;
    input.value = '3,2';
    press(solve, 'Finish');
    expect(reports.at(-1)).toMatchObject({ kind: 'quiz_submit', score: 0, missedConcepts: ['pi'] });
    expect(solve.querySelector('.dk-ask')?.hasAttribute('hidden')).toBe(true);
    for (let i = 0; i < 2; i++) press(solve, 'Finish');
    const askBtn = solve.querySelector<HTMLButtonElement>('.dk-ask')!;
    expect(askBtn.hidden).toBe(false);
    askBtn.click();
    expect(asked.at(-1)?.prompt).toContain('Pi?');
    expect(stored.solve).toMatchObject({ attempts: 3, solved: false });
    input.value = '3.145';
    press(solve, 'Finish');
    expect(reports.at(-1)).toMatchObject({ kind: 'quiz_submit', score: 1, missedConcepts: [] });

    expect(stored.solve).toMatchObject({ attempts: 3, solved: true });
    const reopened = mount('<didactum-solve data-answer="3.14" data-tolerance="0.01">Pi?</didactum-solve>');
    expect(reopened.querySelector('input')?.disabled).toBe(true);

    const pad = mount('<didactum-scratchpad></didactum-scratchpad>');
    const canvas = pad.querySelector('canvas')!;
    canvas.dispatchEvent(new Event('pointerdown', { bubbles: true }));
    canvas.dispatchEvent(new Event('pointerup', { bubbles: true }));
    expect((stored.ink as unknown[]).length).toBe(1);
    press(pad, '✕');
    expect(stored.ink).toEqual([]);
  });

  it('resumes and persists the stepper position', () => {
    stored.step = 1;
    const stepper = mount(
      '<didactum-stepper><section data-title="One">a</section><section data-title="Two">b</section><section data-title="Three">c</section></didactum-stepper>',
    );
    const visible = () => [...stepper.querySelectorAll('section')].filter((s) => !s.hidden).map((s) => s.textContent);
    expect(visible()).toEqual(['b']);
    press(stepper, 'Next');
    expect(visible()).toEqual(['c']);
    expect(stored.step).toBe(2);
    press(stepper, 'Finish');
    expect(reports).toEqual([
      { kind: 'step_complete', step: 2, total: 3 },
      { kind: 'step_complete', step: 3, total: 3 },
    ]);
  });

  it('answers a quiz with 1-4, retries on Enter, and reports missed concepts as context', () => {
    const contexts: any[] = [];
    (window as any).Didactum.reportStageContext = (c: unknown) => contexts.push(c);
    const quiz = mount(`<didactum-quiz><script type="application/json">[
      {"q":"1+1?","options":["2","3"],"answer":0,"concept":"adding"},
      {"q":"2+2?","options":["5","4"],"answer":1,"concept":"doubling"}
    ]</script></didactum-quiz>`);
    key(document.body, '2');
    key(document.body, '1');
    key(document.body, '2');
    expect(reports).toEqual([
      { kind: 'quiz_submit', score: 0.5, correctCount: 1, totalCount: 2, missedConcepts: ['adding'] },
    ]);
    expect(contexts.at(-1)).toEqual({ missedConcepts: ['adding'] });
    key(document.body, 'Enter');
    expect(quiz.querySelectorAll('button:disabled')).toHaveLength(0);
  });

  it('steps with the arrow that points forward in the reading direction', () => {
    const contexts: any[] = [];
    (window as any).Didactum.reportStageContext = (c: unknown) => contexts.push(c);
    const stepper = mount(
      '<didactum-stepper dir="rtl"><section data-title="One">a</section><section data-title="Two">b</section></didactum-stepper>',
    );
    const visible = () => [...stepper.querySelectorAll('section')].findIndex((s) => !s.hidden);
    key(stepper, 'ArrowRight');
    expect(visible()).toBe(0);
    key(stepper, 'ArrowLeft');
    expect(visible()).toBe(1);
    expect(contexts.at(-1)).toEqual({ step: 2, stepCount: 2 });
    key(stepper, 'ArrowRight');
    expect(visible()).toBe(0);
  });

  it('offers Ask for a prose selection only, after a pause, and sends the quote with its heading', async () => {
    await import('../src/ask.js');
    vi.useFakeTimers();
    const page = mount('<main><h2>Waves</h2><p id="p">A wave carries energy without carrying matter.</p><button id="b">Press this button</button></main>');
    const select = (node: Node) => {
      const range = document.createRange();
      range.selectNodeContents(node);
      range.getBoundingClientRect = () => ({ width: 100, height: 10, left: 0, top: 50 }) as DOMRect;
      const selection = getSelection()!;
      selection.removeAllRanges();
      selection.addRange(range);
      document.dispatchEvent(new Event('selectionchange'));
    };
    select(page.querySelector('#b')!);
    vi.advanceTimersByTime(200);
    expect(document.querySelector('.dk-ask-pill')).toBeNull();
    select(page.querySelector('#p')!);
    expect(document.querySelector('.dk-ask-pill')).toBeNull();
    vi.advanceTimersByTime(200);
    document.querySelector<HTMLButtonElement>('.dk-ask-pill')!.click();
    expect(asked[0].context).toEqual({ quote: 'A wave carries energy without carrying matter.', heading: 'Waves' });
    expect(document.querySelector('.dk-ask-pill')).toBeNull();
  });

  it('shows broken data on the page and reports it as a fault', () => {
    const quiz = mount('<didactum-quiz data-questions="[{oops"></didactum-quiz>');
    expect(quiz.querySelector('[role="alert"]')).not.toBeNull();
    expect(faults).toHaveLength(1);
    expect(faults[0]).toContain('didactum-quiz');
  });

  it('evaluates formulas without reaching JavaScript', () => {
    const value = (source: string, x = 2, a = 3) =>
      compileExpression(source, ['a'])({ x, a });
    expect(value('-x^2 + 2^-1')).toBe(-3.5);
    expect(value('2x(x + 1) / a')).toBe(4);
    expect(value('2^3^2')).toBe(512);
    expect(value('sqrt(abs(-16)) + log(e) + cos(pi) + exp(0) + sin(0) + tan(0)')).toBe(5);
    expect(value('Math.pow(x, 3) ** 2 / 2^6')).toBe(1);
    expect(value('max(x, a) + min(x, a) + floor(2.7) + ceil(2.1) + round(2.5) + log10(100) + log2(8)')).toBe(5 + 2 + 3 + 3 + 2 + 3);
    for (const source of ['constructor(1)', 'toString', '__proto__', 'alert(1)', 'x;x', 'x[0]', 'y', '(x', '']) {
      expect(() => compileExpression(source), source).toThrow();
    }
  });

  it('plots a formula with a slider that redraws the curve', () => {
    const plot = mount(
      `<didactum-plot data-fn="a*sin(x)" data-params='{"a":{"min":0,"max":5,"value":1}}'></didactum-plot>`,
    );
    const curve = () => plot.querySelector('.dk-curve')!.getAttribute('d');
    const before = curve();
    const slider = plot.querySelector('input')!;
    slider.value = '4';
    slider.dispatchEvent(new Event('input'));
    expect(curve()).not.toBe(before);
    expect(faults).toEqual([]);
  });

  it('reads out (x, f(x)) under the pointer', () => {
    const plot = mount(`<didactum-plot data-fn="2*x" data-xmin="0" data-xmax="10"></didactum-plot>`);
    const svg = plot.querySelector('svg')!;
    svg.getBoundingClientRect = () => ({ left: 0, width: 400 }) as DOMRect;
    const event = new Event('pointermove', { bubbles: true });
    Object.defineProperty(event, 'clientX', { value: 200 });
    svg.dispatchEvent(event);
    expect(plot.querySelector('.dk-readout')!.textContent).toBe('(5, 10)');
  });

  // The shapes real models emitted into historical Didactum blobs; every one must render, no fault.
  describe('tolerates what models actually write', () => {
    const answered = (quiz: Element) => {
      press(quiz, '2');
      return reports[reports.length - 1];
    };

    it('quiz: bare array, wrapper object, prompt/choices/correctIndex and inline markup', () => {
      const shapes = [
        `<didactum-quiz><script type="application/json">[{"q":"1+1?","options":["2","3"],"answer":0}]</script></didactum-quiz>`,
        `<didactum-quiz><script type="application/json">{"questions":[{"q":"1+1?","options":["2","3"],"answer":0}]}</script></didactum-quiz>`,
        `<didactum-quiz><script type="application/json">{"items":[{"prompt":"1+1?","choices":["2","3"],"correctIndex":0}]}</script></didactum-quiz>`,
        `<didactum-quiz><script type="application/json">[{"question":"1+1?","choices":["2","3"],"correct":"2"}]</script></didactum-quiz>`,
        `<didactum-quiz><script type="application/json">{"quiz":[{"text":"1+1?","answers":[{"label":"2","isCorrect":true},{"value":"3"}]}]}</script></didactum-quiz>`,
        `<didactum-quiz><script type="application/json">[{"q":"1+1?","options":["2","3"],"correctAnswer":"a"}]</script></didactum-quiz>`,
        `<didactum-quiz><question data-answer="0">1+1?<choice>2</choice><choice>3</choice></question></didactum-quiz>`,
        `<didactum-quiz><question><prompt>1+1?</prompt><choice correct>2</choice><choice>3</choice><explanation>Sum.</explanation></question></didactum-quiz>`,
      ];
      for (const html of shapes) {
        const quiz = mount(html);
        expect(quiz.querySelector('[role="alert"]'), html).toBeNull();
        expect(answered(quiz), html).toMatchObject({ kind: 'quiz_submit', score: 1 });
      }
      expect(faults).toEqual([]);
    });

    it('flashcards: bare array, wrapper objects and inline <card>', () => {
      const shapes = [
        `<didactum-flashcards><script type="application/json">[{"front":"F","back":"B"}]</script></didactum-flashcards>`,
        `<didactum-flashcards><script type="application/json">{"cards":[{"front":"F","back":"B"}]}</script></didactum-flashcards>`,
        `<didactum-flashcards data-cards='{"flashcards":[{"term":"F","definition":"B"}]}'></didactum-flashcards>`,
        `<didactum-flashcards><script type="application/json">[{"prompt":"F","a":"B"}]</script></didactum-flashcards>`,
        `<didactum-flashcards><card><front>F</front><back>B</back></card></didactum-flashcards>`,
      ];
      for (const html of shapes) {
        const deck = mount(html);
        expect(deck.querySelector('[role="alert"]'), html).toBeNull();
        expect(deck.textContent, html).toContain('F');
        key(deck, ' ');
        expect(deck.textContent, html).toContain('B');
      }
      expect(faults).toEqual([]);
    });

    it('stepper: <section>, <step title> and a JSON script', () => {
      const titles = (html: string) => {
        const stepper = mount(html);
        expect(stepper.querySelector('[role="alert"]'), html).toBeNull();
        return stepper.querySelector('.dk-step-title')!.textContent;
      };
      expect(titles('<didactum-stepper><section data-title="One">a</section></didactum-stepper>')).toBe('One');
      expect(titles('<didactum-stepper><step title="Two">b</step><step title="Three">c</step></didactum-stepper>')).toBe('Two');
      expect(
        titles('<didactum-stepper><script type="application/json">[{"title":"Four","content":"d"}]</script></didactum-stepper>'),
      ).toBe('Four');
      expect(faults).toEqual([]);
    });

    it('plot: Math./** formulas, string params, flat y window', () => {
      const plot = mount(
        `<didactum-plot fn="Math.sin(x) ** 2 + a" params='{"a":{"min":"0","max":"3","value":"1"}}' xmin="-3" xmax="3"></didactum-plot>`,
      );
      expect(plot.querySelector('[role="alert"]')).toBeNull();
      expect(plot.querySelector('.dk-curve')!.getAttribute('d')).not.toContain('NaN');
      const flat = mount(`<didactum-plot data-fn="1" data-ymin="1" data-ymax="1"></didactum-plot>`);
      expect(flat.querySelector('.dk-curve')!.getAttribute('d')).not.toContain('NaN');
      expect(faults).toEqual([]);
    });

    it('replays the historical failing blob patterns with zero faults', () => {
      document.body.innerHTML = [
        `<didactum-quiz><script type="application/json">{"questions":[{"prompt":"Q?","choices":["a","b"],"correctIndex":1,"explanation":"e","concept":"c"}]}</script></didactum-quiz>`,
        `<didactum-flashcards><script type="application/json">{"cards":[{"front":"f","back":"b","hint":"h"}]}</script></didactum-flashcards>`,
        `<didactum-quiz><question data-answer="b">Inline?<choice>a</choice><choice>b</choice></question></didactum-quiz>`,
        `<didactum-stepper><step title="S1">one</step><step title="S2">two</step></didactum-stepper>`,
        `<didactum-plot fn="Math.cos(x)" xmin="0" xmax="6"></didactum-plot>`,
      ].join('');
      for (const el of document.body.children) {
        expect(el.querySelector('[role="alert"]'), el.outerHTML).toBeNull();
      }
      expect(faults).toEqual([]);
    });
  });

  describe('slideshow deck', () => {
    const DECK = `<didactum-deck ratio="16:9" theme="chalk">
      <didactum-slide data-slide-id="intro" data-title="Intro" data-layout="hero"><h2>Orbits</h2><aside data-notes><p>Open with the launch.</p></aside></didactum-slide>
      <didactum-slide data-slide-id="burn" data-title="Burns" data-layout="split"><h2>Two burns</h2>
        <p data-build="1">Burn one</p><p data-build="2">Burn two</p><svg viewBox="0 0 10 10"><circle id="sun" r="4"/></svg></didactum-slide>
      <didactum-slide data-slide-id="check" data-title="Check" data-layout="quiz"><didactum-quiz><script type="application/json">[{"q":"Q?","options":["a","b"],"answer":0}]</script></didactum-quiz></didactum-slide>
    </didactum-deck>`;
    const active = (deck: Element) => deck.querySelector('.dk-stage > didactum-slide.is-active')!.getAttribute('data-slide-id');
    const shown = (deck: Element) =>
      [...deck.querySelectorAll('.dk-stage [data-build]')].map((el) => el.classList.contains('dk-in'));
    const go = (name: string) => key(document.body, name);

    afterEach(() => history.replaceState(null, '', '#'));

    it('steps through builds and slides forward and back, keeping the #slide.build address', () => {
      vi.useFakeTimers();
      const deck = mount(DECK);
      expect(deck.querySelector('[role="alert"]')).toBeNull();
      expect(active(deck)).toBe('intro');
      expect(location.hash).toBe('#1');
      vi.advanceTimersByTime(500);
      const trail: string[] = [];
      for (const k of ['ArrowRight', ' ', 'PageDown', 'ArrowRight']) {
        go(k);
        trail.push(location.hash);
      }
      vi.advanceTimersByTime(500);
      expect(trail).toEqual(['#2', '#2.1', '#2.2', '#3']);
      go('ArrowLeft');
      expect([active(deck), location.hash, shown(deck)]).toEqual(['burn', '#2.2', [true, true]]);
      vi.advanceTimersByTime(500);
      go('PageUp');
      expect([location.hash, shown(deck)]).toEqual(['#2.1', [true, false]]);
      const hidden = deck.querySelector('[data-build="2"]')!;
      expect(hidden.getAttribute('aria-hidden')).toBe('true');
      expect(hidden.hasAttribute('inert')).toBe(true);
      go('End');
      expect(active(deck)).toBe('check');
      go('Home');
      expect(location.hash).toBe('#1');
      expect(deck.querySelector('.dk-hud')!.textContent).toContain('1 / 3');
      expect(reports).toEqual([1, 3, 2].map((step) => ({ kind: 'step_complete', step, total: 3 })));
      expect(stored.deck).toBe(0);
    });

    it('coalesces rapid 10x slide advance to <= 1 step_complete within 500ms', () => {
      vi.useFakeTimers();
      const manySlides = Array.from(
        { length: 12 },
        (_, i) =>
          `<didactum-slide data-slide-id="s${i + 1}" data-title="Slide ${i + 1}"><h2>Slide ${i + 1}</h2><aside data-notes><p>Note ${i + 1}</p></aside></didactum-slide>`,
      ).join('');
      const deck = mount(`<didactum-deck ratio="16:9">${manySlides}</didactum-deck>`);
      expect(active(deck)).toBe('s1');

      // Flip 10 slides rapidly (each 30ms apart = 300ms total < 500ms settle window).
      for (let i = 0; i < 10; i++) {
        vi.advanceTimersByTime(30);
        go('ArrowRight');
      }
      expect(active(deck)).toBe('s11');
      // Within 500ms of the final flip, <= 1 step_complete (in fact 0 until settled).
      vi.advanceTimersByTime(499);
      const stepReportsBeforeSettle = reports.filter((r) => r.kind === 'step_complete');
      expect(stepReportsBeforeSettle.length).toBeLessThanOrEqual(1);
      expect(stepReportsBeforeSettle.length).toBe(0);

      // Once settled at 500ms, emits exactly 1 coalesced step_complete for the settled slide.
      vi.advanceTimersByTime(1);
      const stepReportsAfterSettle = reports.filter((r) => r.kind === 'step_complete');
      expect(stepReportsAfterSettle).toEqual([{ kind: 'step_complete', step: 11, total: 12 }]);
    });

    it('broadcasts live deck state, handles remote clicker commands, and wires Ask Tutor button', () => {
      const deck = mount(DECK);
      expect(deckStates.at(-1)).toEqual({
        slideIndex: 0,
        slideCount: 3,
        buildStep: 0,
        buildCount: 0,
        title: 'Intro',
        notes: 'Open with the launch.',
      });

      window.dispatchEvent(new CustomEvent('didactum:deck_cmd', { detail: 'next' }));
      expect(active(deck)).toBe('burn');
      expect(deckStates.at(-1)).toMatchObject({
        slideIndex: 1,
        slideCount: 3,
        buildStep: 0,
        buildCount: 2,
        title: 'Burns',
      });

      window.dispatchEvent(new CustomEvent('didactum:deck_cmd', { detail: 'notes' }));
      expect(deck.querySelector<HTMLElement>('.dk-notes')!.hidden).toBe(false);
      window.dispatchEvent(new CustomEvent('didactum:deck_cmd', { detail: 'overview' }));
      expect(deck.querySelector<HTMLElement>('.dk-grid')!.hidden).toBe(false);

      const askBtn = deck.querySelector<HTMLButtonElement>('.dk-hud .dk-ask')!;
      expect(askBtn).not.toBeNull();
      askBtn.click();
      expect(asked).toHaveLength(1);
      expect(asked[0].prompt).toContain('Burns');
      expect(asked[0].context).toMatchObject({ slideIndex: 1, slideCount: 3, slideTitle: 'Burns' });
    });

    it('toggles the overview grid and notes drawer, and jumps from a thumbnail', () => {
      const deck = mount(DECK);
      const grid = deck.querySelector<HTMLElement>('.dk-grid')!;
      const notes = deck.querySelector<HTMLElement>('.dk-notes')!;
      go('n');
      expect(notes.hidden).toBe(false);
      expect(notes.textContent).toContain('Open with the launch.');
      go('g');
      expect(grid.hidden).toBe(false);
      const thumbs = grid.querySelectorAll('.dk-thumb');
      expect(thumbs).toHaveLength(3);
      expect(thumbs[0].getAttribute('aria-current')).toBe('true');
      // Thumbnails are settled copies: no duplicate ids, no live widgets.
      expect(grid.querySelector('#sun')).toBeNull();
      expect(grid.querySelector('didactum-quiz')).toBeNull();
      expect(document.querySelectorAll('didactum-quiz')).toHaveLength(1);
      go('Escape');
      expect([grid.hidden, notes.hidden]).toEqual([true, true]);
      go('G');
      (grid.querySelectorAll('.dk-thumb')[2] as HTMLButtonElement).click();
      expect([grid.hidden, active(deck), location.hash]).toEqual([true, 'check', '#3']);
      expect(notes.textContent).toBe('\u2014');
    });

    it('keeps navigating when history is locked down in an origin "null" frame', () => {
      const original = history.replaceState;
      history.replaceState = () => {
        throw new DOMException('denied', 'SecurityError');
      };
      try {
        const deck = mount(DECK);
        expect(deck.querySelector('[role="alert"]')).toBeNull();
        expect(() => go('ArrowRight')).not.toThrow();
        go('ArrowRight');
        expect([active(deck), shown(deck)]).toEqual(['burn', [true, false]]);
        expect(faults).toEqual([]);
      } finally {
        history.replaceState = original;
      }
    });

    it('restores the exact state from a deep link, a stable slide id or the saved slide', () => {
      history.replaceState(null, '', '#2.1');
      let deck = mount(DECK);
      expect([active(deck), shown(deck)]).toEqual(['burn', [true, false]]);
      history.replaceState(null, '', '#check');
      deck = mount(DECK);
      expect(active(deck)).toBe('check');
      history.replaceState(null, '', '#99');
      stored.deck = 1;
      deck = mount(DECK);
      expect([active(deck), shown(deck)]).toEqual(['burn', [false, false]]);
    });

    it('advances on plain clicks and on clicker keys, but leaves controls and held keys alone', () => {
      const deck = mount(DECK);
      const stage = deck.querySelector('.dk-stage')!;
      stage.querySelector('h2')!.dispatchEvent(new MouseEvent('click', { bubbles: true, detail: 1 }));
      expect(active(deck)).toBe('burn');
      deck.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowRight', repeat: true, bubbles: true }));
      expect(location.hash).toBe('#2');
      go('End');
      const option = deck.querySelector('.dk-option') as HTMLButtonElement;
      key(option, ' ');
      option.click();
      expect(location.hash).toBe('#3');
      expect(reports.at(-1)).toMatchObject({ kind: 'quiz_submit', score: 1 });
    });

    it('scales the reference stage to the box it is given and centers exact W x H on wide viewports', () => {
      const deck = mount(DECK);
      Object.defineProperties(deck, {
        clientWidth: { value: 640, configurable: true },
        clientHeight: { value: 480, configurable: true },
      });
      window.dispatchEvent(new Event('resize'));
      const stage = deck.querySelector<HTMLElement>('.dk-stage')!;
      expect(deck.style.getPropertyValue('--stage-scale')).toBe('0.5');
      expect(stage.style.width).toBe('1280px');
      expect(stage.style.transform).toBe('translate(0px,60px) scale(0.5)');

      // Wide viewport: stage stays exact 1280px wide and centers horizontally instead of stretching.
      Object.defineProperties(deck, {
        clientWidth: { value: 1920, configurable: true },
        clientHeight: { value: 720, configurable: true },
      });
      window.dispatchEvent(new Event('resize'));
      expect(deck.style.getPropertyValue('--stage-scale')).toBe('1');
      expect(stage.style.width).toBe('1280px');
      expect(stage.style.transform).toBe('translate(320px,0px) scale(1)');

      expect(mount('<didactum-deck></didactum-deck>').querySelector('[role="alert"]')).not.toBeNull();
      expect(faults[0]).toContain('didactum-deck');
    });

    it('falls back to .is-expanded when fullscreen rejects or is unavailable, and exits on Escape', async () => {
      const deck = mount(DECK);
      (deck as any).requestFullscreen = () => Promise.reject(new DOMException('denied', 'NotAllowedError'));
      const fullBtn = deck.querySelector<HTMLButtonElement>('button[aria-label="Fullscreen (F)"]')!;
      fullBtn.click();
      await Promise.resolve();
      await Promise.resolve();
      expect(deck.classList.contains('is-expanded')).toBe(true);

      // Escape exits expanded mode.
      go('Escape');
      expect(deck.classList.contains('is-expanded')).toBe(false);

      // When requestFullscreen is unavailable in a sandboxed iframe, 'f' toggles .is-expanded directly.
      (deck as any).requestFullscreen = undefined;
      go('f');
      expect(deck.classList.contains('is-expanded')).toBe(true);
      go('f');
      expect(deck.classList.contains('is-expanded')).toBe(false);
    });
  });

  describe('perspectives switcher', () => {
    const HTML = `<didactum-perspectives>
      <section data-label="Intuition">Intuition body</section>
      <section data-title="Visual Lab">Visual body</section>
      <section title="Formal">Formal body</section>
    </didactum-perspectives>`;

    it('renders pill tabs, switches on click & Arrow/Home/End keys, dispatches resize, and persists store key', () => {
      const persp = mount(HTML);
      const tablist = persp.querySelector('[role="tablist"]')!;
      const tabs = [...persp.querySelectorAll<HTMLButtonElement>('[role="tab"]')];
      const panels = [...persp.querySelectorAll<HTMLElement>('[role="tabpanel"]')];
      expect(tabs.map((t) => t.textContent)).toEqual(['Intuition', 'Visual Lab', 'Formal']);
      expect(tabs.map((t) => t.getAttribute('aria-selected'))).toEqual(['true', 'false', 'false']);
      expect(panels.map((p) => p.hidden)).toEqual([false, true, true]);

      let resizes = 0;
      const onResize = () => resizes++;
      window.addEventListener('resize', onResize);
      try {
        tabs[1].click();
        expect(tabs.map((t) => t.getAttribute('aria-selected'))).toEqual(['false', 'true', 'false']);
        expect(panels.map((p) => p.hidden)).toEqual([true, false, true]);
        expect(stored.persp).toBe(1);
        expect(resizes).toBe(1);

        key(tablist, 'ArrowRight');
        expect(tabs[2].getAttribute('aria-selected')).toBe('true');
        expect(panels[2].hidden).toBe(false);
        expect(stored.persp).toBe(2);
        expect(resizes).toBe(2);

        // Wraps from last to first on ArrowRight and first to last on ArrowLeft.
        key(tablist, 'ArrowRight');
        expect(tabs[0].getAttribute('aria-selected')).toBe('true');
        key(tablist, 'ArrowLeft');
        expect(tabs[2].getAttribute('aria-selected')).toBe('true');
        key(tablist, 'Home');
        expect(tabs[0].getAttribute('aria-selected')).toBe('true');
        key(tablist, 'End');
        expect(tabs[2].getAttribute('aria-selected')).toBe('true');
      } finally {
        window.removeEventListener('resize', onResize);
      }
    });

    it('restores saved lens and isolates keys for multiple instances on one page', () => {
      stored.persp = 2;
      stored['persp-2'] = 1;
      document.body.innerHTML = `${HTML}${HTML}`;
      const [first, second] = [...document.body.querySelectorAll('didactum-perspectives')];
      expect([...first.querySelectorAll<HTMLElement>('[role="tabpanel"]')].map((p) => p.hidden)).toEqual([true, true, false]);
      expect([...second.querySelectorAll<HTMLElement>('[role="tabpanel"]')].map((p) => p.hidden)).toEqual([true, false, true]);
      (second.querySelectorAll<HTMLButtonElement>('[role="tab"]')[0]).click();
      expect(stored['persp-2']).toBe(0);
      expect(stored.persp).toBe(2);
    });
  });

  describe('DidactumKit.animate', () => {
    const fakeCtx = () => ({ setTransform: vi.fn() }) as unknown as CanvasRenderingContext2D;
    const origMatchMedia = window.matchMedia;
    const origDpr = window.devicePixelRatio;
    const origHidden = Object.getOwnPropertyDescriptor(document, 'hidden');

    const setHidden = (val: boolean) => {
      Object.defineProperty(document, 'hidden', { value: val, configurable: true });
    };
    const setReducedMotion = (matches: boolean) => {
      window.matchMedia = vi.fn().mockReturnValue({ matches }) as any;
    };

    beforeEach(() => {
      setReducedMotion(false);
      setHidden(false);
    });

    afterEach(() => {
      window.matchMedia = origMatchMedia;
      Object.defineProperty(window, 'devicePixelRatio', { value: origDpr, configurable: true });
      if (origHidden) Object.defineProperty(document, 'hidden', origHidden);
      else delete (document as any).hidden;
    });

    it('renders HiDPI frames, supports play/pause/seek/speed, auto-pauses on visibilitychange, and cleans up on destroy', () => {
      const rafQueue: FrameRequestCallback[] = [];
      const rafSpy = vi.spyOn(window, 'requestAnimationFrame').mockImplementation((cb) => {
        rafQueue.push(cb);
        return rafQueue.length;
      });
      const cancelSpy = vi.spyOn(window, 'cancelAnimationFrame').mockImplementation(() => {});
      const stepRaf = (now: number) => {
        const cb = rafQueue.shift();
        if (cb) cb(now);
      };

      try {
        Object.defineProperty(window, 'devicePixelRatio', { value: 2, configurable: true });
        const host = mount('<div class="dk-player"><canvas class="dk-canvas" width="300" height="150"></canvas></div>');
        const canvas = host.querySelector('canvas')!;
        const ctx = fakeCtx();
        vi.spyOn(canvas, 'getContext').mockReturnValue(ctx);
        canvas.getBoundingClientRect = () => ({ width: 400, height: 200 } as DOMRect);
        document.documentElement.style.setProperty('--dk-accent', '#f7d16c');

        const frames: any[] = [];
        const draw = vi.fn((_c: any, s: any) => frames.push(s));
        const ctrl = (window as any).DidactumKit.animate(canvas, draw, {
          duration: 10,
          captions: [
            { at: 0, text: 'Launch' },
            { at: 4, text: 'Cruise' },
            { at: 8, text: 'Orbit' },
          ],
        });

        expect(canvas.width).toBe(800);
        expect(canvas.height).toBe(400);
        expect((ctx as any).setTransform).toHaveBeenCalledWith(2, 0, 0, 2, 0, 0);
        expect(frames[0]).toMatchObject({ t: 0, w: 400, h: 200, progress: 0, playing: true });
        expect(frames[0].colors.accent).toBe('#f7d16c');
        expect(host.querySelector('.dk-caption')!.textContent).toBe('Launch');
        expect(host.querySelector('.dk-player-bar input[type="range"]')).not.toBeNull();

        // Advance rAF frames and verify speed multiplier.
        stepRaf(1000);
        stepRaf(1050); // +0.05s at 1x
        expect(frames[frames.length - 1].t).toBeCloseTo(0.05, 5);
        ctrl.setSpeed(2);
        stepRaf(1100); // +0.05s * 2x = +0.10s -> 0.15s
        expect(frames[frames.length - 1].t).toBeCloseTo(0.15, 5);

        // Seek updates state, scrubber, and synced caption.
        ctrl.seek(5);
        expect(frames[frames.length - 1]).toMatchObject({ t: 5, progress: 0.5 });
        expect(host.querySelector('.dk-caption')!.textContent).toBe('Cruise');
        ctrl.seek(8.5);
        expect(host.querySelector('.dk-caption')!.textContent).toBe('Orbit');

        // visibilitychange auto-pauses when document becomes hidden.
        const countBeforeHide = draw.mock.calls.length;
        setHidden(true);
        document.dispatchEvent(new Event('visibilitychange'));
        expect(cancelSpy).toHaveBeenCalled();
        expect(host.querySelector<HTMLButtonElement>('.dk-player-bar button')!.getAttribute('aria-label')).toBe('Play');
        stepRaf(1200);
        expect(draw.mock.calls.length).toBe(countBeforeHide);

        // Manual pause/play cycle works when visible again.
        setHidden(false);
        ctrl.play();
        expect(host.querySelector<HTMLButtonElement>('.dk-player-bar button')!.getAttribute('aria-label')).toBe('Pause');
        ctrl.pause();
        expect(host.querySelector<HTMLButtonElement>('.dk-player-bar button')!.getAttribute('aria-label')).toBe('Play');

        // destroy() removes injected controls and blocks further draws.
        const countBeforeDestroy = draw.mock.calls.length;
        ctrl.destroy();
        expect(host.querySelector('.dk-player-bar')).toBeNull();
        expect(host.querySelector('.dk-caption')).toBeNull();
        ctrl.seek(1);
        ctrl.play();
        expect(draw.mock.calls.length).toBe(countBeforeDestroy);
      } finally {
        rafSpy.mockRestore();
        cancelSpy.mockRestore();
        document.documentElement.style.removeProperty('--dk-accent');
      }
    });

    it('renders a settled still frame under prefers-reduced-motion without auto-playing, while allowing manual seek', () => {
      setReducedMotion(true);
      const rafSpy = vi.spyOn(window, 'requestAnimationFrame');
      try {
        const host = mount('<div class="dk-player"><canvas width="320" height="180"></canvas></div>');
        const canvas = host.querySelector('canvas')!;
        vi.spyOn(canvas, 'getContext').mockReturnValue(fakeCtx());

        const states: any[] = [];
        const ctrl = (window as any).DidactumKit.animate(
          canvas,
          (_c: any, s: any) => states.push(s),
          {
            duration: 10,
            captions: [
              { at: 0, text: 'Start' },
              { at: 6, text: 'Settled' },
            ],
          },
        );
        expect(rafSpy).not.toHaveBeenCalled();
        expect(states).toHaveLength(1);
        expect(states[0]).toMatchObject({ t: 6.5, progress: 0.65, playing: false });
        expect(host.querySelector('.dk-caption')!.textContent).toBe('Settled');

        ctrl.seek(1);
        expect(states[1]).toMatchObject({ t: 1, progress: 0.1, playing: false });
        expect(host.querySelector('.dk-caption')!.textContent).toBe('Start');

        // Appearance changes repaint canvas at current time without resetting animation state.
        document.documentElement.setAttribute('data-skin', 'modern');
        window.dispatchEvent(new CustomEvent('didactum:appearance', { detail: { theme: 'dark', skin: 'modern' } }));
        expect(states.length).toBeGreaterThanOrEqual(3);
        expect(states[states.length - 1]).toMatchObject({ t: 1, progress: 0.1, playing: false });
        ctrl.destroy();
      } finally {
        rafSpy.mockRestore();
      }
    });
  });

  it('keeps only safe SVG from model-written markup', () => {
    const svg = (body: string, ns = 'http://www.w3.org/2000/svg') => `<svg xmlns="${ns}">${body}</svg>`;
    expect(parseSafeSvg(svg('<rect/>', 'http://www.w3.org/1999/xhtml'))).toBeNull();
    const root = parseSafeSvg(
      svg('<rect xmlns="http://www.w3.org/1999/xhtml"/><circle r="1" fill="image(https://x.test/y.png)" style="fill: -webkit-cross-fade(red, blue)"/>'),
    )!;
    expect([...root.children].map((c) => [c.localName, c.getAttributeNames()])).toEqual([['circle', ['r']]]);
  });

  it('formats math as elements, never as markup', () => {
    const span = mount('<span></span>');
    span.textContent = '\\frac{-b \\pm \\sqrt{\\Delta}}{2a} \\le x_1^{2} <img src=x>';
    const render = (window as any).DidactumKit.renderMath;
    render(span);
    render(span);
    expect(span.querySelector('.dk-frac .dk-num .dk-rad')!.textContent).toBe('Δ');
    expect(span.querySelector('sub')!.textContent).toBe('1');
    expect(span.querySelector('sup')!.textContent).toBe('2');
    expect(span.textContent).toContain('±');
    expect(span.textContent).toContain('≤');
    expect(span.querySelector('img')).toBeNull();

    const spaced = mount('<span data-math="\\left( x \\, \\text{ m/s} \\right."></span>');
    render(spaced);
    expect(spaced.textContent).toBe('( x \u2009  m/s ');
  });

  describe('headless DOM execution under strict CSP', () => {
    // 24 KiB ceiling absorbs Node 22 vs Node 26 zlib variance (~220 B) while guarding real bundle growth.
    const CORE_GZIP_BUDGET_BYTES = 26_624;
    // @ts-expect-error no @types/node in runtime package; vitest runs on Node
    const runtimeDir = resolve(__dirname, '..');
    const assetsDir = resolve(runtimeDir, '..', 'assets');

    function strictPageCsp(contentOrigin: string): string {
      return [
        "default-src 'none'",
        `script-src ${contentOrigin} 'unsafe-inline' 'wasm-unsafe-eval'`,
        `style-src ${contentOrigin} 'unsafe-inline'`,
        `img-src ${contentOrigin} data: blob:`,
        `font-src ${contentOrigin} data:`,
        `media-src ${contentOrigin} blob:`,
        "connect-src 'none'",
        "frame-src 'none'",
        "form-action 'none'",
        "base-uri 'none'",
        'sandbox allow-scripts allow-forms allow-modals allow-downloads',
        "frame-ancestors 'none'",
      ].join('; ');
    }

    function parseCspDirectives(header: string): Map<string, string[]> {
      const map = new Map<string, string[]>();
      for (const part of header.split(';')) {
        const tokens = part.trim().split(/\s+/).filter(Boolean);
        if (!tokens.length) continue;
        map.set(tokens[0].toLowerCase(), tokens.slice(1));
      }
      return map;
    }

    async function loadUnderStrictCsp(bodyHtml: string, opts: { lockStorage?: boolean; lockHistory?: boolean } = {}) {
      execFileSync('node', ['build.mjs'], { cwd: runtimeDir });
      const runtimeJs = readFileSync(resolve(assetsDir, 'runtime.js'));
      const kitJs = readFileSync(resolve(assetsDir, 'kit.js'));
      const kitCss = readFileSync(resolve(assetsDir, 'kit.css'));

      const gzipTotal =
        gzipSync(runtimeJs, { level: 9 }).length +
        gzipSync(kitJs, { level: 9 }).length +
        gzipSync(kitCss, { level: 9 }).length;
      expect(gzipTotal).toBeLessThanOrEqual(CORE_GZIP_BUDGET_BYTES);

      const cspViolations: string[] = [];
      const jsdomErrors: string[] = [];
      const virtualConsole = new VirtualConsole();
      virtualConsole.on('jsdomError', (err: Error) => {
        jsdomErrors.push(err.message);
      });
      let contentOrigin = '';
      let activeCsp = '';

      const server = createServer((req: any, res: any) => {
        const origin = `http://${req.headers.host}`;
        const csp = strictPageCsp(origin);
        if (req.url === '/__didactum/runtime.test.js') {
          res.writeHead(200, { 'Content-Type': 'text/javascript; charset=utf-8', 'Content-Security-Policy': csp });
          res.end(runtimeJs);
          return;
        }
        if (req.url === '/__didactum/kit.test.js') {
          res.writeHead(200, { 'Content-Type': 'text/javascript; charset=utf-8', 'Content-Security-Policy': csp });
          res.end(kitJs);
          return;
        }
        if (req.url === '/__didactum/kit.test.css') {
          res.writeHead(200, { 'Content-Type': 'text/css; charset=utf-8', 'Content-Security-Policy': csp });
          res.end(kitCss);
          return;
        }
        const boot = JSON.stringify({
          protocol: 2,
          appOrigins: ['tauri://localhost'],
          explainerId: 'exp-csp',
          slug: 'csp-suite',
          version: 1,
          theme: 'dark',
          state: {},
          store: {},
        });
        const html = [
          '<!doctype html><html lang="en"><head><meta charset="utf-8">',
          `<script>window.__DIDACTUM__=${boot};</script>`,
          `<link rel="stylesheet" href="${origin}/__didactum/kit.test.css">`,
          `<script src="${origin}/__didactum/runtime.test.js"></script>`,
          `<script src="${origin}/__didactum/kit.test.js"></script>`,
          `</head><body>${bodyHtml}</body></html>`,
        ].join('');
        res.writeHead(200, { 'Content-Type': 'text/html; charset=utf-8', 'Content-Security-Policy': csp });
        res.end(html);
      });

      await new Promise<void>((res) => server.listen(0, '127.0.0.1', () => res()));
      const addr = server.address() as { port: number };
      contentOrigin = `http://127.0.0.1:${addr.port}`;
      activeCsp = strictPageCsp(contentOrigin);
      const directives = parseCspDirectives(activeCsp);

      class CspResourceLoader extends ResourceLoader {
        fetch(url: string, options: any) {
          const el = options?.element;
          if (!el) {
            // Top-level document load on contentOrigin (navigation is not governed by default-src).
            return url.startsWith(`${contentOrigin}/`)
              ? super.fetch(url, options)
              : Promise.reject(new Error(`Unexpected top-level URL: ${url}`));
          }
          const tag = el.tagName?.toLowerCase() ?? '';
          const directive =
            tag === 'script'
              ? 'script-src'
              : tag === 'link'
                ? 'style-src'
                : tag === 'img'
                  ? 'img-src'
                  : tag === 'iframe' || tag === 'frame'
                    ? 'frame-src'
                    : 'default-src';
          const allowed = directives.get(directive) ?? directives.get('default-src') ?? [];
          const ok = allowed.some((src) => {
            if (src === "'none'") return false;
            if (src === 'data:' || src === 'blob:') return url.startsWith(src);
            return !src.startsWith("'") && url.startsWith(`${src}/`);
          });
          if (!ok) {
            const msg = `CSP ${directive} blocked: ${url}`;
            cspViolations.push(msg);
            return Promise.reject(new Error(msg));
          }
          return super.fetch(url, options);
        }
      }

      let dom: JSDOM;
      try {
        dom = await JSDOM.fromURL(`${contentOrigin}/s/csp-suite/v/1/`, {
          runScripts: 'dangerously',
          resources: new CspResourceLoader(),
          virtualConsole,
          beforeParse(win: any) {
            (win as any).TextEncoder = TextEncoder;
            (win as any).TextDecoder = TextDecoder;
            // Enforce script-src without 'unsafe-eval'
            (win as any).eval = () => {
              cspViolations.push('CSP script-src blocked eval');
              throw new EvalError("Refused to evaluate a string as JavaScript because 'unsafe-eval' is not an allowed source");
            };
            (win as any).Function = function () {
              cspViolations.push('CSP script-src blocked Function');
              throw new EvalError("Refused to evaluate a string as JavaScript because 'unsafe-eval' is not an allowed source");
            };
            // Enforce connect-src 'none'
            (win as any).fetch = (input: unknown) => {
              cspViolations.push(`CSP connect-src blocked fetch(${String(input)})`);
              return Promise.reject(new DOMException('Refused to connect by CSP', 'NetworkError'));
            };
            (win as any).XMLHttpRequest = class {
              open(_m: string, u: string) {
                cspViolations.push(`CSP connect-src blocked XHR(${u})`);
                throw new DOMException('Refused to connect by CSP', 'NetworkError');
              }
            };
            (win as any).WebSocket = class {
              constructor(u: string) {
                cspViolations.push(`CSP connect-src blocked WebSocket(${u})`);
                throw new DOMException('Refused to connect by CSP', 'SecurityError');
              }
            };
            if (opts.lockStorage) {
              const deny = () => {
                throw new DOMException("Failed to read 'localStorage': sandboxed opaque origin", 'SecurityError');
              };
              Object.defineProperty(win, 'localStorage', { get: deny, configurable: true });
              Object.defineProperty(win, 'sessionStorage', { get: deny, configurable: true });
            }
            if (opts.lockHistory) {
              win.history.replaceState = () => {
                throw new DOMException('Blocked in opaque origin', 'SecurityError');
              };
            }
          },
        });
      } catch (err) {
        await new Promise<void>((res) => server.close(() => res()));
        throw err;
      }

      await new Promise<void>((res) => {
        if (dom.window.document.readyState === 'complete') res();
        else dom.window.addEventListener('load', () => res(), { once: true });
      });

      return {
        dom,
        win: dom.window,
        doc: dom.window.document,
        cspHeader: activeCsp,
        cspViolations,
        jsdomErrors,
        gzipTotal,
        close: async () => {
          (dom.window as any).Didactum?.destroy?.();
          dom.window.close();
          await new Promise<void>((res) => server.close(() => res()));
        },
      };
    }

    it('boots runtime + kit + css from loopback server under strict CSP within <=24 KiB gzip and blocks eval/egress', async () => {
      const ctx = await loadUnderStrictCsp(
        `<main class="dk-page">
          <h1>CSP Sandbox Lesson</h1>
          <p>Energy <span class="math">E = mc^2</span></p>
          <didactum-quiz><script type="application/json">[{"q":"2+3?","options":["4","5"],"answer":1,"explanation":"Sum is 5."}]</script></didactum-quiz>
          <didactum-flashcards><script type="application/json">[{"front":"F","back":"B","hint":"H"}]</script></didactum-flashcards>
          <didactum-stepper><section data-title="S1">One</section><section data-title="S2">Two</section></didactum-stepper>
          <didactum-plot data-fn="a*x^2" data-params='{"a":{"min":1,"max":3,"value":2}}'></didactum-plot>
          <didactum-perspectives><section data-label="Intuition">Int</section><section data-label="Formal">Frm</section></didactum-perspectives>
          <table><thead><tr><th>Col</th></tr></thead><tbody><tr><td>Val</td></tr></tbody></table>
        </main>`,
        { lockStorage: true, lockHistory: true },
      );

      try {
        const { win, doc, cspHeader, cspViolations, jsdomErrors, gzipTotal } = ctx;
        expect(gzipTotal).toBeLessThanOrEqual(CORE_GZIP_BUDGET_BYTES);
        expect(cspHeader).toContain("connect-src 'none'");
        expect(cspHeader).toContain("frame-src 'none'");
        expect(cspHeader).toContain('sandbox allow-scripts allow-forms allow-modals allow-downloads');
        expect(cspViolations).toEqual([]);
        expect(jsdomErrors).toEqual([]);
        expect(doc.querySelectorAll('[role="alert"]')).toHaveLength(0);

        // Runtime + Storage polyfill + Referrer hardening + Study Kit globals active
        expect((win as any).Didactum?.id).toBe('exp-csp');
        expect((win as any).DidactumKit?.renderMath).toBeTypeOf('function');
        expect(doc.querySelector('meta[name="referrer"]')?.getAttribute('content')).toBe('no-referrer');
        win.localStorage.setItem('csp_probe', 'ok');
        expect(win.localStorage.getItem('csp_probe')).toBe('ok');

        // Interactive widgets work end-to-end inside the CSP sandbox without eval or network access
        const quizBtn = [...doc.querySelectorAll('didactum-quiz button.dk-option')].find((b) => b.textContent === '5') as HTMLButtonElement;
        quizBtn.click();
        expect(doc.querySelector('didactum-quiz .dk-summary')?.textContent).toContain('100%');

        const cardBtn = doc.querySelector('didactum-flashcards .dk-card') as HTMLButtonElement;
        cardBtn.click();
        expect(doc.querySelector('didactum-flashcards .dk-card')?.textContent).toBe('B');

        const nextStepBtn = [...doc.querySelectorAll('didactum-stepper button')].find((b) => b.textContent === 'Next') as HTMLButtonElement;
        nextStepBtn.click();
        expect(doc.querySelector('didactum-stepper .dk-step-title')?.textContent).toBe('S2');

        const slider = doc.querySelector('didactum-plot input[type="range"]') as HTMLInputElement;
        const curveBefore = doc.querySelector('didactum-plot .dk-curve')?.getAttribute('d');
        slider.value = '3';
        slider.dispatchEvent(new win.Event('input'));
        const curveAfterSlider = doc.querySelector('didactum-plot .dk-curve')?.getAttribute('d');
        expect(curveAfterSlider).not.toBe(curveBefore);

        // Live theme/skin switch repaints <didactum-plot> SVG without losing slider state.
        const curveElBefore = doc.querySelector('didactum-plot .dk-curve');
        doc.documentElement.setAttribute('data-skin', 'modern');
        win.dispatchEvent(new win.CustomEvent('didactum:appearance', { detail: { theme: 'dark', skin: 'modern' } }));
        const curveElAfter = doc.querySelector('didactum-plot .dk-curve');
        expect(curveElAfter).not.toBe(curveElBefore);
        expect(curveElAfter?.getAttribute('d')).toBe(curveAfterSlider);
        expect(slider.value).toBe('3');

        expect(doc.querySelector('.math sup')?.textContent).toBe('2');

        // Verify strict CSP actively blocks eval, network egress, and external scripts
        expect(() => (win as any).eval('1+1')).toThrow();
        await expect((win as any).fetch('http://127.0.0.1:1/leak')).rejects.toThrow();
        const extScript = doc.createElement('script');
        extScript.src = 'https://example.com/blocked.js';
        doc.head.appendChild(extScript);
        await new Promise((r) => setTimeout(r, 20));
        expect(cspViolations.some((v) => v.includes('script-src blocked: https://example.com/blocked.js'))).toBe(true);
      } finally {
        await ctx.close();
      }
    });

    it('enforces computed layout, grid, and overflow contracts on real upgraded kit elements under CSP', async () => {
      const ctx = await loadUnderStrictCsp(
        `<didactum-deck ratio="16:9" theme="chalk">
          <didactum-slide data-slide-id="s1" data-layout="split">
            <h2>Split Slide</h2>
            <div class="dk-body"><p>LongUnbreakableTokenInsideBody</p></div>
            <figure class="dk-visual"><svg viewBox="0 0 10 10"><circle r="4"/></svg></figure>
          </didactum-slide>
          <didactum-slide data-slide-id="s2" data-layout="compare">
            <h2>Compare Slide</h2>
            <div class="dk-body"><p>Left</p><p>Right</p></div>
          </didactum-slide>
          <didactum-slide data-slide-id="s3" data-layout="quiz">
            <h2>Check</h2>
            <didactum-quiz><script type="application/json">[{"q":"1+1?","options":["2","3"],"answer":0}]</script></didactum-quiz>
          </didactum-slide>
        </didactum-deck>
        <didactum-perspectives>
          <section data-label="Conceptual Overview With Long Label">Body A</section>
          <section data-title="Formal">Body B</section>
        </didactum-perspectives>
        <table><thead><tr><th>A</th><th>B</th></tr></thead><tbody><tr><td>1</td><td>2</td></tr></tbody></table>`,
        { lockStorage: true, lockHistory: true },
      );

      try {
        const { win, doc, cspViolations, jsdomErrors } = ctx;
        const cs = (el: Element) => win.getComputedStyle(el);
        expect(cspViolations).toEqual([]);
        expect(jsdomErrors).toEqual([]);
        expect(doc.querySelectorAll('[role="alert"]')).toHaveLength(0);

        // html uses block flow (not display:flex) with overflow-x:clip
        const htmlCs = cs(doc.documentElement);
        expect(htmlCs.overflowX).toBe('clip');
        expect(htmlCs.display).not.toBe('flex');

        // body:has(> didactum-deck) widens to min(76rem, 100%) and deck never uses negative calc margins
        expect(cs(doc.body).maxWidth).toBe('min(76rem,100%)');
        const deck = doc.querySelector('didactum-deck')!;
        const deckCs = cs(deck);
        expect(deckCs.width).toBe('100%');
        expect(deckCs.maxWidth).toBe('100%');
        expect(deckCs.marginLeft).not.toContain('calc(');
        expect(deckCs.marginRight).not.toContain('calc(');

        // didactum-slide allows vertical scroll and clips horizontal overflow; split/compare use minmax(0,1fr)
        const slides = [...doc.querySelectorAll('didactum-slide')];
        expect(slides).toHaveLength(3);
        for (const slide of slides.slice(0, 2)) {
          const slideCs = cs(slide);
          expect(slideCs.overflowY).toBe('auto');
          expect(slideCs.overflowX).toBe('hidden');
          expect(slideCs.gridTemplateColumns).toBe('minmax(0,1fr) minmax(0,1fr)');
        }
        expect(cs(slides[2]).overflowY).toBe('auto');
        expect(cs(slides[2]).overflowX).toBe('hidden');

        // Slide children, .dk-body, .dk-visual harden against grid blowout
        for (const el of [
          doc.querySelector('didactum-slide h2')!,
          doc.querySelector('.dk-body')!,
          doc.querySelector('.dk-visual')!,
        ]) {
          const elCs = cs(el);
          expect(elCs.minWidth).toBe('0');
          expect(elCs.maxWidth).toBe('100%');
          expect(elCs.overflowWrap).toBe('break-word');
        }

        // Tables scroll horizontally inside block box; perspective tabs wrap instead of overflowing
        const tableCs = cs(doc.querySelector('table')!);
        expect(tableCs.display).toBe('block');
        expect(tableCs.overflowX).toBe('auto');

        const tabCs = cs(doc.querySelector('.dk-persp-tab')!);
        expect(tabCs.maxWidth).toBe('100%');
        expect(tabCs.whiteSpace).toBe('normal');

        // Deck navigation works inside locked-down sandboxed DOM
        win.document.body.dispatchEvent(new win.KeyboardEvent('keydown', { key: 'ArrowRight', bubbles: true, cancelable: true }));
        expect(doc.querySelector('.dk-stage > didactum-slide.is-active')?.getAttribute('data-slide-id')).toBe('s2');
      } finally {
        await ctx.close();
      }
    });

    it('renders inline **bold** and `code` cleanly on flashcard faces without breaking math or multiplication', () => {
      mount(`
        <didactum-flashcards>
          <script type="application/json">
            [{"front":"What is a **hydroxyl** group (\`-OH\`) in $H_2O$ when a*b*c = 2*3*4?","back":"**Alcohol** functional group"}]
          </script>
        </didactum-flashcards>
      `);
      const face = document.querySelector('didactum-flashcards .dk-card')!;
      expect(face.textContent).not.toContain('**');
      expect(face.textContent).not.toContain('`-OH`');
      expect(face.querySelector('strong')?.textContent).toBe('hydroxyl');
      expect(face.querySelector('code')?.textContent).toBe('-OH');
      expect(face.querySelector('em')).toBeNull();
      expect(face.querySelector('.dk-math')).not.toBeNull();
      expect(face.textContent).toContain('a*b*c = 2*3*4');
    });
  });
});
