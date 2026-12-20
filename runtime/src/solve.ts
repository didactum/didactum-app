/**
 * Lazy sibling of the Study Kit: `<didactum-solve>` and `<didactum-scratchpad>`.
 * Loaded only by pages that use them (see the kit's lazy rail), and inlined into exports.
 */
import { compileExpression, expressionVariables } from './expression.js';
import { kitText } from './i18n.js';
import type { DidactumSdk, TrapMiss } from './types.js';

const sdk = (): Partial<DidactumSdk> | undefined => (window as any).Didactum;

const CSS = `
didactum-solve{display:block;margin:1.25rem 0}
.dk-solve-done{display:flex;flex-wrap:wrap;justify-content:space-between;gap:.5rem;padding:.4rem .6rem;margin:.35rem 0;border-inline-start:3px solid var(--dk-good);background:var(--dk-surface);border-radius:var(--dk-radius-sm);font-size:.92rem}
.dk-solve-done span:last-child{color:var(--dk-good);font-weight:600}
.dk-solve-step{margin-top:.5rem}
.dk-right{color:var(--dk-good);font-weight:600}
.dk-wrong{color:var(--dk-bad);font-weight:600}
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

function define(name: string, mount: (host: HTMLElement) => void): void {
  if (customElements.get(name)) return;
  customElements.define(
    name,
    class extends HTMLElement {
      private started = false;
      connectedCallback(): void {
        onReady(() => {
          if (this.started || !this.isConnected) return;
          this.started = true;
          try {
            mount(this);
          } catch (err) {
            const message = `${this.localName}: ${err instanceof Error ? err.message : err}`;
            this.replaceChildren(el('p', { class: 'callout warning', role: 'alert' }, message));
            sdk()?.reportFault?.(message);
          }
        });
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
  const hintButton = btn(kitText('showHint'), 'dk-button dk-quiet', () => {
    note.textContent = current().hint;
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
  const settle = () => {
    input.disabled = check.disabled = true;
    verdict.textContent = kitText('correct');
    verdict.className = 'dk-feedback dk-right';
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
      note.textContent = hitTrap.hint;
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
  host.replaceChildren(canvas, el('div', { class: 'dk-row' }, undo, clear, ask));
  paint();
  new MutationObserver(paint).observe(document.documentElement, { attributes: true, attributeFilter: ['data-theme', 'data-skin'] });
}

define('didactum-solve', mountSolve);
define('didactum-scratchpad', mountScratchpad);
