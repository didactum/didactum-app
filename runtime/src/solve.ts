/**
 * Lazy sibling of the Study Kit: `<didactum-solve>` and `<didactum-scratchpad>`.
 * Loaded only by pages that use them (see the kit's lazy rail), and inlined into exports.
 */
import { compileExpression, expressionVariables } from './expression.js';
import { kitText, testText } from './i18n.js';
import { appendRichText, renderMath } from './math.js';
import type { ConceptScore, DidactumSdk, TrapMiss } from './types.js';

const sdk = (): Partial<DidactumSdk> | undefined => (window as any).Didactum;

const CSS = `
didactum-solve,didactum-test{display:block;margin-block:1.25rem}
.dk-solve-done{display:flex;flex-wrap:wrap;justify-content:space-between;gap:.5rem;padding-block:.4rem;padding-inline:.6rem;margin-block:.35rem;border-inline-start:3px solid var(--dk-good);background:var(--dk-surface);border-radius:var(--dk-radius-sm);font-size:.92rem}
.dk-solve-done span:last-child{color:var(--dk-good);font-weight:600}
.dk-solve-step{margin-block-start:.5rem}
.dk-right{color:var(--dk-good);font-weight:600}
.dk-wrong{color:var(--dk-bad);font-weight:600}
didactum-test{padding-block:1rem;padding-inline:1.1rem;background:var(--dk-surface);color:var(--dk-fg);border:var(--dk-card-border,1px solid var(--dk-line));border-radius:var(--dk-radius,14px)}
.dk-test-head{display:flex;flex-wrap:wrap;justify-content:space-between;align-items:baseline;gap:.5rem 1rem;margin-block-end:.85rem;padding-block-end:.6rem;border-block-end:1px solid var(--dk-line)}
.dk-test-head h2{margin:0;font-size:1.15rem}
.dk-test-meta{display:flex;flex-wrap:wrap;align-items:center;gap:.75rem;font-size:.9rem;color:var(--dk-muted);font-variant-numeric:tabular-nums}
.dk-test-meta:only-child{flex:1;justify-content:space-between}
.dk-test-timer{font-weight:600;color:var(--dk-fg)}
.dk-test-strip{display:flex;flex-wrap:wrap;gap:.35rem;margin-block-end:1rem}
.dk-test-jump{min-inline-size:2.2rem;min-block-size:2.2rem;padding-block:.25rem;padding-inline:.55rem;border:1px solid var(--dk-line);border-radius:var(--dk-radius-sm,8px);background:transparent;color:var(--dk-fg);font:inherit;font-size:.88rem;font-variant-numeric:tabular-nums;cursor:pointer;position:relative}
.dk-test-jump[data-answered='true']{background:color-mix(in srgb,var(--dk-accent) 16%,transparent);border-color:var(--dk-accent)}
.dk-test-jump[aria-current='step']{background:var(--dk-accent);color:var(--dk-on-accent);border-color:var(--dk-accent);font-weight:700}
.dk-test-jump[data-flagged='true']::after{content:'';position:absolute;inset-block-start:3px;inset-inline-end:3px;inline-size:6px;block-size:6px;border-radius:50%;background:var(--dk-accent)}
.dk-test-jump[aria-current='step'][data-flagged='true']::after{background:var(--dk-on-accent)}
.dk-test-q{margin-block:0 1rem;padding:0;border:0}
.dk-test-q legend,.dk-test-prompt{display:block;font-weight:600;margin-block-end:.75rem;color:var(--dk-fg);padding:0}
.dk-test-opts{display:grid;gap:.45rem}
.dk-test-opt{display:flex;align-items:flex-start;gap:.6rem;padding-block:.55rem;padding-inline:.75rem;border:1px solid var(--dk-line);border-radius:var(--dk-radius-sm,8px);cursor:pointer;background:var(--dk-bg)}
.dk-test-opt input{margin-block-start:.25rem;accent-color:var(--dk-accent)}
.dk-test-textarea{inline-size:100%;min-block-size:5.5rem;padding-block:.55rem;padding-inline:.7rem;border:1px solid var(--dk-line);border-radius:var(--dk-radius-sm,8px);background:var(--dk-bg);color:var(--dk-fg);font:inherit;resize:vertical}
.dk-test-foot{display:flex;flex-wrap:wrap;justify-content:space-between;align-items:center;gap:.5rem;margin-block-start:1rem;padding-block-start:.75rem;border-block-start:1px solid var(--dk-line)}
.dk-test-nav{display:flex;flex-wrap:wrap;gap:.5rem}
.dk-test-score{font-size:1.15rem;font-weight:700;margin-block:0 .75rem}
.dk-test-concepts{list-style:none;margin-block:0 1rem;padding:0;display:grid;gap:.35rem}
.dk-test-concepts li{display:flex;justify-content:space-between;gap:1rem;padding-block:.35rem;padding-inline:.65rem;border-radius:var(--dk-radius-sm,8px);background:var(--dk-bg);font-variant-numeric:tabular-nums}
.dk-test-review{display:grid;gap:.75rem;margin-block:1rem}
.dk-test-item{padding-block:.75rem;padding-inline:.9rem;border:1px solid var(--dk-line);border-inline-start-width:3px;border-radius:var(--dk-radius-sm,8px);background:var(--dk-bg)}
.dk-test-item.is-right{border-inline-start-color:var(--dk-good)}
.dk-test-item.is-wrong{border-inline-start-color:var(--dk-bad)}
.dk-test-item p{margin-block:.35rem}
.dk-test-item .dk-count{text-align:start}
.dk-test-sr{position:absolute;inline-size:1px;block-size:1px;overflow:hidden;clip-path:inset(50%);white-space:nowrap}
@media (prefers-reduced-motion:reduce){didactum-test *{transition:none!important;animation:none!important}}
`;

