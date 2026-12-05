// FTS5 snippets are raw indexed text with <mark> around the hits. They are never parsed as
// HTML: only the exact <mark> tags are recognised, everything else stays text.

export interface Segment {
  text: string;
  mark: boolean;
}

export function snippetSegments(snippet: string): Segment[] {
  const segments: Segment[] = [];
  let depth = 0;
  for (const part of snippet.split(/(<mark>|<\/mark>)/)) {
    if (part === '<mark>') depth += 1;
    else if (part === '</mark>') depth = Math.max(0, depth - 1);
    else if (part) segments.push({ text: part, mark: depth > 0 });
  }
  return segments;
}

export function Snippet({ text }: { text: string }) {
  return (
    <>
      {snippetSegments(text).map((segment, index) =>
        segment.mark ? <mark key={index}>{segment.text}</mark> : segment.text,
      )}
    </>
  );
}
