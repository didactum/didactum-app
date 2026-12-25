/** Offline formatter for the LaTeX-like subset explainers use. Builds DOM nodes, never HTML text. */

const SYMBOLS = new Map<string, string>(
  (
    'alpha:α beta:β gamma:γ delta:δ epsilon:ε varepsilon:ε zeta:ζ eta:η theta:θ iota:ι kappa:κ ' +
    'lambda:λ mu:μ nu:ν xi:ξ pi:π rho:ρ sigma:σ tau:τ upsilon:υ phi:φ varphi:φ chi:χ psi:ψ ' +
    'omega:ω Gamma:Γ Delta:Δ Theta:Θ Lambda:Λ Xi:Ξ Pi:Π Sigma:Σ Phi:Φ Psi:Ψ Omega:Ω ' +
    'sum:∑ int:∫ pm:± le:≤ leq:≤ ge:≥ geq:≥ ne:≠ neq:≠ infty:∞ to:→ rightarrow:→ leftarrow:← ' +
    'implies:⇒ iff:⇔ cdot:· times:× div:÷ approx:≈ partial:∂ nabla:∇'
  )
    .split(' ')
    .map((pair) => pair.split(':') as [string, string]),
);
const SPACES: Record<string, string> = {
  ',': '\u2009',
  ':': '\u2005',
  ';': '\u2004',
  ' ': ' ',
  '!': '',
  quad: '\u2003',
  qquad: '\u2003\u2003',
};
const MAX_DEPTH = 40;
const txt = (s: string) => document.createTextNode(s);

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
    return at < source.length ? atom(depth) : txt('');
  };

  const atom = (depth: number): Node => {
    // Pathological nesting is shown as plain text rather than overflowing the stack.
    if (depth > MAX_DEPTH) {
      const rest = source.slice(at);
      at = source.length;
      return txt(rest);
    }
    const c = source[at++];
    if (c === '{') return group('}', depth + 1);
    if (c !== '\\') {
      return /[a-zA-Z]/.test(c) ? el('i', '', c) : txt(c);
    }

    const name = /^[a-zA-Z]+/.exec(source.slice(at))?.[0];
    if (!name) {
      const escaped = source[at++] ?? '\\';
      return txt(typeof SPACES[escaped] === 'string' ? SPACES[escaped] : escaped);
    }
    at += name.length;
    const extra = extend?.(name, () => argument(depth + 1), (end) => {
      const found = source.indexOf(end, at);
      const body = source.slice(at, found < 0 ? source.length : found);
      at = found < 0 ? source.length : found + end.length;
      return body;
    });
    if (extra) return extra;
    if (typeof SPACES[name] === 'string') return txt(SPACES[name]);
    // Delimiter sizing: the bracket itself follows, and `.` stands for "none".
    if (name === 'left' || name === 'right') {
      if (source[at] === '.') at++;
      return txt('');
    }
    // Units and words keep their spacing and stay upright.
    if ((name === 'text' || name === 'mathrm') && source[at] === '{') {
      const end = source.indexOf('}', at);
      const words = source.slice(at + 1, end < 0 ? source.length : end);
      at = end < 0 ? source.length : end + 1;
      return el('span', 'dkx-text', words);
    }
    if (name === 'frac' || name === 'dfrac' || name === 'tfrac') {
      const top = argument(depth + 1);
      const bottom = argument(depth + 1);
      return el('span', 'dkx-frac', el('span', 'dkx-num', top), el('span', 'dkx-den', bottom));
    }
    if (name === 'bar' || name === 'overline' || name === 'hat' || name === 'tilde' || name === 'vec') {
      const mark = name === 'hat' ? '\u0302' : name === 'tilde' ? '\u0303' : name === 'vec' ? '\u20D7' : '\u0304';
      const inner = argument(depth + 1);
      return el('span', '', inner, txt(mark));
    }
    if (name === 'stackrel') {
      const top = argument(depth + 1);
      const base = argument(depth + 1);
      return el('span', '', base, el('sup', '', top));
    }
    if (name === 'sqrt') {
      const root = el('span', 'dkx-sqrt');
      if (source[at] === '[') {
        at++;
        root.append(el('sup', '', group(']', depth + 1)));
      }
      root.append('√', el('span', 'dkx-rad', argument(depth + 1)));
      return root;
    }
    const symbol = SYMBOLS.get(name);
    if (!symbol) return txt(`\\${name}`);
    return name === 'sum' || name === 'int' ? el('span', 'dkx-bigop', symbol) : txt(symbol);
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
  target.classList.add('dkx-math');
  target.replaceChildren(mathNodes(source));
}

/** Appends prose in which `$…$` spans are formulas and `**bold**` / `` `code` `` / fenced code render cleanly. */
export function appendRichText(target: Element, text: string): void {
  const str = String(text);
  let i = 0;
  for (const m of str.matchAll(/```[a-zA-Z0-9_-]*\n([\s\S]*?)```|\$\$([^$]+?)\$\$|\$(?!\s)([^$\n]+?)(?<!\s)\$(?!\d)|\*\*(?!\s)([^*\n]+?)(?<!\s)\*\*|`([^`\n]+?)`|\n/g)) {
    if (m.index! > i) target.append(str.slice(i, m.index));
    if (m[1] !== undefined) {
      target.append(el('pre', '', el('code', '', m[1].replace(/\n$/, ''))));
    } else if (m[2] || m[3]) {
      const node = el('span', '', (m[2] || m[3]).trim());
      renderMath(node);
      target.append(node);
    } else if (m[4]) {
      const node = el('strong', '');
      appendRichText(node, m[4]);
      target.append(node);
    } else if (m[5]) {
      target.append(el('code', '', m[5]));
    } else {
      target.append(document.createElement('br'));
    }
    i = m.index! + m[0].length;
  }
  if (i < str.length) target.append(str.slice(i));
}