const injectStyles = () => {
  if (document.querySelector('style[data-didactum-solve-css]')) return;
  const style = document.createElement('style');
  style.setAttribute('data-didactum-solve-css', '');
  style.textContent = CSS;
  (document.head ?? document.documentElement).append(style);
};

const el = <K extends keyof HTMLElementTagNameMap>(
  tag: K,
  attrs: Record<string, string> = {},
  ...kids: (Node | string)[]
): HTMLElementTagNameMap[K] => {
  const node = document.createElement(tag);
  for (const [k, v] of Object.entries(attrs)) node.setAttribute(k, v);
  node.append(...kids);
  return node;
};

const richEl = <K extends keyof HTMLElementTagNameMap>(
  tag: K,
  attrs: Record<string, string>,
  text: string,
): HTMLElementTagNameMap[K] => {
  const node = el(tag, attrs);
  appendRichText(node, text);
  return node;
};

const btn = (label: string, cls: string, fn: () => void, attrs: Record<string, string> = {}) => {
  const b = el('button', { type: 'button', class: cls, ...attrs }, label);
  b.addEventListener('click', fn);
  return b;
};

const onReady = (fn: () => void) =>
  document.readyState === 'loading' ? document.addEventListener('DOMContentLoaded', fn, { once: true }) : fn();

const slot = (host: Element, base: string): string => {
  const pos = [...document.querySelectorAll(host.localName)].indexOf(host);
  return pos > 0 ? `${base}-${pos + 1}` : base;
};

const PLAIN_NUM = /^[+-]?(?:\d+(?:[.,]\d*)?|[.,]\d+)(?:[eE][+-]?\d+)?$/;

const normalizeMath = (source: string): string => {
  const t = source
    .trim()
    .replace(/π/g, 'pi')
    .replace(/[×·]/g, '*')
    .replace(/÷/g, '/')
    .replace(/[−–]/g, '-')
    .replace(/²/g, '^2')
    .replace(/³/g, '^3');
  return /^[+-]?(?:\d+,\d*|\d*,\d+)(?:[eE][+-]?\d+)?$/.test(t) ? t.replace(',', '.') : t;
};

