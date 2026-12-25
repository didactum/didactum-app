import { afterEach, beforeAll, beforeEach, describe, expect, it } from 'vitest';
import { matches } from '../src/solve.js';

describe('didactum-solve symbolic grading, multi-step checkpoints, and traps', () => {
  let reports: any[];
  let asked: { prompt: string; context?: Record<string, unknown> }[];
  let stored: Record<string, unknown>;

  beforeAll(async () => {
    (HTMLCanvasElement.prototype as any).getContext = () => null;
    await import('../src/solve.js');
  });

  beforeEach(() => {
    reports = [];
    asked = [];
    stored = {};
    (window as any).Didactum = {
      reportProgress: (r: unknown) => {
        reports.push(r);
        return Promise.resolve({ ok: true, id: 'p1' });
      },
      reportFault: () => {},
      askTutor: (prompt: string, context?: Record<string, unknown>) => {
        asked.push({ prompt, context });
        return Promise.resolve({ ok: true, id: 'a1' });
      },
      store: {
        get: (k: string) => stored[k],
        set: (k: string, v: unknown) => (stored[k] = v),
      },
    };
  });

  afterEach(() => {
    document.body.innerHTML = '';
    delete (window as any).Didactum;
  });

  const mount = (html: string) => {
    document.body.innerHTML = html;
    return document.body.firstElementChild as HTMLElement;
  };
  const submit = (root: Element, value: string) => {
    const input = root.querySelector('input') as HTMLInputElement;
    input.value = value;
    const btn = [...root.querySelectorAll('button')].find((b) => b.textContent === 'Finish')!;
    btn.click();
  };

  it('matches equivalent numbers, fractions, constants, and multi-variable algebraic forms', () => {
    expect(matches('0.5', '1/2')).toBe(true);
    expect(matches('0,5', '1/2')).toBe(true);
    expect(matches('6/8', '3/4')).toBe(true);
    expect(matches('1.5e-2', '3/200')).toBe(true);
    expect(matches('2π', '2*pi')).toBe(true);
    expect(matches('pi', '3.14', 0.01)).toBe(true);
    expect(matches('ln(e^2)', '2')).toBe(true);
    expect(matches('2x + 6', '2*(x + 3)')).toBe(true);
    expect(matches('x^2 + 2*x*y + y^2', '(x + y)^2')).toBe(true);
    expect(matches('c*(a + b)', 'a*c + b*c')).toBe(true);
    expect(matches('1', 'sin(x)^2 + cos(x)^2')).toBe(true);
    expect(matches('x^(1/2)', 'sqrt(x)')).toBe(true);
    expect(matches('paris', 'Paris')).toBe(true);

    // Rejects algebraic traps, domain mismatches, unknown variables, and injections.
    expect(matches('2x + 3', '2*(x + 3)')).toBe(false);
    expect(matches('x', 'sqrt(x^2)')).toBe(false);
    expect(matches('sqrt(a)*sqrt(b)', 'sqrt(a*b)')).toBe(false);
    expect(matches('abs(a)+abs(b)', 'abs(a+b)')).toBe(false);
    expect(matches('2*y', '2*x')).toBe(false);
    expect(matches('alert(1)', 'x + 1')).toBe(false);
    expect(matches('London', 'Paris')).toBe(false);
  });

  it('guides multi-step checkpoints and emits immediate counterexample trap feedback', () => {
    const solve = mount(`
      <didactum-solve data-concept="two-step equations">
        <p>Solve 2x + 6 = 14</p>
        <section data-answer="8" data-hint="Subtract 6 from both sides." data-traps='{"20":"If 2x = 20, then 2(10)+6 = 26, not 14."}'>What is 2x?</section>
        <section data-answer="4" data-hint="Divide by 2." data-traps='{"16":"Check: 2(16)+6 = 38."}'>What is x?</section>
      </didactum-solve>
    `);

    expect(solve.querySelector('.dkx-count')?.textContent).toBe('Step 1 / 2');
    submit(solve, '20');
    expect(solve.querySelector('.dkx-feedback')?.textContent).toBe('Not quite.');
    expect(solve.querySelectorAll('.dkx-count')[1]?.textContent).toBe('If 2x = 20, then 2(10)+6 = 26, not 14.');
    expect(reports.at(-1)).toMatchObject({
      kind: 'quiz_submit',
      score: 0,
      missedConcepts: ['two-step equations'],
      traps: [
        {
          concept: 'two-step equations',
          wrongBelief: '20',
          correction: 'If 2x = 20, then 2(10)+6 = 26, not 14.',
        },
      ],
    });

    submit(solve, '16/2');
    expect(reports.at(-1)).toEqual({ kind: 'step_complete', step: 1, total: 2 });
    expect(solve.querySelector('.dkx-solve-done')?.textContent).toContain('16/2 ✓');
    expect(solve.querySelector('.dkx-count')?.textContent).toBe('Step 2 / 2');

    // Reloading mid-problem keeps step 1 settled and resumes step 2.
    const resumed = mount(`
      <didactum-solve data-concept="two-step equations">
        <p>Solve 2x + 6 = 14</p>
        <section data-answer="8">What is 2x?</section>
        <section data-answer="4">What is x?</section>
      </didactum-solve>
    `);
    expect(resumed.querySelector('.dkx-solve-done')?.textContent).toContain('16/2 ✓');
    submit(resumed, '8/2');
    expect(reports.at(-1)).toMatchObject({ kind: 'quiz_submit', score: 1, correctCount: 1 });
    expect(resumed.querySelector('input')?.disabled).toBe(true);
  });

  it('catches symbolically equivalent trap forms via data-traps', () => {
    const solve = mount(
      `<didactum-solve data-answer="(x + 3)^2" data-concept="binomial expansion" data-traps='{"x^2 + 9":"Try x = 1: (1+3)^2 = 16, while 1^2+9 = 10."}'>Expand (x + 3)^2</didactum-solve>`,
    );
    submit(solve, '9 + x^2');
    expect(solve.querySelectorAll('.dkx-count')[0]?.textContent).toBe('Try x = 1: (1+3)^2 = 16, while 1^2+9 = 10.');
    expect(reports.at(-1)).toMatchObject({
      kind: 'quiz_submit',
      traps: [{ concept: 'binomial expansion', wrongBelief: 'x^2 + 9' }],
    });
  });

  it('supports data-steps JSON and pattern-1b intermediate checkpoints with outer data-answer', () => {
    const jsonSolve = mount(
      `<didactum-solve data-concept="chain rule" data-steps='[{"prompt":"Inner u&#39;(x)?","answer":"2*x","traps":{"x":"Bring down the exponent 2."}},{"prompt":"Outer derivative at u?","answer":"6*x*(x^2+1)^2"}]'>Differentiate (x^2+1)^3</didactum-solve>`,
    );
    submit(jsonSolve, 'x');
    expect(jsonSolve.querySelectorAll('.dkx-count')[1]?.textContent).toBe('Bring down the exponent 2.');
    submit(jsonSolve, '2x');
    expect(jsonSolve.querySelector('.dkx-solve-done')?.textContent).toContain('2x ✓');
    submit(jsonSolve, '6*x*(x^2+1)**2');
    expect(reports.at(-1)).toMatchObject({ kind: 'quiz_submit', score: 1 });

    stored = {};
    const hybrid = mount(`
      <didactum-solve data-answer="4" data-concept="linear">
        <p>Solve 2x + 6 = 14</p>
        <section data-answer="8">First, 2x =</section>
      </didactum-solve>
    `);
    submit(hybrid, '8');
    expect(hybrid.querySelector('.dkx-solve-done')?.textContent).toContain('8 ✓');
    submit(hybrid, '4');
    expect(reports.at(-1)).toMatchObject({ kind: 'quiz_submit', score: 1 });
  });
});
