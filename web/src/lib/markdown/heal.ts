// Block-level healing of the line a streaming reply is still writing.

const FENCE = /^\s*```/;
/** A block marker with nothing to show yet: `#`, `-`, `1.`, `> [!ST`, a table rule. */
const PARTIAL = /^\s*(#{1,6}|[-*+_]{1,3}|`{1,2}|~{1,2}|\d{1,3}[.)]|>(\s*\[(![A-Za-z/]*)?)?|\|[\s:|-]*)\s*$/;

export function healTail(lines: string[]): string[] {
  const last = lines[lines.length - 1] ?? '';
  const inFence = lines.slice(0, -1).filter((line) => FENCE.test(line)).length % 2 === 1;
  // Inside code only a half-typed closing fence is markup.
  if (inFence) return /^\s*`{1,2}$/.test(last) ? lines.slice(0, -1) : lines;
  if (PARTIAL.test(last)) return lines.slice(0, -1);
  // A table row draws as soon as its first cell starts.
  if (/^\s*\|/.test(last) && !/\|\s*$/.test(last)) return [...lines.slice(0, -1), `${last}|`];
  return lines;
}