/** Deterministic test scopes covering positive/negative unit intervals, >1 magnitudes, and mixed signs. */
function buildTestScopes(vars: readonly string[]): Record<string, number>[] {
  if (!vars.length) return [Object.create(null) as Record<string, number>];
  let seed = 0x9e3779b9;
  const nextRand = (): number => {
    seed = (seed + 0x6d2b79f5) | 0;
    let t = Math.imul(seed ^ (seed >>> 15), 1 | seed);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
  const TRIALS = 12;
  const scopes: Record<string, number>[] = [];
  for (let i = 0; i < TRIALS; i++) {
    const scope = Object.create(null) as Record<string, number>;
    for (let v = 0; v < vars.length; v++) {
      const u = nextRand();
      if (i < 3) scope[vars[v]] = 0.15 + u * 0.8;
      else if (i < 6) scope[vars[v]] = 1.15 + u * 3.6;
      else if (i < 8) scope[vars[v]] = -(0.15 + u * 0.8);
      else if (i < 10) scope[vars[v]] = -(1.15 + u * 3.6);
      else {
        const sign = i === 10 ? (v % 2 === 0 ? 1 : -1) : v % 2 === 0 ? -1 : 1;
        scope[vars[v]] = sign * (0.2 + u * 4.5);
      }
    }
    scopes.push(scope);
  }
  return scopes;
}

/**
 * Does `given` match `answer`: numerically within `tolerance`, symbolically across deterministic
 * test points (for fractions, constants, and multi-variable algebraic forms), or as trimmed text.
 */
export function matches(given: string, answer: string, tolerance = 0): boolean {
  const g = given.trim();
  const a = answer.trim();
  if (!g || !a) return false;
  if (PLAIN_NUM.test(g) && PLAIN_NUM.test(a)) {
    const gn = Number(g.replace(',', '.'));
    const an = Number(a.replace(',', '.'));
    if (Number.isFinite(gn) && Number.isFinite(an)) return Math.abs(gn - an) <= tolerance;
  }
  if (g.toLowerCase() === a.toLowerCase()) return true;

  const ng = normalizeMath(g);
  const na = normalizeMath(a);
  try {
    const extraVars = expressionVariables(na);
    const compiledAnswer = compileExpression(na, extraVars);
    const compiledGiven = compileExpression(ng, extraVars);
    const usesX = /\bx\b/.test(na) || /\bx\b/.test(ng);
    const evalVars = usesX && !extraVars.includes('x') ? ['x', ...extraVars] : extraVars;
    const scopes = buildTestScopes(evalVars);
    let finiteCount = 0;
    for (const scope of scopes) {
      const av = compiledAnswer(scope);
      const gv = compiledGiven(scope);
      const af = Number.isFinite(av);
      const gf = Number.isFinite(gv);
      if (af !== gf) return false;
      if (!af) continue;
      finiteCount++;
      const eps = tolerance > 0 ? tolerance : 1e-13 + 1e-9 * Math.max(Math.abs(av), Math.abs(gv));
      if (Math.abs(gv - av) > eps) return false;
    }
    return finiteCount > 0;
  } catch {
    return false;
  }
}

interface TrapSpec {
  key: string;
  hint: string;
  concept: string;
  wrongBelief: string;
  correction: string;
}

interface StepSpec {
  promptNodes: Node[];
  promptText: string;
  answer: string;
  tolerance: number;
  hint: string;
  concept: string;
  traps: TrapSpec[];
}

function parseTraps(raw: unknown, fallbackConcept: string): TrapSpec[] {
  if (raw === null || raw === undefined) return [];
  if (typeof raw === 'string' && !raw.trim()) return [];
  const data = typeof raw === 'string' ? JSON.parse(raw) : raw;
  const out: TrapSpec[] = [];
  const pushEntry = (key: unknown, val: unknown) => {
    const k = typeof key === 'string' || typeof key === 'number' ? String(key).trim() : '';
    if (!k) return;
    if (typeof val === 'string') {
      const hint = val.trim();
      if (!hint) return;
      out.push({ key: k, hint, concept: fallbackConcept, wrongBelief: k, correction: hint });
    } else if (val && typeof val === 'object' && !Array.isArray(val)) {
      const obj = val as Record<string, unknown>;
      const hint = String(obj.hint ?? obj.message ?? obj.correction ?? '').trim();
      const correction = String(obj.correction ?? hint).trim();
      const wrongBelief = String(obj.wrongBelief ?? obj.wrong_belief ?? k).trim();
      const concept = String(obj.concept ?? fallbackConcept).trim();
      if (hint || correction) out.push({ key: k, hint: hint || correction, concept, wrongBelief, correction });
    }
  };
  if (Array.isArray(data)) {
    for (const item of data) {
      if (!item || typeof item !== 'object') continue;
      const obj = item as Record<string, unknown>;
      pushEntry(obj.match ?? obj.answer ?? obj.wrong ?? obj.trap ?? obj.key ?? obj.value, obj);
    }
  } else if (data && typeof data === 'object') {
    for (const [k, v] of Object.entries(data as Record<string, unknown>)) pushEntry(k, v);
  }
  return out;
}

function extractSteps(host: HTMLElement): { leadNodes: Node[]; leadText: string; steps: StepSpec[] } {
  const rootAnswer = host.getAttribute('data-answer');
  const rootTol = Math.abs(Number(host.getAttribute('data-tolerance'))) || 0;
  const rootHint = host.getAttribute('data-hint') ?? '';
  const rootConcept = host.getAttribute('data-concept') ?? '';
  const rootTrapsRaw = host.getAttribute('data-traps');
  const stepsAttr = host.getAttribute('data-steps');
  const jsonScript = host.querySelector(':scope > script[type="application/json"]');
  const childStepEls = [...host.children].filter(
    (c) => (c.localName === 'section' || c.localName === 'step' || c.hasAttribute('data-step')) && c.hasAttribute('data-answer'),
  );

  const leadNodes: Node[] = [];
  for (const node of [...host.childNodes]) {
    if (node === jsonScript) continue;
    if (node instanceof Element && childStepEls.includes(node)) continue;
    leadNodes.push(node);
  }
  const leadText = leadNodes.map((n) => n.textContent ?? '').join(' ').replace(/\s+/g, ' ').trim();

  const rawStepsJson = stepsAttr?.trim() || jsonScript?.textContent?.trim() || '';
  if (rawStepsJson) {
    let parsed: unknown = JSON.parse(rawStepsJson);
    if (parsed && typeof parsed === 'object' && !Array.isArray(parsed) && Array.isArray((parsed as any).steps)) {
      parsed = (parsed as any).steps;
    }
    if (!Array.isArray(parsed) || !parsed.length) throw new Error('data-steps must be a non-empty array');
    const steps: StepSpec[] = parsed.map((item: any) => {
      const ans = item?.answer ?? item?.dataAnswer;
      if (ans === undefined || ans === null) throw new Error('each step needs answer');
      const promptStr = String(item.prompt ?? item.q ?? item.title ?? '').trim();
      const concept = String(item.concept ?? rootConcept).trim();
      const tolVal = Number(item.tolerance ?? rootTol);
      return {
        promptNodes: promptStr ? [document.createTextNode(promptStr)] : [],
        promptText: promptStr,
        answer: String(ans),
        tolerance: Number.isFinite(tolVal) ? Math.abs(tolVal) : rootTol,
        hint: String(item.hint ?? ''),
        concept,
        traps: parseTraps(item.traps, concept || rootConcept),
      };
    });
    return { leadNodes, leadText, steps };
  }

  if (childStepEls.length > 0) {
    const steps: StepSpec[] = childStepEls.map((stepEl) => {
      const ans = stepEl.getAttribute('data-answer')!;
      const stepConcept = stepEl.getAttribute('data-concept') ?? rootConcept;
      const stepTolAttr = stepEl.getAttribute('data-tolerance');
      const tolVal = stepTolAttr !== null ? Math.abs(Number(stepTolAttr)) || 0 : rootTol;
      const promptNodes = [...stepEl.childNodes];
      const promptText = stepEl.textContent?.replace(/\s+/g, ' ').trim() ?? '';
      return {
        promptNodes,
        promptText,
        answer: ans,
        tolerance: tolVal,
        hint: stepEl.getAttribute('data-hint') ?? '',
        concept: stepConcept,
        traps: parseTraps(stepEl.getAttribute('data-traps'), stepConcept),
      };
    });
    if (rootAnswer !== null) {
      steps.push({
        promptNodes: [],
        promptText: leadText,
        answer: rootAnswer,
        tolerance: rootTol,
        hint: rootHint,
        concept: rootConcept,
        traps: parseTraps(rootTrapsRaw, rootConcept),
      });
    }
    return { leadNodes, leadText, steps };
  }

  if (rootAnswer === null) throw new Error('needs data-answer');
  return {
    leadNodes: [],
    leadText,
    steps: [
      {
        promptNodes: leadNodes,
        promptText: leadText,
        answer: rootAnswer,
        tolerance: rootTol,
        hint: rootHint,
        concept: rootConcept,
        traps: parseTraps(rootTrapsRaw, rootConcept),
      },
    ],
  };
}

function define(name: string, mount: (host: HTMLElement) => void | (() => void)): void {
  if (customElements.get(name)) return;
  customElements.define(
    name,
    class extends HTMLElement {
      private started = false;
      private cleanup: (() => void) | null = null;
      connectedCallback(): void {
        onReady(() => {
          if (this.started || !this.isConnected) return;
          this.started = true;
          try {
            const dispose = mount(this);
            if (typeof dispose === 'function') this.cleanup = dispose;
          } catch (err) {
            const message = `${this.localName}: ${err instanceof Error ? err.message : err}`;
            this.replaceChildren(el('p', { class: 'callout warning', role: 'alert' }, message));
            sdk()?.reportFault?.(message);
          }
        });
      }
      disconnectedCallback(): void {
        this.cleanup?.();
        this.cleanup = null;
      }
    },
  );
}

interface SavedSolve {
  attempts?: number;
  stepAttempts?: number;
  step?: number;
  stepValues?: string[];
  trapHits?: Record<string, number>;
  solved?: boolean;
  value?: string;
}

function mountSolve(host: HTMLElement): void {
  injectStyles();
  const { leadNodes, leadText, steps } = extractSteps(host);
  const multi = steps.length > 1;
  const key = slot(host, 'solve');
  const saved = sdk()?.store?.get(key) as SavedSolve | undefined;

  let attempts = Number.isInteger(saved?.attempts) ? Math.max(0, saved!.attempts!) : 0;
  let stepAttempts = Number.isInteger(saved?.stepAttempts) ? Math.max(0, saved!.stepAttempts!) : attempts;
  let currentStep = Number.isInteger(saved?.step) ? Math.min(Math.max(0, saved!.step!), steps.length - 1) : 0;
  const stepValues: string[] = Array.isArray(saved?.stepValues) ? saved!.stepValues!.map(String) : [];
  const trapHits: Record<string, number> =
    saved?.trapHits && typeof saved.trapHits === 'object' && !Array.isArray(saved.trapHits)
      ? { ...saved.trapHits }
      : {};
  let solved = saved?.solved === true;
  if (solved) currentStep = steps.length - 1;
  let lastTrapBelief = '';

  const leadEl = leadNodes.length ? el('div', { class: 'dk-solve-prompt' }, ...leadNodes) : null;
  const progressEl = multi ? el('p', { class: 'dk-count' }) : null;
  const doneList = multi ? el('div', { class: 'dk-solve-history' }) : null;
  const activeStepPrompt = el('div', { class: multi ? 'dk-solve-prompt dk-solve-step' : 'dk-solve-prompt' });
  const input = el('input', { type: 'text', class: 'dk-input', autocomplete: 'off' });
  const verdict = el('p', { class: 'dk-feedback', 'aria-live': 'polite' });
  const note = el('p', { class: 'dk-count' });
  if (typeof saved?.value === 'string') input.value = saved.value;

  const current = () => steps[currentStep];
  const persist = () => {
    sdk()?.store?.set(key, {
      attempts,
      stepAttempts,
      step: currentStep,
      stepValues,
      trapHits,
      solved,
      value: input.value,
    });
  };

  const row = el('div', { class: 'dk-row' });
  const setNote = (text: string) => {
    note.replaceChildren();
    if (text) appendRichText(note, text);
  };
  const hintButton = btn(kitText('showHint'), 'dk-button dk-quiet', () => {
    setNote(current().hint);
  });
  const askButton = btn(kitText('ask'), 'dk-button dk-ask', () => {
    const step = current();
    const q = leadText && step.promptText && leadText !== step.promptText ? `${leadText} — ${step.promptText}` : step.promptText || leadText;
    const context: Record<string, unknown> = {
      attempts,
      missedConcepts: step.concept ? [step.concept] : [],
    };
    if (lastTrapBelief) context.trap = lastTrapBelief;
    sdk()?.askTutor?.(`I am stuck on: ${q}. My answer was "${input.value.trim()}".`, context)?.catch?.(() => {});
  });

  // Hints arrive with the second miss, the tutor with the third: the answer is never shown.
  // Trap counterexamples surface immediately when a known misconception matches.
  const escalate = () => {
    hintButton.hidden = !current().hint || stepAttempts < 2;
    askButton.hidden = stepAttempts < 3;
  };
  const explanation = host.getAttribute('data-explanation')?.trim() ?? '';
  const settle = () => {
    input.disabled = check.disabled = true;
    verdict.textContent = kitText('correct');
    verdict.className = 'dk-feedback dk-right';
    if (explanation) setNote(explanation);
  };

  const syncStepView = () => {
    const step = current();
    if (progressEl) progressEl.textContent = `${kitText('step', { n: currentStep + 1 })} / ${steps.length}`;
    if (doneList) {
      doneList.replaceChildren(
        ...steps.slice(0, currentStep).map((s, idx) =>
          el(
            'div',
            { class: 'dk-solve-done' },
            el('span', {}, s.promptText || kitText('step', { n: idx + 1 })),
            el('span', {}, `${stepValues[idx] ?? ''} ✓`),
          ),
        ),
      );
    }
    if (multi) {
      activeStepPrompt.replaceChildren(...step.promptNodes.map((n) => n.cloneNode(true)));
      activeStepPrompt.hidden = !step.promptNodes.length;
    } else {
      activeStepPrompt.replaceChildren(...step.promptNodes);
    }
    input.setAttribute('aria-label', step.promptText || leadText || 'answer');
    escalate();
    if (solved) settle();
  };

  const check: HTMLButtonElement = btn(kitText('finish'), 'dk-button', () => {
    const step = current();
    const given = input.value;
    const right = matches(given, step.answer, step.tolerance);

    if (right) {
      stepValues[currentStep] = given.trim();
      lastTrapBelief = '';
      if (currentStep < steps.length - 1) {
        currentStep++;
        stepAttempts = 0;
        input.value = '';
        verdict.textContent = '';
        verdict.className = 'dk-feedback';
        note.textContent = '';
        syncStepView();
        persist();
        input.focus?.();
        sdk()?.reportProgress?.({ kind: 'step_complete', step: currentStep, total: steps.length })?.catch?.(() => {});
        return;
      }
      if (!solved) {
        solved = true;
        settle();
      }
      escalate();
      persist();
      sdk()?.reportProgress?.({
        kind: 'quiz_submit',
        score: 1,
        correctCount: 1,
        totalCount: 1,
        missedConcepts: [],
      })?.catch?.(() => {});
      return;
    }

    verdict.textContent = kitText('notQuite');
    verdict.className = 'dk-feedback dk-wrong';
    const trimmed = given.trim();
    const hitTrap = trimmed ? step.traps.find((t) => matches(trimmed, t.key, step.tolerance)) : undefined;
    if (trimmed) {
      attempts++;
      stepAttempts++;
    }
    let traps: TrapMiss[] | undefined;
    const concept = hitTrap?.concept || step.concept;
    if (hitTrap) {
      trapHits[hitTrap.wrongBelief] = (trapHits[hitTrap.wrongBelief] ?? 0) + 1;
      lastTrapBelief = hitTrap.wrongBelief;
      setNote(hitTrap.hint);
      const trapConcept = concept || step.promptText.slice(0, 80) || leadText.slice(0, 80) || 'problem-solving';
      traps = [{ concept: trapConcept, wrongBelief: hitTrap.wrongBelief, correction: hitTrap.correction }];
    } else {
      lastTrapBelief = '';
      note.textContent = '';
    }
    escalate();
    persist();
    sdk()?.reportProgress?.({
      kind: 'quiz_submit',
      score: 0,
      correctCount: 0,
      totalCount: 1,
      missedConcepts: traps ? [traps[0].concept] : concept ? [concept] : [],
      ...(traps ? { traps } : {}),
    })?.catch?.(() => {});
  });

  input.addEventListener('keydown', (e) => e.key === 'Enter' && check.click());
  row.append(input, check, hintButton, askButton);
  syncStepView();

  const children: Node[] = [];
  if (leadEl && multi) children.push(leadEl);
  if (progressEl) children.push(progressEl);
  if (doneList) children.push(doneList);
  children.push(activeStepPrompt, row, verdict, note);
  host.replaceChildren(...children);
}

type Stroke = [number, number][];

function mountScratchpad(host: HTMLElement): void {
  const W = 480;
  const H = 280;
  const key = slot(host, 'ink');
  const saved = sdk()?.store?.get(key);
  const strokes: Stroke[] = Array.isArray(saved) ? saved.filter(Array.isArray) : [];
  const canvas = el('canvas', { class: 'dk-ink', width: String(W), height: String(H), 'aria-label': host.getAttribute('data-label') ?? 'scratchpad' });
  const ctx = canvas.getContext('2d');

  const paint = () => {
    if (!ctx) return;
    const css = getComputedStyle(host);
    ctx.clearRect(0, 0, W, H);
    ctx.lineWidth = 2.5;
    ctx.lineCap = ctx.lineJoin = 'round';
    ctx.strokeStyle = css.getPropertyValue('--dk-fg').trim() || '#15251f';
    for (const stroke of strokes) {
      ctx.beginPath();
      stroke.forEach(([x, y], i) => (i ? ctx.lineTo(x, y) : ctx.moveTo(x, y)));
      if (stroke.length === 1) ctx.lineTo(stroke[0][0] + 0.1, stroke[0][1]);
      ctx.stroke();
    }
  };
  const save = () => sdk()?.store?.set(key, strokes);
  const at = (e: PointerEvent): [number, number] => {
    const box = canvas.getBoundingClientRect();
    const sx = box.width ? W / box.width : 1;
    const sy = box.height ? H / box.height : 1;
    return [Math.round((e.clientX - box.left) * sx), Math.round((e.clientY - box.top) * sy)];
  };
  let current: Stroke | null = null;
  canvas.addEventListener('pointerdown', (e) => {
    current = [at(e)];
    strokes.push(current);
    canvas.setPointerCapture?.(e.pointerId);
    paint();
  });
  canvas.addEventListener('pointermove', (e) => {
    if (!current) return;
    current.push(at(e));
    paint();
  });
  const lift = () => {
    if (!current) return;
    current = null;
    save();
  };
  canvas.addEventListener('pointerup', lift);
  canvas.addEventListener('pointercancel', lift);

  const undo = btn('↶', 'dk-button dk-quiet', () => {
    strokes.pop();
    save();
    paint();
  }, { 'aria-label': kitText('previous') });
  const clear = btn('✕', 'dk-button dk-quiet', () => {
    strokes.length = 0;
    save();
    paint();
  }, { 'aria-label': kitText('tryAgain') });
  // The tutor reads the working: the ink goes along as a small picture.
  const ask = btn(kitText('ask'), 'dk-button dk-ask', () => {
    if (!strokes.length) return;
    const context: Record<string, unknown> = { strokes: strokes.length };
    const image = canvas.toDataURL?.('image/png') ?? '';
    if (image.length < 200_000) context.ink = image;
    sdk()?.askTutor?.(host.getAttribute('data-prompt') ?? 'Where does my working go wrong?', context)?.catch?.(() => {});
  });
  const promptText = host.getAttribute('data-prompt')?.trim() ?? '';
  const promptNodes: Node[] = [];
  if (promptText) {
    const promptEl = richEl('p', { class: 'dk-prompt' }, promptText);
    const norm = (s: string) => s.replace(/\s+/g, ' ').trim();
    const want = norm(promptEl.textContent ?? '');
    const prev = host.previousElementSibling;
    let matchesPrev = false;
    if (prev && want) {
      if (norm(prev.textContent ?? '') === want) {
        matchesPrev = true;
      } else if (prev.querySelector('.math')) {
        const clone = prev.cloneNode(true) as Element;
        for (const node of clone.querySelectorAll('.math')) renderMath(node);
        matchesPrev = norm(clone.textContent ?? '') === want;
      }
    }
    if (!matchesPrev) {
      promptNodes.push(promptEl);
    }
  }
  host.replaceChildren(...promptNodes, canvas, el('div', { class: 'dk-row' }, undo, clear, ask));
  paint();
  new MutationObserver(paint).observe(document.documentElement, { attributes: true, attributeFilter: ['data-theme', 'data-skin'] });
}

interface ExamQuestionSpec {
  type: 'choice' | 'multi' | 'numeric' | 'short';
  concept: string;
  prompt: string;
  choices: string[];
  correctIndex: number;
  correctIndices: number[];
  answer: string;
  tolerance: number;
  explanation: string;
  points: number;
}

interface SavedTestState {
  index?: number;
  answers?: Record<string, number | number[] | string>;
  flagged?: number[];
  shortMarks?: Record<string, boolean>;
  submitted?: boolean;
  remainingSec?: number;
}

function parseExamQuestions(host: HTMLElement): ExamQuestionSpec[] {
  const script = host.querySelector(':scope > script[type="application/json"]');
  const raw = script?.textContent?.trim() ?? '';
  if (!raw) throw new Error('needs a JSON script of questions');
  const parsed: unknown = JSON.parse(raw);
  const items = Array.isArray(parsed)
    ? parsed
    : parsed && typeof parsed === 'object' && Array.isArray((parsed as any).questions)
      ? (parsed as any).questions
      : null;
  if (!items || !items.length) throw new Error('questions must be a non-empty array');
  return items.map((item: any, idx: number) => {
    const rawType = String(item?.type ?? 'choice').trim().toLowerCase();
    const type: ExamQuestionSpec['type'] =
      rawType === 'multi' || rawType === 'numeric' || rawType === 'short' ? rawType : 'choice';
    const choices = Array.isArray(item?.choices ?? item?.options)
      ? (item.choices ?? item.options).map((c: unknown) => String(c))
      : [];
    const rawIdx = item?.correct_index ?? item?.correctIndex ?? item?.answer;
    const correctIndex =
      typeof rawIdx === 'number' && Number.isInteger(rawIdx) && rawIdx >= 0 ? rawIdx : 0;
    const rawIndices = item?.correct_indices ?? item?.correctIndices;
    const correctIndices: number[] = Array.isArray(rawIndices)
      ? [...new Set(rawIndices.map(Number).filter((n) => Number.isInteger(n) && n >= 0))].sort((a, b) => a - b)
      : [];
    const tol = Number(item?.tolerance ?? 0);
    const pts = Number(item?.points ?? 1);
    return {
      type,
      concept: String(item?.concept ?? '').trim(),
      prompt: String(item?.prompt ?? item?.q ?? '').trim() || kitText('question', { n: idx + 1 }),
      choices,
      correctIndex,
      correctIndices,
      answer: item?.answer !== undefined && item?.answer !== null ? String(item.answer) : '',
      tolerance: Number.isFinite(tol) && tol >= 0 ? tol : 0,
      explanation: String(item?.explanation ?? '').trim(),
      points: Number.isFinite(pts) && pts > 0 ? Math.round(pts) : 1,
    };
  });
}

function formatClock(sec: number): string {
  const s = Math.max(0, Math.floor(sec));
  const m = Math.floor(s / 60);
  const r = s % 60;
  return `${m}:${String(r).padStart(2, '0')}`;
}

function mountTest(host: HTMLElement): () => void {
  injectStyles();
  const questions = parseExamQuestions(host);
  const title = host.getAttribute('data-title')?.trim() || '';
  const minutesAttr = Number(host.getAttribute('data-minutes'));
  const totalMinutes = Number.isFinite(minutesAttr) && minutesAttr > 0 ? Math.floor(minutesAttr) : 0;
  const key = slot(host, 'test');
  const saved = sdk()?.store?.get(key) as SavedTestState | undefined;

  let index =
    typeof saved?.index === 'number' && Number.isInteger(saved.index)
      ? Math.min(Math.max(0, saved.index), questions.length - 1)
      : 0;
  const answers: Record<string, number | number[] | string> =
    saved?.answers && typeof saved.answers === 'object' && !Array.isArray(saved.answers)
      ? { ...saved.answers }
      : {};
  const flagged = new Set<number>(
    Array.isArray(saved?.flagged)
      ? saved!.flagged!.filter((n): n is number => Number.isInteger(n) && n >= 0 && n < questions.length)
      : [],
  );
  const shortMarks: Record<string, boolean> =
    saved?.shortMarks && typeof saved.shortMarks === 'object' && !Array.isArray(saved.shortMarks)
      ? { ...saved.shortMarks }
      : {};
  let submitted = saved?.submitted === true;
  let remainingSec =
    totalMinutes > 0
      ? typeof saved?.remainingSec === 'number' && Number.isFinite(saved.remainingSec) && saved.remainingSec >= 0
        ? Math.floor(saved.remainingSec)
        : totalMinutes * 60
      : 0;

  let timerId: ReturnType<typeof setInterval> | null = null;
  let announcedFive = remainingSec < 300;
  let announcedOne = remainingSec < 60;

  const timerText = el('span', { class: 'dk-test-timer' });
  const liveAnnouncer = el('span', { class: 'dk-test-sr', 'aria-live': 'polite', role: 'status' });
  const bodyEl = el('div');

  const persist = () => {
    sdk()?.store?.set(key, {
      index,
      answers,
      flagged: [...flagged].sort((a, b) => a - b),
      shortMarks,
      submitted,
      ...(totalMinutes > 0 ? { remainingSec } : {}),
    });
  };

  const isAnswered = (i: number): boolean => {
    const val = answers[String(i)];
    if (val === undefined || val === null) return false;
    if (Array.isArray(val)) return val.length > 0;
    if (typeof val === 'string') return val.trim().length > 0;
    return typeof val === 'number';
  };

  const isRight = (i: number): boolean => {
    const q = questions[i];
    const val = answers[String(i)];
    if (q.type === 'choice') return typeof val === 'number' && val === q.correctIndex;
    if (q.type === 'multi') {
      if (!Array.isArray(val)) return false;
      const picked = [...new Set(val)].sort((a, b) => a - b);
      return (
        picked.length === q.correctIndices.length &&
        picked.every((v, idx) => v === q.correctIndices[idx])
      );
    }
    if (q.type === 'numeric') return typeof val === 'string' && matches(val, q.answer, q.tolerance);
    return shortMarks[String(i)] === true;
  };

  const gradeAll = () => {
    let correctCount = 0;
    const byConcept: Record<string, ConceptScore> = {};
    const missedSet = new Set<string>();
    questions.forEach((q, i) => {
      const ok = isRight(i);
      if (ok) correctCount += 1;
      const concept = q.concept || q.prompt.slice(0, 60);
      const bucket = byConcept[concept] ?? { right: 0, total: 0 };
      bucket.total += 1;
      if (ok) bucket.right += 1;
      else if (q.concept) missedSet.add(q.concept);
      byConcept[concept] = bucket;
    });
    const totalCount = questions.length;
    const score = totalCount > 0 ? correctCount / totalCount : 0;
    return {
      score,
      correctCount,
      totalCount,
      missedConcepts: [...missedSet],
      byConcept,
    };
  };

  const emitReport = () => {
    const g = gradeAll();
    sdk()
      ?.reportProgress?.({
        kind: 'quiz_submit',
        score: g.score,
        correctCount: g.correctCount,
        totalCount: g.totalCount,
        missedConcepts: g.missedConcepts,
        source: 'test',
        byConcept: g.byConcept,
      })
      ?.catch?.(() => {});
  };

  const stopTimer = () => {
    if (timerId !== null) {
      clearInterval(timerId);
      timerId = null;
    }
  };

  const submitTest = () => {
    if (submitted) return;
    submitted = true;
    stopTimer();
    persist();
    emitReport();
    render();
  };

  const formatGiven = (q: ExamQuestionSpec, i: number): string => {
    const val = answers[String(i)];
    if (q.type === 'choice' && typeof val === 'number') return q.choices[val] ?? testText('unanswered');
    if (q.type === 'multi' && Array.isArray(val) && val.length > 0) {
      return val.map((idx) => q.choices[idx]).filter(Boolean).join(', ');
    }
    if (typeof val === 'string' && val.trim()) return val.trim();
    return testText('unanswered');
  };

  const formatExpected = (q: ExamQuestionSpec): string => {
    if (q.type === 'choice') return q.choices[q.correctIndex] ?? '';
    if (q.type === 'multi') return q.correctIndices.map((idx) => q.choices[idx]).filter(Boolean).join(', ');
    return q.answer;
  };

  const render = () => {
    const revealed = submitted;
    const doneCount = questions.reduce((n, _, i) => n + (isAnswered(i) ? 1 : 0), 0);
    const metaKids: (Node | string)[] = [
      el('span', {}, testText('answeredCount', { done: doneCount, total: questions.length })),
    ];
    if (totalMinutes > 0 && !revealed) {
      timerText.textContent = testText('timeLeft', { time: formatClock(remainingSec) });
      metaKids.push(timerText);
    }
    const pageH1 = document.querySelector('h1')?.textContent?.trim() || '';
    const showTitle = Boolean(title) && title !== pageH1;
    const header = el(
      'header',
      { class: 'dk-test-head' },
      ...(showTitle ? [el('h2', {}, title)] : []),
      el('div', { class: 'dk-test-meta' }, ...metaKids),
    );

    if (revealed) {
      const g = gradeAll();
      const percent = Math.round(g.score * 100);
      const conceptList = el(
        'ul',
        { class: 'dk-test-concepts', 'aria-label': testText('byConcept') },
        ...Object.entries(g.byConcept).map(([concept, stats]) =>
          el(
            'li',
            {},
            el('span', {}, concept),
            el(
              'span',
              { class: stats.right === stats.total ? 'dk-right' : 'dk-wrong' },
              `${stats.right} / ${stats.total}`,
            ),
          ),
        ),
      );
      const reviewItems = questions.map((q, i) => {
        const ok = isRight(i);
        const kids: (Node | string)[] = [
          richEl('p', { class: 'dk-test-prompt' }, `${i + 1}. ${q.prompt}`),
          richEl(
            'p',
            { class: ok ? 'dk-right' : 'dk-wrong' },
            `${ok ? kitText('correct') : kitText('notQuite')} — ${testText('yourAnswer')}: ${formatGiven(q, i)}`,
          ),
          richEl(
            'p',
            {},
            `${q.type === 'short' ? testText('modelAnswer') : testText('correctAnswer')}: ${formatExpected(q)}`,
          ),
        ];
        if (q.explanation) kids.push(richEl('p', { class: 'dk-count' }, q.explanation));
        if (q.type === 'short') {
          const markedRight = shortMarks[String(i)] === true;
          const markedWrong = shortMarks[String(i)] === false;
          kids.push(
            el(
              'div',
              { class: 'dk-row', role: 'group', 'aria-label': testText('modelAnswer') },
              btn(
                testText('markRight'),
                markedRight ? 'dk-button' : 'dk-button dk-quiet',
                () => {
                  shortMarks[String(i)] = true;
                  persist();
                  emitReport();
                  render();
                },
                { 'aria-pressed': String(markedRight) },
              ),
              btn(
                testText('markWrong'),
                markedWrong ? 'dk-button' : 'dk-button dk-quiet',
                () => {
                  shortMarks[String(i)] = false;
                  persist();
                  emitReport();
                  render();
                },
                { 'aria-pressed': String(markedWrong) },
              ),
            ),
          );
        }
        return el('article', { class: `dk-test-item ${ok ? 'is-right' : 'is-wrong'}` }, ...kids);
      });

      const sections: (Node | string)[] = [
        header,
        el('p', { class: 'dk-test-score', role: 'status' }, kitText('scored', { correct: g.correctCount, total: g.totalCount, percent })),
        el('h3', {}, testText('byConcept')),
        conceptList,
        el('div', { class: 'dk-test-review' }, ...reviewItems),
      ];
      if (g.missedConcepts.length > 0) {
        sections.push(
          btn(kitText('reviewMissed'), 'dk-button dk-ask', () => {
            sdk()
              ?.askTutor?.(
                `Help me review the concepts I missed on this test: ${g.missedConcepts.join(', ')}.`,
                { missedConcepts: g.missedConcepts, source: 'test', byConcept: g.byConcept },
              )
              ?.catch?.(() => {});
          }),
        );
      }
      bodyEl.replaceChildren(...sections);
      return;
    }

    const q = questions[index];
    const strip = el(
      'nav',
      { class: 'dk-test-strip', 'aria-label': testText('questionNav') },
      ...questions.map((_, i) => {
        const isFlagged = flagged.has(i);
        const label = isFlagged
          ? `${kitText('question', { n: i + 1 })} (${testText('flagged')})`
          : kitText('question', { n: i + 1 });
        return btn(
          String(i + 1),
          'dk-test-jump',
          () => {
            index = i;
            persist();
            render();
          },
          {
            'aria-label': label,
            'data-answered': String(isAnswered(i)),
            'data-flagged': String(isFlagged),
            ...(i === index ? { 'aria-current': 'step' } : {}),
          },
        );
      }),
    );

    const fieldId = `dk-test-${key}-q${index}`;
    let questionNode: HTMLElement;
    if (q.type === 'choice' || q.type === 'multi') {
      const inputType = q.type === 'choice' ? 'radio' : 'checkbox';
      const opts = q.choices.map((choice, cIdx) => {
        const current = answers[String(index)];
        const checked =
          q.type === 'choice'
            ? current === cIdx
            : Array.isArray(current) && current.includes(cIdx);
        const input = el('input', {
          type: inputType,
          name: fieldId,
          value: String(cIdx),
        });
        input.checked = checked;
        input.addEventListener('change', () => {
          if (q.type === 'choice') {
            answers[String(index)] = cIdx;
          } else {
            const set = new Set<number>(Array.isArray(answers[String(index)]) ? (answers[String(index)] as number[]) : []);
            if (input.checked) set.add(cIdx);
            else set.delete(cIdx);
            answers[String(index)] = [...set].sort((a, b) => a - b);
          }
          persist();
          render();
        });
        return el('label', { class: 'dk-test-opt' }, input, richEl('span', {}, choice));
      });
      questionNode = el(
        'fieldset',
        { class: 'dk-test-q' },
        richEl('legend', {}, `${kitText('question', { n: index + 1 })}: ${q.prompt}`),
        el('div', { class: 'dk-test-opts' }, ...opts),
      );
    } else if (q.type === 'numeric') {
      const input = el('input', {
        id: fieldId,
        type: 'text',
        class: 'dk-input',
        autocomplete: 'off',
      });
      if (typeof answers[String(index)] === 'string') input.value = answers[String(index)] as string;
      input.addEventListener('input', () => {
        answers[String(index)] = input.value;
        persist();
      });
      questionNode = el(
        'div',
        { class: 'dk-test-q' },
        richEl('label', { for: fieldId, class: 'dk-test-prompt' }, `${kitText('question', { n: index + 1 })}: ${q.prompt}`),
        input,
      );
    } else {
      const textarea = el('textarea', {
        id: fieldId,
        class: 'dk-test-textarea',
        rows: '4',
      });
      if (typeof answers[String(index)] === 'string') textarea.value = answers[String(index)] as string;
      textarea.addEventListener('input', () => {
        answers[String(index)] = textarea.value;
        persist();
      });
      questionNode = el(
        'div',
        { class: 'dk-test-q' },
        richEl('label', { for: fieldId, class: 'dk-test-prompt' }, `${kitText('question', { n: index + 1 })}: ${q.prompt}`),
        textarea,
      );
    }

    const isFlagged = flagged.has(index);
    const flagBtn = btn(
      isFlagged ? testText('flagged') : testText('flag'),
      'dk-button dk-quiet',
      () => {
        if (flagged.has(index)) flagged.delete(index);
        else flagged.add(index);
        persist();
        render();
      },
      { 'aria-pressed': String(isFlagged) },
    );
    const prevBtn = btn(
      kitText('previous'),
      'dk-button dk-quiet',
      () => {
        if (index > 0) {
          index -= 1;
          persist();
          render();
        }
      },
      index === 0 ? { disabled: '' } : {},
    );
    const nextBtn = btn(
      kitText('next'),
      'dk-button dk-quiet',
      () => {
        if (index < questions.length - 1) {
          index += 1;
          persist();
          render();
        }
      },
      index >= questions.length - 1 ? { disabled: '' } : {},
    );
    const submitBtn = btn(testText('submit'), 'dk-button', submitTest);

    const footer = el(
      'div',
      { class: 'dk-test-foot' },
      el('div', { class: 'dk-test-nav' }, prevBtn, nextBtn, flagBtn),
      submitBtn,
    );
    bodyEl.replaceChildren(header, strip, questionNode, footer);
  };

  host.replaceChildren(bodyEl, liveAnnouncer);
  render();

  if (totalMinutes > 0 && !submitted) {
    timerId = setInterval(() => {
      if (submitted) {
        stopTimer();
        return;
      }
      remainingSec = Math.max(0, remainingSec - 1);
      timerText.textContent = testText('timeLeft', { time: formatClock(remainingSec) });
      if (!announcedFive && remainingSec === 300) {
        announcedFive = true;
        liveAnnouncer.textContent = testText('minutesWarning', { n: 5 });
      } else if (!announcedOne && remainingSec === 60) {
        announcedOne = true;
        liveAnnouncer.textContent = testText('minutesWarning', { n: 1 });
      }
      if (remainingSec <= 0) {
        submitTest();
      } else if (remainingSec % 15 === 0) {
        persist();
      }
    }, 1000);
  }

  return stopTimer;
}

define('didactum-solve', mountSolve);
define('didactum-scratchpad', mountScratchpad);
define('didactum-test', mountTest);
