/** Offline formatter for the LaTeX-like subset explainers use. Builds DOM nodes, never HTML text. */

const SYMBOLS = new Map<string, string>(
  (
    'alpha:α beta:β gamma:γ delta:δ epsilon:ε varepsilon:ε zeta:ζ eta:η theta:θ iota:ι kappa:κ ' +
    'lambda:λ mu:μ nu:ν xi:ξ pi:π rho:ρ sigma:σ tau:τ upsilon:υ phi:φ varphi:φ chi:χ psi:ψ ' +
    'omega:ω Gamma:Γ Delta:Δ Theta:Θ Lambda:Λ Xi:Ξ Pi:Π Sigma:Σ Phi:Φ Psi:Ψ Omega:Ω ' +
    'sum:∑ int:∫ pm:± le:≤ leq:≤ ge:≥ geq:≥ ne:≠ neq:≠ infty:∞ to:→ cdot:· times:× approx:≈ ' +
    'partial:∂ nabla:∇'
  )
    .split(' ')
    .map((pair) => pair.split(':') as [string, string]),
);
const BIG = new Set(['sum', 'int']);
/** Spacing commands; without this `\\,` would show up as a comma. */
const SPACES = new Map([
  [',', '\u2009'],
  [':', '\u2005'],
  [';', '\u2004'],
  [' ', ' '],
  ['!', ''],
  ['quad', '\u2003'],
  ['qquad', '\u2003\u2003'],
]);
const MAX_DEPTH = 40;

function el(tag: string, className: string, ...children: (Node | string)[]): HTMLElement {
  const node = document.createElement(tag);
  if (className) node.className = className;
  node.append(...children);
  return node;
}

/** Commands a host adds on top, kept out of the size-budgeted kit. `take` consumes up to `end`. */
export type MathExtension = (name: string, argument: () => Node, take: (end: string) => string) => Node | undefined;

export function mathNodes(source: string, extend?: MathExtension): DocumentFragment {
  let at = 0;

  const group = (closer: string, depth: number): DocumentFragment => {
    const out = document.createDocumentFragment();
    while (at < source.length) {
      const c = source[at];
      if (c === closer) {
        at++;
        break;
      }
      if (c === '^' || c === '_') {
        at++;
        out.append(el(c === '^' ? 'sup' : 'sub', '', argument(depth)));
      } else {
        out.append(atom(depth));
      }
    }
    return out;
  };

  const argument = (depth: number): Node => {
    while (source[at] === ' ') at++;
    return at < source.length ? atom(depth) : document.createTextNode('');
  };

  const atom = (depth: number): Node => {
    // Pathological nesting is shown as plain text rather than overflowing the stack.
    if (depth > MAX_DEPTH) {
      const rest = source.slice(at);
      at = source.length;
      return document.createTextNode(rest);
    }
    const c = source[at++];
    if (c === '{') return group('}', depth + 1);
    if (c !== '\\') {
      return /[a-zA-Z]/.test(c) ? el('i', '', c) : document.createTextNode(c);
    }

    const name = /^[a-zA-Z]+/.exec(source.slice(at))?.[0];
    if (!name) {
      const escaped = source[at++] ?? '\\';
      return document.createTextNode(SPACES.get(escaped) ?? escaped);
    }
    at += name.length;
    const extra = extend?.(name, () => argument(depth + 1), (end) => {
      const found = source.indexOf(end, at);
      const body = source.slice(at, found < 0 ? source.length : found);
      at = found < 0 ? source.length : found + end.length;
      return body;
    });
    if (extra) return extra;
    const space = SPACES.get(name);
    if (space !== undefined) return document.createTextNode(space);
    // Delimiter sizing: the bracket itself follows, and `.` stands for "none".
    if (name === 'left' || name === 'right') {
      if (source[at] === '.') at++;
      return document.createTextNode('');
    }
    // Units and words keep their spacing and stay upright.
    if ((name === 'text' || name === 'mathrm') && source[at] === '{') {
      const end = source.indexOf('}', at);
      const words = source.slice(at + 1, end < 0 ? source.length : end);
      at = end < 0 ? source.length : end + 1;
      return el('span', 'dk-text', words);
    }
    if (name === 'frac') {
      const top = argument(depth + 1);
      const bottom = argument(depth + 1);
      return el('span', 'dk-frac', el('span', 'dk-num', top), el('span', 'dk-den', bottom));
    }
    if (name === 'sqrt') {
      const root = el('span', 'dk-sqrt');
      if (source[at] === '[') {
        at++;
        root.append(el('sup', '', group(']', depth + 1)));
      }
      root.append('√', el('span', 'dk-rad', argument(depth + 1)));
      return root;
    }
    const symbol = SYMBOLS.get(name);
    if (!symbol) return document.createTextNode(`\\${name}`);
    return BIG.has(name) ? el('span', 'dk-bigop', symbol) : document.createTextNode(symbol);
  };

  return group('', 0);
}

/** Replaces an element's content with its formatted form. Safe to call again. */
export function renderMath(target: Element): void {
  const source = (
    target.getAttribute('data-math-source') ??
    (target.getAttribute('data-math') || target.textContent || '')
  )
    .trim()
    .replace(/^\$\$?|\$\$?$/g, '');
  target.setAttribute('data-math-source', source);
  target.setAttribute('role', 'math');
  target.setAttribute('aria-label', source);
  target.classList.add('dk-math');
  target.replaceChildren(mathNodes(source));
}

/** Appends prose with safe inline `**bold**`, `*italic*`, and `` `code` `` spans. */
function appendInlineProse(target: Element, prose: string): void {
  const tokenRe = /\*\*(?!\s)([^*\n]+?)(?<!\s)\*\*|`([^`\n]+?)`|\*(?!\s)([^*\n]+?)(?<!\s)\*/g;
  let last = 0;
  let match: RegExpExecArray | null;
  while ((match = tokenRe.exec(prose)) !== null) {
    if (match.index > last) target.append(prose.slice(last, match.index));
    if (match[1] !== undefined) {
      target.append(el('strong', '', match[1]));
    } else if (match[2] !== undefined) {
      target.append(el('code', '', match[2]));
    } else if (match[3] !== undefined) {
      target.append(el('em', '', match[3]));
    }
    last = match.index + match[0].length;
  }
  if (last < prose.length) target.append(prose.slice(last));
}

/** Appends prose in which `$…$` spans are formulas and inline markdown renders cleanly. */
export function appendRichText(target: Element, text: string): void {
  const parts = String(text).split(/\$(?!\s)([^$\n]+?)(?<!\s)\$(?!\d)/);
  parts.forEach((part, index) => {
    if (index % 2 === 0) return appendInlineProse(target, part);
    const span = el('span', '', part);
    renderMath(span);
    target.append(span);
  });
}
