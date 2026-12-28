// Closes what is still being typed at the end of a streaming reply, or holds it back,
// so the learner never watches raw Markdown turn into formatting.

import { atomAt, run } from './inline';

export interface Healed {
  text: string;
  /** The last formula is still arriving, so it is not worth caching. */
  openMath: boolean;
}

/** A formula in progress, without the half-typed command or closer at its end. */
export const healMath = (source: string): string =>
  source.replace(/(\\(begin|end)\{[^}]*|\\[a-zA-Z]*|\$)$/, '').trimEnd();

/** `$5`, `$5k` and `$1,200 each` are money; `$2x`, `$3^2` and `$4 + y` are the start of a formula. */
const moneyNotMath = (rest: string) => /^\d/.test(rest) && !/[\\^_{}=]|^[\d.]+([ac-jln-zAC-JLN-Z](?![a-zA-Z])|\s*[+*<>])/.test(rest);

interface Open {
  marker: '**' | '*' | '~~';
  from: number;
}

export function healInline(source: string): Healed {
  const open: Open[] = [];
  let text = source;
  const finish = (tail = '', openMath = false): Healed => {
    let body = text.trimEnd();
    // An opener with nothing after it yet is held back rather than closed around nothing.
    while (open.length && !tail && body.length <= open[open.length - 1]!.from + open[open.length - 1]!.marker.length) {
      body = body.slice(0, open.pop()!.from).trimEnd();
    }
    const closers = open.map((o) => o.marker).reverse();
    return { text: body + tail + closers.join(''), openMath };
  };
  /** Everything from `i` on is one unfinished construct: replace it with `head` + `tail`. */
  const end = (i: number, head = '', tail = '', openMath = false) => {
    text = text.slice(0, i) + head;
    return finish(tail, openMath);
  };

  for (let i = 0; i < text.length; ) {
    const c = text[i]!;
    const next = text[i + 1] ?? '';
    const prev = text[i - 1] ?? '';
    if (c === '\n') {
      // Emphasis does not cross lines, so an earlier opener is plain text for good.
      open.length = 0;
      i++;
      continue;
    }
    if (c === '\\' && next === '$') {
      i += 2;
      continue;
    }
    const atom = atomAt(text, i);
    if (atom) {
      i += atom.length;
      continue;
    }
    if (c === '`') {
      const ticks = run(text, i);
      if (i + ticks === text.length) return end(i);
      if (ticks === 1 && !text.includes('\n', i)) return end(i, text.slice(i), '`');
      i += ticks;
    } else if (c === '\\' && (next === '(' || next === '[')) {
      const body = healMath(text.slice(i + 2).replace(/\\$/, ''));
      return body ? end(i, `\\${next}${body}`, next === '(' ? '\\)' : '\\]', true) : end(i);
    } else if (c === '$' && next === '$') {
      const body = healMath(text.slice(i + 2));
      return body ? end(i, `$$${body}`, '$$', true) : end(i);
    } else if (c === '$') {
      const rest = text.slice(i + 1);
      // Nothing, or only a number, could still be `$5` or `$440$`: wait for the next character.
      if (/^(\d[\d.,]*)?$/.test(rest) && !/[A-Za-z0-9]/.test(prev)) return end(i);
      if (/^[^\s$][^$\n]*$/.test(rest) && !/[A-Za-z0-9]/.test(prev) && !moneyNotMath(rest)) {
        const body = healMath(rest);
        return body ? end(i, `$${body}`, '$', true) : end(i);
      }
      i++;
    } else if (c === '[' && next !== '!') {
      // `[label`, `[label]` or `[label](half-a-url`.
      const link = /^\[([^\]\n]*)(\](\(([^)\s]*))?)?$/.exec(text.slice(i));
      if (link && /\p{L}/u.test(link[1]!)) {
        const [, label, , paren, href] = link;
        return paren ? end(i, `[${label}](${href || '#'}`, ')') : end(i, label);
      }
      if (link && !link[1]) return end(i);
      i++;
    } else if (c === '*' || c === '~') {
      const length = run(text, i);
      let left = length;
      const after = text[i + length] ?? '';
      while (open.length && !/\s/.test(prev) && open[open.length - 1]!.marker[0] === c && left >= open[open.length - 1]!.marker.length) {
        left -= open.pop()!.marker.length;
      }
      // Half a closer (`**bold*`) or an opener with nothing after it.
      if (left && !after) return end(i + length - left);
      const opens = after && !/\s/.test(after) && !(c === '*' ? (left === 1 ? /[A-Za-z0-9]/ : /\d/) : /$^/).test(prev);
      if (opens) {
        let from = i + length - left;
        if (left >= 2) {
          open.push({ marker: c === '*' ? '**' : '~~', from });
          from += 2;
          left -= 2;
        }
        if (left === 1 && c === '*') open.push({ marker: '*', from });
      }
      i += length;
    } else i++;
  }
  // A lone `\` or half a command.
  text = text.replace(/\\[a-zA-Z]*$/, '');
  return finish();
}
