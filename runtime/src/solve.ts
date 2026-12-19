/**
 * Lazy sibling of the Study Kit: `<didactum-solve>` and `<didactum-scratchpad>`.
 * Loaded only by pages that use them (see the kit's lazy rail), and inlined into exports.
 */
import { kitText } from './i18n.js';
import type { DidactumSdk } from './types.js';

const sdk = (): Partial<DidactumSdk> | undefined => (window as any).Didactum;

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

/** Does `given` match `answer`: numerically within `tolerance` when both are numbers, else as trimmed text. */
export function matches(given: string, answer: string, tolerance: number): boolean {
  const g = given.trim();
  const a = answer.trim();
  if (!g) return false;
  const gn = Number(g.replace(',', '.'));
  const an = Number(a.replace(',', '.'));
  if (g !== '' && a !== '' && Number.isFinite(gn) && Number.isFinite(an)) return Math.abs(gn - an) <= tolerance;
  return g.toLowerCase() === a.toLowerCase();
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

function mountSolve(host: HTMLElement): void {
  const answer = host.getAttribute('data-answer');
  if (answer === null) throw new Error('needs data-answer');
  const tolerance = Math.abs(Number(host.getAttribute('data-tolerance'))) || 0;
  const hint = host.getAttribute('data-hint') ?? '';
  const concept = host.getAttribute('data-concept') ?? '';
  const prompt = el('div', { class: 'dk-solve-prompt' });
  prompt.append(...host.childNodes);
  const input = el('input', { type: 'text', class: 'dk-input', autocomplete: 'off', 'aria-label': prompt.textContent?.trim() || 'answer' });
  const verdict = el('p', { class: 'dk-feedback', 'aria-live': 'polite' });
  const note = el('p', { class: 'dk-count' });
  const key = slot(host, 'solve');
  const saved = sdk()?.store?.get(key) as { attempts?: number; solved?: boolean; value?: string } | undefined;
  let attempts = Number.isInteger(saved?.attempts) ? Math.max(0, saved!.attempts!) : 0;
  let solved = saved?.solved === true;
  if (typeof saved?.value === 'string') input.value = saved.value;
  const row = el('div', { class: 'dk-row' });
  const hintButton = btn(kitText('showHint'), 'dk-button dk-quiet', () => (note.textContent = hint));
  const askButton = btn(kitText('ask'), 'dk-button dk-ask', () => {
    sdk()?.askTutor?.(`I am stuck on: ${prompt.textContent?.trim() ?? ''}. My answer was "${input.value.trim()}".`, {
      attempts,
      missedConcepts: concept ? [concept] : [],
    })?.catch?.(() => {});
  });
  // Hints arrive with the second miss, the tutor with the third: the answer is never shown.
  const escalate = () => {
    hintButton.hidden = !hint || attempts < 2;
    askButton.hidden = attempts < 3;
  };
  const settle = () => {
    input.disabled = check.disabled = true;
    verdict.textContent = kitText('correct');
    verdict.className = 'dk-feedback dk-right';
  };
  const check: HTMLButtonElement = btn(kitText('finish'), 'dk-button', () => {
    const right = matches(input.value, answer, tolerance);
    verdict.textContent = kitText(right ? 'correct' : 'notQuite');
    verdict.className = `dk-feedback ${right ? 'dk-right' : 'dk-wrong'}`;
    if (!right && input.value.trim()) attempts++;
    if (right && !solved) {
      solved = true;
      input.disabled = check.disabled = true;
    }
    escalate();
    sdk()?.store?.set(key, { attempts, solved, value: input.value });
    sdk()?.reportProgress?.({
      kind: 'quiz_submit',
      score: right ? 1 : 0,
      correctCount: right ? 1 : 0,
      totalCount: 1,
      missedConcepts: right || !concept ? [] : [concept],
    })?.catch?.(() => {});
  });
  input.addEventListener('keydown', (e) => e.key === 'Enter' && check.click());
  row.append(input, check, hintButton, askButton);
  escalate();
  if (solved) settle();
  host.replaceChildren(prompt, row, verdict, note);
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
