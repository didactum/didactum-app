// Inline scanner. Code, math and links are atoms: emphasis never opens or closes inside them,
// so `_` and `*` in a formula stay part of the formula.

export type Inline =
  | { kind: 'text'; text: string }
  | { kind: 'code'; text: string }
  | { kind: 'math'; source: string }
  | { kind: 'link'; label: string; href: string }
  | { kind: 'strong' | 'em' | 'del'; children: Inline[] };

const CODE = /`[^`\n]+`/y;
// Math follows the study kit's rule, so "$5 and $10" stays money.
const MATH = /\$\$[^$]+?\$\$|\$(?!\s)[^$\n]+?(?<!\s)\$(?!\d)|\\\([\s\S]+?\\\)|\\\[[\s\S]+?\\\]/y;
const LINK = /\[[^\]\n]+\]\([^)\s]+\)/y;

const at = (pattern: RegExp, text: string, from: number): string | null => {
  pattern.lastIndex = from;
  return pattern.exec(text)?.[0] ?? null;
};

/** The code span, formula or link starting at `from`, if one is complete there. */
export function atomAt(text: string, from: number): string | null {
  const c = text[from];
  if (c === '`') return at(CODE, text, from);
  if (c === '$' || c === '\\') return at(MATH, text, from);
  if (c === '[') return at(LINK, text, from);
  return null;
}

export const run = (text: string, from: number): number => {
  let end = from;
  while (text[end] === text[from]) end++;
  return end - from;
};

/** Where the `**`, `~~` or `*` opened just before `from` closes, on the same line. */
function closer(text: string, from: number, marker: '**' | '~~' | '*'): number {
  for (let i = from; i < text.length; ) {
    if (text[i] === '\n') break;
    if (text[i] === '\\' && text[i + 1] === '$') {
      i += 2;
      continue;
    }
    const atom = atomAt(text, i);
    if (atom) {
      i += atom.length;
    } else if (marker === '*') {
      if (text[i] !== '*') i++;
      else if (text[i + 1] !== '*') return i > from ? i : -1;
      else {
        const nested = closer(text, i + 2, '**');
        i = nested < 0 ? i + 1 : nested + 2;
      }
    } else if (text.startsWith(marker, i) && i > from) {
      // In `***`, the first star closes an italic opened inside the bold.
      const extra = run(text, i) - 2;
      const singles = text.slice(from, i).replace(/\*\*/g, '').split('*').length - 1;
      return marker === '**' && extra > 0 && singles % 2 ? i + extra : i;
    } else i++;
  }
  return -1;
}

const unwrap = (token: string) => token.replace(/^(\$+|\\[([])|(\$+|\\[)\]])$/g, '').trim();

export function scanInline(text: string): Inline[] {
  const out: Inline[] = [];
  let plain = '';
  const push = (node: Inline) => {
    if (plain) out.push({ kind: 'text', text: plain });
    plain = '';
    out.push(node);
  };
  for (let i = 0; i < text.length; ) {
    const c = text[i]!;
    if (c === '\\' && text[i + 1] === '$') {
      plain += '$';
      i += 2;
      continue;
    }
    const atom = atomAt(text, i);
    if (atom) {
      if (c === '`') push({ kind: 'code', text: atom.slice(1, -1) });
      else if (c === '[') {
        const close = atom.indexOf('](');
        push({ kind: 'link', label: atom.slice(1, close), href: atom.slice(close + 2, -1) });
      } else push({ kind: 'math', source: unwrap(atom) });
      i += atom.length;
      continue;
    }
    const marker =
      c === '*' ? (text[i + 1] === '*' ? '**' : '*') : c === '~' && text[i + 1] === '~' ? '~~' : null;
    if (marker && !(marker === '*' && /[\s*]/.test(text[i + 1] ?? ' '))) {
      const end = closer(text, i + marker.length, marker);
      if (end >= 0) {
        const kind = marker === '**' ? 'strong' : marker === '*' ? 'em' : 'del';
        push({ kind, children: scanInline(text.slice(i + marker.length, end)) });
        i = end + marker.length;
        continue;
      }
    }
    // An unmatched `$$` is not two openers.
    const step = c === '$' && text[i + 1] === '$' ? 2 : 1;
    plain += text.slice(i, i + step);
    i += step;
  }
  if (plain) out.push({ kind: 'text', text: plain });
  return out;
}
