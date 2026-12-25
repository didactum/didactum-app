import { afterEach, beforeAll, beforeEach, describe, expect, it } from 'vitest';

describe('<didactum-lab>', () => {
  let reports: any[];
  let faults: string[];

  beforeAll(async () => {
    await import('../src/labs.js');
  });

  beforeEach(() => {
    reports = [];
    faults = [];
    (window as any).Didactum = {
      reportProgress: (r: unknown) => (reports.push(r), Promise.resolve()),
      reportFault: (m: string) => faults.push(m),
      store: { get: () => undefined, set: () => {} },
    };
  });

  afterEach(() => {
    document.body.innerHTML = '';
    delete (window as any).Didactum;
  });

  const mount = (type: string, spec: unknown) => {
    document.body.innerHTML = `<didactum-lab type="${type}" data-concept="${type}-idea"><script type="application/json">${JSON.stringify(spec)}</script></didactum-lab>`;
    return document.body.firstElementChild as HTMLElement;
  };
  const press = (root: Element, label: string) => {
    const found = [...root.querySelectorAll('button')].find((b) => b.textContent === label || b.getAttribute('aria-label') === label);
    if (!found) throw new Error(`no button "${label}"`);
    found.click();
  };
  const part = (root: Element, id: string | number) =>
    root.querySelector(`[data-part="${id}"]`)!.dispatchEvent(new MouseEvent('click', { bubbles: true }));

  it('grades line predictions on the first try and shows the memory each line leaves', () => {
    const lab = mount('trace', {
      code: ['total = 0', 'for n in [4]:', '  total += n', 'print(total)'],
      steps: [
        { line: 1, vars: { total: 0 } },
        { line: 2, vars: { total: 0, xs: '@a' }, heap: { a: [4] } },
        { line: 3, vars: { total: 4 } },
        { line: 4, vars: { total: 4 }, out: '4' },
      ],
    });
    part(lab, 1); // right
    part(lab, 4); // wrong, then right: counts as missed
    part(lab, 2);
    expect(lab.querySelector('.dkx-lab-memory')!.textContent).toContain('→ a');
    press(lab, 'Next');
    expect(reports).toEqual([]);
    press(lab, 'Next');
    expect(lab.querySelector('.dkx-lab-out')!.textContent).toBe('4');
    expect(reports).toEqual([{ kind: 'quiz_submit', score: 0.5, correctCount: 1, totalCount: 2, missedConcepts: ['trace-idea'] }]);
  });

  it('breaks the lab, accepts only the sabotaged part and restores it', () => {
    const lab = mount('nodes', {
      nodes: [
        { id: 'sun', min: 0, max: 10, value: 6 },
        { id: 'co2', min: 0, max: 10, value: 2 },
        { id: 'sugar', expr: 'min(sun, co2)' },
      ],
      sabotage: { part: 'sugar', with: 'sun + co2', why: 'The scarcest input limits it.' },
    });
    const value = () => lab.querySelector('[data-part="sugar"] .dkx-lab-value')!.textContent;
    expect(value()).toBe('2');
    press(lab, 'Fix the broken lab');
    expect(value()).toBe('8');
    part(lab, 'sun');
    expect(value()).toBe('8');
    part(lab, 'sugar');
    expect(value()).toBe('2');
    expect(lab.textContent).toContain('The scarcest input limits it.');
    expect(reports).toEqual([{ kind: 'quiz_submit', score: 0, correctCount: 0, totalCount: 1, missedConcepts: ['nodes-idea'] }]);
  });

  it('balances atoms through groups and finds the limiting reactant', () => {
    const lab = mount('reaction', { reactants: ['Ca(OH)2', 'HCl'], products: ['CaCl2', 'H2O'], available: { 'Ca(OH)2': 3, HCl: 2 } });
    press(lab, 'HCl +1');
    expect(reports).toEqual([]);
    press(lab, 'H2O +1');
    expect(lab.textContent).toContain('Balanced');
    expect(lab.querySelector('.dkx-lab-yield')!.textContent).toBe('Limiting reactant: HClCaCl2 1 · H2O 2 · Left over: Ca(OH)2 2');
    expect(reports).toHaveLength(1);
  });

  it('grades a balance only when the learner reaches it', () => {
    const lab = mount('reaction', { reactants: ['C', 'O2'], products: ['CO2'], sabotage: { part: 'CO2', with: 'CO' } });
    press(lab, 'Fix the broken lab');
    part(lab, 'CO2');
    expect(reports).toHaveLength(1);
  });

  it('flies the declared formulas and reports a sabotaged one as the fault', () => {
    const lab = mount('physics', {
      params: { v: { min: 0, max: 20, value: 10 } },
      x: 'v*t',
      y: '10*t - 5*t^2',
      duration: 2,
      readouts: [{ label: 'reach', expr: 'x' }],
      target: { x: 20, y: 0, r: 1 },
      sabotage: [{ part: 'x', with: 'v/2*t' }],
    });
    const scrub = lab.querySelector<HTMLInputElement>('.dkx-lab-time')!;
    const reach = () => {
      scrub.value = scrub.max;
      scrub.dispatchEvent(new Event('input'));
      return lab.querySelector('.dkx-lab-readout')!.textContent;
    };
    expect(reach()).toBe('reach 20');
    expect(lab.textContent).toContain('On target');
    press(lab, 'Fix the broken lab');
    expect(reach()).toBe('reach 10');
    expect(lab.textContent).not.toContain('On target');
    part(lab, 'x');
    expect(reach()).toBe('reach 20');
    expect(reports[0].score).toBe(1);
  });

  it('keeps a broken spec out of the page and reports it to the tutor', () => {
    const lab = mount('physics', { x: 'alert(1)', y: 't' });
    expect(lab.textContent).toBe('This lab could not load.');
    expect(faults[0]).toContain('alert');
  });
});
