// Block scanner. A reply is a flat list of blocks, each with its line range, so a streaming
// reply only rescans its end.

import { healTail } from './heal';
import { healMath } from './healInline';
import { atomAt } from './inline';

export type CalloutType = 'note' | 'tip' | 'warning' | 'steps' | 'tabs' | 'stats' | 'sources';

export interface Column {
  tone: 'pros' | 'cons' | null;
  title: string;
  body: string[];
}

type Content =
  | { kind: 'p'; text: string }
  | { kind: 'heading'; level: 3 | 4; text: string }
  | { kind: 'ul' | 'ol'; items: string[] }
  | { kind: 'quote'; text: string }
  | { kind: 'code'; code: string }
  | { kind: 'math'; source: string; open: boolean }
  | { kind: 'table'; rows: string[][] }
  | { kind: 'callout'; type: CalloutType; title: string; body: string[] }
  | { kind: 'compare'; columns: Column[] };

export type Block = Content & {
  from: number;
  to: number;
  /** The block's source. Equal source renders the same. */
  raw: string;
};

export interface Parsed {
  text: string;
  streaming: boolean;
  /** Line count after healing: a block that reaches it is still being written. */
  end: number;
  blocks: Block[];
}

const FENCE = /^\s*```/;
const HEADING = /^(#{1,6})\s+(.*)$/;
const BULLET = /^\s*[-*+]\s+(.*)$/;
const NUMBERED = /^\s*\d+[.)]\s+(.*)$/;
const QUOTE = /^\s*>\s?(.*)$/;
const TABLE = /^\s*\|.*\|\s*$/;
const DISPLAY = /^\s*(\$\$|\\\[)/;
const CALLOUT = /^\s*\[!(NOTE|TIP|IMPORTANT|WARNING|CAUTION|STEPS|TABS|STATS|PROS\/CONS|PROS|CONS|COMPARE|SOURCES)\]\s*(.*)$/i;
const ALIASES: Record<string, CalloutType> = { important: 'note', caution: 'warning' };

const startsBlock = (line: string) =>
  [FENCE, HEADING, BULLET, NUMBERED, QUOTE, TABLE, DISPLAY].some((pattern) => pattern.test(line));

/** The formula opening at `lines[from]` and the line after it. Unclosed, it waits for its closer. */
function displayMath(lines: string[], from: number, streaming: boolean) {
  const open = DISPLAY.exec(lines[from]!)?.[1];
  if (!open) return null;
  const close = open === '$$' ? '$$' : '\\]';
  const body: string[] = [];
  for (let i = from; i < lines.length; i++) {
    const line = i === from ? lines[i]!.trimStart().slice(open.length) : lines[i]!;
    const end = line.indexOf(close);
    if (end < 0) body.push(line);
    else if (line.slice(end + close.length).trim()) return null;
    else return { source: [...body, line.slice(0, end)].join(' ').trim(), next: i + 1, open: false };
  }
  return streaming ? { source: healMath(body.join(' ').trim()), next: lines.length, open: true } : null;
}

/** `| a | b |` into cells; a `|` inside code or a formula is not a border. */
function cells(line: string): string[] {
  const row = line.trim().slice(1, -1);
  const out = [''];
  for (let i = 0; i < row.length; ) {
    const atom = atomAt(row, i);
    if (atom) out[out.length - 1] += atom;
    else if (row[i] === '|') out.push('');
    else out[out.length - 1] += row[i];
    i += atom?.length ?? 1;
  }
  return out.map((cell) => cell.trim());
}

/** One `>` group: plain quote lines, then any callouts that open inside it. */
function quoted(lines: string[], from: number, to: number, push: (content: Content, from: number, to: number) => void) {
  const inner = lines.slice(from, to).map((line) => QUOTE.exec(line)![1] ?? '');
  const marks = inner.flatMap((line, i) => (CALLOUT.test(line) ? [i] : []));
  const lead = marks[0] ?? inner.length;
  if (lead) push({ kind: 'quote', text: inner.slice(0, lead).join(' ') }, from, from + lead);
  marks.forEach((mark, n) => {
    const next = marks[n + 1] ?? inner.length;
    const [, name, title] = CALLOUT.exec(inner[mark]!)!;
    const type = name!.toLowerCase();
    const body = inner.slice(mark + 1, next);
    if (type === 'pros' || type === 'cons' || type === 'compare' || type === 'pros/cons') {
      const tone = type === 'pros' || type === 'cons' ? type : null;
      push({ kind: 'compare', columns: [{ tone, title: title!.trim(), body }] }, from + mark, from + next);
    } else {
      push({ kind: 'callout', type: ALIASES[type] ?? (type as CalloutType), title: title!.trim(), body }, from + mark, from + next);
    }
  });
}

function scan(lines: string[], start: number, streaming: boolean, blocks: Block[]): void {
  const source = (from: number, to: number) => lines.slice(from, to).join('\n');
  const push = (content: Content, from: number, to: number) => {
    const last = blocks[blocks.length - 1];
    // `[!PROS]` then `[!CONS]` make one two-sided card, even with a blank line between.
    if (content.kind === 'compare' && last?.kind === 'compare' && !source(last.to, from).trim()) {
      const columns = [...last.columns, ...content.columns].filter((c) => c.tone || c.title || c.body.join('').trim());
      blocks[blocks.length - 1] = { ...last, columns, to, raw: source(last.from, to) };
    } else blocks.push({ ...content, from, to, raw: source(from, to) });
  };

  let i = start;
  const take = (pattern: RegExp): string[] => {
    const items: string[] = [];
    while (i < lines.length && pattern.test(lines[i]!)) items.push(pattern.exec(lines[i++]!)![1] ?? '');
    return items;
  };

  while (i < lines.length) {
    const from = i;
    const line = lines[i]!;
    const display = displayMath(lines, i, streaming);
    if (display) {
      i = display.next;
      push({ kind: 'math', source: display.source, open: display.open }, from, i);
    } else if (!line.trim()) {
      i++;
    } else if (FENCE.test(line)) {
      const body: string[] = [];
      for (i++; i < lines.length && !FENCE.test(lines[i]!); i++) body.push(lines[i]!);
      i = Math.min(i + 1, lines.length);
      push({ kind: 'code', code: body.join('\n') }, from, i);
    } else if (HEADING.test(line)) {
      const [, hashes, title] = HEADING.exec(line)!;
      push({ kind: 'heading', level: hashes!.length <= 2 ? 3 : 4, text: title! }, from, ++i);
    } else if (BULLET.test(line)) {
      const items = take(BULLET);
      push({ kind: 'ul', items }, from, i);
    } else if (NUMBERED.test(line)) {
      const items = take(NUMBERED);
      push({ kind: 'ol', items }, from, i);
    } else if (QUOTE.test(line)) {
      take(QUOTE);
      quoted(lines, from, i, push);
    } else if (TABLE.test(line)) {
      const rows: string[][] = [];
      while (i < lines.length && TABLE.test(lines[i]!)) rows.push(cells(lines[i++]!));
      const body = rows.filter((row) => !row.every((c) => /^:?-{2,}:?$/.test(c)));
      const width = body[0]?.length ?? 0;
      push({ kind: 'table', rows: body.map((row) => [...row, ...Array<string>(Math.max(0, width - row.length)).fill('')]) }, from, i);
    } else {
      for (i++; i < lines.length && lines[i]!.trim() && !startsBlock(lines[i]!); i++);
      push({ kind: 'p', text: source(from, i) }, from, i);
    }
  }
}

/**
 * Scans `text`. While a reply streams, pass the last result back: every block but the last two
 * is reused, since appended text cannot change one that another block already follows.
 */
export function parse(text: string, streaming: boolean, previous?: Parsed): Parsed {
  if (previous && previous.text === text && previous.streaming === streaming) return previous;
  let lines = text.split(/\r?\n/);
  if (streaming) lines = healTail(lines);
  const grows = streaming && previous?.streaming && text.startsWith(previous.text);
  const blocks = grows ? previous.blocks.slice(0, -2) : [];
  scan(lines, blocks[blocks.length - 1]?.to ?? 0, streaming, blocks);
  return { text, streaming, end: lines.length, blocks };
}
