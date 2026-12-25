import { beforeAll, describe, expect, it } from 'vitest';

/** The classes a page author may rely on. Everything else the kit adds is `dkx-`. */
const PUBLIC = new RegExp(
  '^dk-(wide|lab|player|canvas|game|game-hud|button|quiet|eyebrow|stat|caption|body|visual|page|hero|source|cell|cell-label|code-notes|tip|sheet(-[a-z-]+)?|trap(-[a-z-]+)?)$',
);

const json = (value: unknown) => `<script type="application/json">${JSON.stringify(value)}</script>`;

const PAGE = [
  `<didactum-quiz>${json([{ q: 'Is $\\frac{1}{2} = \\sqrt{0.25}$?', options: ['yes', 'no'], answer: 0, explain: 'so' }])}</didactum-quiz>`,
  `<didactum-flashcards>${json([{ id: 'a', front: 'F', back: 'B', hint: 'H' }, { front: 'G', back: 'C' }])}</didactum-flashcards>`,
  '<didactum-stepper><section data-title="A">a</section><section data-title="B">b</section></didactum-stepper>',
  '<didactum-stepper data-mode="order"><section data-title="A">a</section><section data-title="B">b</section></didactum-stepper>',
  `<didactum-plot data-fn="a*sin(x)" data-params='{"a":{"min":0,"max":2,"value":1}}'></didactum-plot>`,
  '<didactum-perspectives><section data-label="A">a</section><section data-label="B">b</section></didactum-perspectives>',
  '<didactum-deck><didactum-slide data-title="One"><h2>One</h2><p data-build="1">b</p><aside data-notes>n</aside></didactum-slide><didactum-slide data-title="Two"><h2>Two</h2></didactum-slide></didactum-deck>',
  '<didactum-solve data-answer="4" data-hint="h">2+2?</didactum-solve>',
  '<didactum-scratchpad data-prompt="Check?"></didactum-scratchpad>',
  `<didactum-test data-minutes="1">${json([{ type: 'choice', concept: 'c', prompt: 'p', choices: ['a', 'b'], correct_index: 0 }, { type: 'short', concept: 'c', prompt: 'p', answer: 'a' }])}</didactum-test>`,
  `<didactum-lab type="trace">${json({ code: ['a = 1', 'print(a)'], steps: [{ line: 1, vars: { a: 1 } }, { line: 2, vars: { a: 1 }, out: '1' }] })}</didactum-lab>`,
  `<didactum-lab type="nodes">${json({ nodes: [{ id: 'sun', min: 0, max: 10, value: 6 }, { id: 'sugar', expr: 'sun' }], sabotage: { part: 'sugar', with: 'sun + 1', why: 'w' } })}</didactum-lab>`,
  `<didactum-lab type="reaction">${json({ reactants: ['H2', 'O2'], products: ['H2O'], available: { H2: 3, O2: 3 } })}</didactum-lab>`,
  `<didactum-lab type="physics">${json({ params: { v: { min: 1, max: 9, value: 4 } }, x: 'v*t', y: '0', duration: 2 })}</didactum-lab>`,
  '<p class="math">\\bar{x} = \\sum \\text{mean}</p>',
].join('');

describe('kit class names', () => {
  beforeAll(async () => {
    (HTMLCanvasElement.prototype as any).getContext = () => null;
    (window as any).Didactum = {
      reportProgress: () => Promise.resolve(),
      reportFault: () => {},
      askTutor: () => Promise.resolve({ ok: true }),
      store: { get: () => undefined, set: () => {}, delete: () => {} },
    };
  });

  it('puts no undocumented dk- class on a page, so author CSS never collides with the kit', async () => {
    const used = new Set<string>();
    const collect = () =>
      document.querySelectorAll('[class]').forEach((el) =>
        el.classList.forEach((name) => name.startsWith('dk-') && used.add(name)),
      );
    const observer = new MutationObserver(collect);
    observer.observe(document.body, { subtree: true, childList: true, attributes: true });
    document.body.innerHTML = PAGE;
    for (const module of ['../src/kit.js', '../src/solve.js', '../src/labs.js']) await import(module);
    collect();
    // Press everything once: feedback, hints, summaries and ratings only exist afterwards.
    for (let pass = 0; pass < 3; pass++) {
      for (const button of document.querySelectorAll<HTMLButtonElement>('button')) {
        // A click may have rebuilt the card this one sat in.
        if (!button.isConnected) continue;
        button.click();
        collect();
      }
    }
    observer.disconnect();
    expect([...used].filter((name) => !PUBLIC.test(name))).toEqual([]);
    // Guards the guard: the elements really did render.
    expect(document.querySelectorAll('[class^="dkx-"]').length).toBeGreaterThan(30);
  });
});
