// LaTeX that tutor replies use beyond the study kit's subset: vectors, sets and matrices.

import { mathNodes, type MathExtension } from '../../../runtime/src/math';

const words = (pairs: string) => new Map(pairs.split(' ').map((p) => p.split(':') as [string, string]));

const SYMBOLS = words(
  'rightarrow:→ leftarrow:← Rightarrow:⇒ implies:⟹ iff:⟺ mapsto:↦ in:∈ notin:∉ subset:⊂ subseteq:⊆ ' +
    'cup:∪ cap:∩ forall:∀ exists:∃ equiv:≡ sim:∼ propto:∝ perp:⊥ mid:∣ circ:∘ langle:⟨ rangle:⟩ ' +
    'ldots:… cdots:⋯ dots:… vdots:⋮ ddots:⋱ ell:ℓ prod:∏',
);
const ACCENTS = words('vec:⃗ hat:̂ bar:̄ overline:̄ dot:̇');
const BLACKBOARD = words('C:ℂ N:ℕ Q:ℚ R:ℝ Z:ℤ');
const UPRIGHT = new Set('textbf operatorname sin cos tan log ln exp det dim ker rank span lim max min'.split(' '));
const FENCES: Record<string, [string, string]> = {
  matrix: ['', ''],
  pmatrix: ['(', ')'],
  bmatrix: ['[', ']'],
  vmatrix: ['|', '|'],
  cases: ['{', ''],
  aligned: ['', ''],
};

function span(className: string, ...children: (Node | string)[]): HTMLElement {
  const node = document.createElement('span');
  node.className = className;
  node.append(...children);
  return node;
}

const extend: MathExtension = (name, argument, take) => {
  if (name === 'begin') {
    const env = (argument().textContent ?? '').replace('*', '');
    const fence = FENCES[env];
    if (!fence) return undefined;
    const rows = take(`\\end{${env}}`).split('\\\\').filter((row) => row.trim());
    const grid = span(
      `dk-matrix dk-${env}`,
      ...rows.map((row) => span('dk-row', ...row.split('&').map((cell) => span('dk-cell', typeset(cell.trim()))))),
    );
    const [open, close] = fence.map((char) => {
      const node = span('dk-fence', char);
      node.style.transform = `scaleY(${Math.max(1, rows.length * 0.95)})`;
      return node;
    });
    return span('dk-env', open!, grid, close!);
  }
  if (name === 'mathbf' || name === 'boldsymbol') return span('dk-bf', argument());
  if (name === 'mathbb') {
    const set = argument().textContent ?? '';
    return document.createTextNode(BLACKBOARD.get(set) ?? set);
  }
  const accent = ACCENTS.get(name);
  if (accent) return span('', argument(), accent);
  if (UPRIGHT.has(name)) {
    const takesArgument = name === 'textbf' || name === 'operatorname';
    return span('dkx-text', takesArgument ? (argument().textContent ?? '') : name);
  }
  const symbol = SYMBOLS.get(name);
  return symbol ? document.createTextNode(symbol) : undefined;
};

export const typeset = (source: string): DocumentFragment => mathNodes(source, extend);
