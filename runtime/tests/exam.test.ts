import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';

describe('didactum-test exam conditions, persistence, timer, and concept breakdown', () => {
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
    vi.useRealTimers();
    document.body.innerHTML = '';
    delete (window as any).Didactum;
  });

  const sampleQuestions = JSON.stringify([
    {
      type: 'choice',
      concept: 'derivatives',
      prompt: 'Derivative of sin(x)?',
      choices: ['cos(x)', '-cos(x)', 'sin(x)'],
      correct_index: 0,
      explanation: 'The slope of sin(x) at every x is cos(x).',
    },
    {
      type: 'multi',
      concept: 'integrals',
      prompt: 'Which are antiderivatives of 2x?',
      choices: ['x^2', 'x^2 + 5', '2'],
      correct_indices: [0, 1],
      explanation: 'Any constant C differentiates to zero.',
    },
    {
      type: 'numeric',
      concept: 'derivatives',
      prompt: 'Derivative of x^2 at x = 3?',
      answer: '6',
      tolerance: 0.01,
      explanation: '2 * 3 = 6.',
    },
    {
      type: 'short',
      concept: 'integrals',
      prompt: 'Why is + C needed on an indefinite integral?',
      answer: 'Every constant has derivative zero, so infinitely many shifted curves share one derivative.',
      explanation: 'Differentiating removes any additive constant.',
    },
  ]);

  const mountExam = (minutes = 10) => {
    document.body.innerHTML = `
      <didactum-test data-title="Calculus Check" data-minutes="${minutes}">
        <script type="application/json">${sampleQuestions}</script>
      </didactum-test>
    `;
    return document.body.firstElementChild as HTMLElement;
  };

  it('test_exam_hides_correctness_until_submit_and_reports_by_concept', () => {
    vi.useFakeTimers();
    const exam = mountExam(6);

    // Before submit: answer Q1 (choice, right), flag & jump via numbered strip.
    const q1Radios = exam.querySelectorAll<HTMLInputElement>('input[type="radio"]');
    expect(q1Radios.length).toBe(3);
    q1Radios[0].checked = true;
    q1Radios[0].dispatchEvent(new Event('change'));

    // Zero correctness signals, explanations, or model answers before submit.
    expect(exam.querySelector('.dkx-right')).toBeNull();
    expect(exam.querySelector('.dkx-wrong')).toBeNull();
    expect(exam.textContent).not.toContain('The slope of sin(x)');
    expect(exam.textContent).not.toContain('Every constant has derivative zero');
    expect(reports).toHaveLength(0);

    // Jump to Q2 via numbered strip, flag it, pick only one of two correct checkboxes (wrong).
    const jumpButtons = () => [...exam.querySelectorAll<HTMLButtonElement>('.dkx-test-jump')];
    jumpButtons()[1].click();
    const flagBtn = [...exam.querySelectorAll('button')].find((b) => b.textContent === 'Flag')!;
    flagBtn.click();
    expect(jumpButtons()[1].getAttribute('data-flagged')).toBe('true');

    const q2Checks = exam.querySelectorAll<HTMLInputElement>('input[type="checkbox"]');
    q2Checks[0].checked = true;
    q2Checks[0].dispatchEvent(new Event('change'));

    // Jump to Q3 (numeric): answer 12/2 (equivalent to 6).
    jumpButtons()[2].click();
    const numInput = exam.querySelector<HTMLInputElement>('input[type="text"]')!;
    numInput.value = '12/2';
    numInput.dispatchEvent(new Event('input'));

    // Jump to Q4 (short): enter free text.
    jumpButtons()[3].click();
    const area = exam.querySelector<HTMLTextAreaElement>('textarea')!;
    area.value = 'Constants vanish when taking the derivative.';
    area.dispatchEvent(new Event('input'));

    // Polite timer announcements at 5 min and 1 min without revealing correctness.
    vi.advanceTimersByTime(60_000);
    expect(exam.querySelector('[aria-live="polite"]')?.textContent).toContain('5 min');
    expect(exam.querySelector('.dkx-right')).toBeNull();
    expect(exam.querySelector('.dkx-wrong')).toBeNull();

    // Reloading resumes saved answers and flag state, still hiding correctness.
    const resumed = mountExam(6);
    expect(resumed.querySelector<HTMLButtonElement>('.dkx-test-jump[data-flagged="true"]')?.textContent).toBe('2');
    expect(resumed.querySelector('.dkx-right')).toBeNull();
    expect(resumed.querySelector('.dkx-wrong')).toBeNull();
    expect(resumed.textContent).not.toContain('The slope of sin(x)');
    expect(reports).toHaveLength(0);

    // Submit reveals score, per-concept breakdown, answers, explanations, and reports quiz_submit.
    const submitBtn = [...resumed.querySelectorAll('button')].find((b) => b.textContent === 'Submit test')!;
    submitBtn.click();

    expect(reports).toHaveLength(1);
    expect(reports[0]).toMatchObject({
      kind: 'quiz_submit',
      correctCount: 2,
      totalCount: 4,
      missedConcepts: ['integrals'],
      source: 'test',
      byConcept: {
        derivatives: { right: 2, total: 2 },
        integrals: { right: 0, total: 2 },
      },
    });
    expect(resumed.textContent).toContain('The slope of sin(x)');
    expect(resumed.textContent).toContain('Every constant has derivative zero');
    expect(resumed.querySelector('.dkx-test-concepts')?.textContent).toContain('derivatives');
    expect(resumed.querySelector('.dkx-test-concepts')?.textContent).toContain('integrals');

    // Learner self-marks short answer as right -> score & concept breakdown update.
    const markRightBtn = [...resumed.querySelectorAll('button')].find((b) => b.textContent === 'I got it')!;
    markRightBtn.click();
    expect(reports.at(-1)).toMatchObject({
      kind: 'quiz_submit',
      correctCount: 3,
      totalCount: 4,
      missedConcepts: ['integrals'],
      source: 'test',
      byConcept: {
        derivatives: { right: 2, total: 2 },
        integrals: { right: 1, total: 2 },
      },
    });

    // Clicking review button asks tutor about missed concepts.
    const askBtn = resumed.querySelector<HTMLButtonElement>('.dkx-ask')!;
    askBtn.click();
    expect(asked).toHaveLength(1);
    expect(asked[0].context).toMatchObject({ missedConcepts: ['integrals'], source: 'test' });
  });

  it('shows the test title once when a page hero already displays it or data-title is omitted', () => {
    document.body.innerHTML = `
      <header class="dk-hero"><h1>Calculus Check</h1></header>
      <didactum-test data-title="Calculus Check" data-minutes="10">
        <script type="application/json">${sampleQuestions}</script>
      </didactum-test>
    `;
    const withMatchingH1 = document.body.querySelector('didactum-test')!;
    expect(withMatchingH1.querySelector('.dkx-test-head h2')).toBeNull();

    document.body.innerHTML = `
      <header class="dk-hero"><h1>Calculus Check</h1></header>
      <didactum-test data-minutes="10">
        <script type="application/json">${sampleQuestions}</script>
      </didactum-test>
    `;
    const withoutAttr = document.body.querySelector('didactum-test')!;
    expect(withoutAttr.querySelector('.dkx-test-head h2')).toBeNull();
  });

  it('test_exam_renders_inline_math_and_markdown_in_prompts_and_choices', () => {
    const mathQuestions = JSON.stringify([
      {
        type: 'choice',
        concept: 'hypotheses',
        prompt: 'Test **$H_0: \\mu = 40$** using $\\bar{x}$ and $\\dfrac{a}{b}$.',
        choices: ['$H_1: \\mu < 40$', '$H_1: \\hat{p} \\neq 0.5$'],
        correct_index: 0,
        explanation: 'Compare $\\bar{x}$ with $\\mu = 40$.',
      },
    ]);
    document.body.innerHTML = `
      <didactum-test data-minutes="5">
        <script type="application/json">${mathQuestions}</script>
      </didactum-test>
    `;
    const exam = document.body.querySelector('didactum-test')!;
    expect(exam.querySelectorAll('.dkx-math').length).toBeGreaterThanOrEqual(4);
    expect(exam.querySelector('strong')).not.toBeNull();
    const visibleText = exam.textContent ?? '';
    expect(visibleText).not.toContain('$H_0');
    expect(visibleText).not.toContain('\\mu');
    expect(visibleText).not.toContain('\\bar');
    expect(visibleText).not.toContain('\\hat');
    expect(visibleText).not.toContain('\\dfrac');
    expect(visibleText).toContain('μ');
  });

  it('renders fenced code blocks in test prompts and visible data-prompt on standalone scratchpads', () => {
    const codeQuestions = JSON.stringify([
      {
        type: 'choice',
        concept: 'recursion',
        prompt: 'What does `f(3)` print?\n\n```python\ndef f(n):\n    if n == 0:\n        return\n    print(n)\n    f(n - 1)\n```',
        choices: ['3 2 1', '1 2 3'],
        correct_index: 0,
        explanation: 'Prints before recursing.',
      },
    ]);
    document.body.innerHTML = `
      <didactum-test>
        <script type="application/json">${codeQuestions}</script>
      </didactum-test>
      <didactum-scratchpad data-prompt="Explain why $\\alpha$ matters."></didactum-scratchpad>
    `;
    const exam = document.body.querySelector('didactum-test')!;
    const pre = exam.querySelector('pre code');
    expect(pre).not.toBeNull();
    expect(pre?.textContent).toContain('def f(n):\n    if n == 0:');
    expect(exam.textContent).not.toContain('```');

    const pad = document.body.querySelector('didactum-scratchpad')!;
    const promptEl = pad.querySelector('.dkx-prompt');
    expect(promptEl).not.toBeNull();
    expect(promptEl?.textContent).toContain('Explain why α matters.');
  });

  it('renders rich math and bold once from data-prompt and suppresses duplicate compiler prompt structurally', async () => {
    document.body.innerHTML = `
      <didactum-scratchpad id="pad-math" data-prompt="Explain why $\\alpha$ and **beta** matter."></didactum-scratchpad>
      <section class="dk-cell" id="legacy-cell">
        <p>Explain why <span class="dkx-math">α</span> matters.</p>
        <didactum-scratchpad id="pad-legacy" data-prompt="Explain why $\\alpha$ matters."></didactum-scratchpad>
      </section>
      <div class="free-lesson">
        <p>Intro paragraph outside a notebook cell.</p>
        <didactum-scratchpad id="pad-standalone" data-prompt="Sketch your own proof."></didactum-scratchpad>
      </div>
    `;
    await new Promise((r) => setTimeout(r, 0));
    const prompts = document.querySelectorAll('#pad-math .dkx-prompt');
    expect(prompts).toHaveLength(1);
    expect(prompts[0]?.textContent).toContain('Explain why α and beta matter.');
    expect(prompts[0]?.querySelector('strong')?.textContent).toBe('beta');

    // Legacy saved notebook cell already has the compiler's preceding <p>; scratchpad drops its own structurally.
    expect(document.querySelectorAll('#pad-legacy .dkx-prompt')).toHaveLength(0);
    // Standalone scratchpad after a normal paragraph outside .dk-cell still renders its prompt.
    expect(document.querySelectorAll('#pad-standalone .dkx-prompt')).toHaveLength(1);
  });
});
