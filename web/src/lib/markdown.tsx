// A small Markdown renderer for tutor replies. It builds elements, never HTML strings, so
// model output cannot inject markup. Links are shown, not followed: the app is offline.

import type { ComponentChildren } from 'preact';
import { useEffect, useLayoutEffect, useRef, useState } from 'preact/hooks';
import { call } from '../api';
import { t } from '../i18n';
import { searchQuery } from './format';
import type { ExplainerSummary } from '../types';
// The study kit's formatter, plus the commands only replies need.
import { typeset } from './math';

// Math follows the kit's rule, so "$5 and $10" stays money.
const INLINE =
  /(`[^`\n]+`)|(\*\*[^\n]+?\*\*)|(\*[^*\s][^*\n]*?\*)|(\$\$[^$]+?\$\$|\$(?!\s)[^$\n]+?(?<!\s)\$(?!\d)|\\\([\s\S]+?\\\)|\\\[[\s\S]+?\\\])|(\[[^\]\n]+\]\([^)\s]+\))/g;

// Models also write LaTeX with no delimiters. A run of symbols is math once it holds a command.
const COMMAND =
  '\\\\(?:mathbf|mathbb|boldsymbol|mathrm|text|operatorname|frac|sqrt|vec|hat|to|rightarrow|Rightarrow|mapsto|implies|iff|cdot|times|in|neq?|leq?|geq?|approx|lambda|alpha|beta|theta|pi|sum|int)(?![a-zA-Z])';
const GROUP = '\\{(?:[^{}\\n]|\\{[^{}\\n]*\\})*\\}';
const TERM = `(?:${COMMAND}|${GROUP}|(?<![a-zA-Z])[a-zA-Z](?![a-zA-Z])|\\d+(?:\\.\\d+)?|[=+\\-<>^_()|])`;
const BARE = new RegExp(`(${TERM}(?:[ ,]*${TERM})*)`, 'g');
const HAS_COMMAND = new RegExp(COMMAND);

function Formula({ source }: { source: string }) {
  const ref = useRef<HTMLSpanElement>(null);
  useLayoutEffect(() => ref.current!.replaceChildren(typeset(source)), [source]);
  return <span ref={ref} class="dkx-math" dir="ltr" role="math" aria-label={source} />;
}

/** Copies `text`; it shows only while its block is hovered or holds focus (see `.copy-btn`). */
export function CopyButton({ text, class: className = '' }: { text: string; class?: string }) {
  const [copied, setCopied] = useState(false);
  useEffect(() => {
    if (!copied) return;
    const timer = setTimeout(() => setCopied(false), 1400);
    return () => clearTimeout(timer);
  }, [copied]);
  const label = copied ? t('chat.copied') : t('chat.copy');
  return (
    <button
      type="button"
      class={`copy-btn ${className}`}
      aria-label={label}
      title={label}
      onClick={() => void navigator.clipboard?.writeText(text).then(() => setCopied(true), () => {})}
    >
      {label}
    </button>
  );
}

/** Prose between delimited tokens, with any undelimited LaTeX typeset. */
function prose(text: string): ComponentChildren[] {
  if (!HAS_COMMAND.test(text)) return [text];
  return text.split(BARE).map((part, i) => (i % 2 && HAS_COMMAND.test(part) ? <Formula source={part} /> : part));
}

const unwrap = (token: string) => token.replace(/^(\$+|\\[([])|(\$+|\\[)\]])$/g, '').trim();

interface LinkOpener {
  resolve: Resolve;
  open: (id: string) => void;
}

type Resolve = (href: string, label: string) => ExplainerSummary | null;

const LIBRARY_TTL_MS = 30_000;
let library: { at: number; items: Promise<ExplainerSummary[]> } | null = null;

/** The learner's library, fetched once and reused while replies stream in. */
function libraryItems(): Promise<ExplainerSummary[]> {
  if (!library || Date.now() - library.at > LIBRARY_TTL_MS) {
    const items = call<ExplainerSummary[]>('list_explainers', { query: searchQuery() }).catch(() => []);
    library = { at: Date.now(), items };
  }
  return library.items;
}

const norm = (s: string) => s.trim().toLowerCase();

/** A link names a library item by id, slug or title: `lesson:fourier`, `/explainer/ab12`, or just its label. */
export function resolveLibraryLink(items: ExplainerSummary[], href: string, label: string): ExplainerSummary | null {
  const key = norm(decodeURIComponent(href.replace(/^[a-z]+:\/*|^\/+/i, '').replace(/^(?:explainers?|lessons?|quizzes|quiz|decks?|flashcards?|cheatsheets?)\//i, '')));
  const byKey = items.find((i) => i.id === key || norm(i.slug) === key || norm(i.title) === key);
  return byKey ?? items.find((i) => norm(i.title) === norm(label)) ?? null;
}

function useResolver(active: boolean): Resolve | null {
  const [items, setItems] = useState<ExplainerSummary[] | null>(null);
  useEffect(() => {
    if (!active) return;
    let live = true;
    void libraryItems().then((found) => live && setItems(found));
    return () => void (live = false);
  }, [active]);
  return items ? (href, label) => resolveLibraryLink(items, href, label) : null;
}

const HAS_LINK = /\[[^\]\n]+\]\([^)\s]+\)/;

function inline(text: string, opener?: LinkOpener): ComponentChildren[] {
  const out: ComponentChildren[] = [];
  let last = 0;
  for (const match of text.matchAll(INLINE)) {
    const [token, code, strong, em, math, anchor] = match;
    if (match.index > last) out.push(...prose(text.slice(last, match.index)));
    if (code) out.push(<code dir="ltr">{token.slice(1, -1)}</code>);
    else if (strong) out.push(<strong>{inline(token.slice(2, -2), opener)}</strong>);
    else if (em) out.push(<em>{inline(token.slice(1, -1), opener)}</em>);
    else if (math) out.push(<Formula source={unwrap(token)} />);
    else if (anchor) {
      const close = token.indexOf('](');
      const label = token.slice(1, close);
      const href = token.slice(close + 2, -1);
      const hit = opener?.resolve(href, label);
      out.push(
        hit ? (
          <button type="button" class="md-link open" title={hit.title} onClick={() => opener!.open(hit.id)}>
            {label}
          </button>
        ) : (
          <span class="md-link" title={href}>
            {label}
          </span>
        ),
      );
    }
    last = match.index + token.length;
  }
  if (last < text.length) out.push(...prose(text.slice(last)));
  return out;
}

const FENCE = /^\s*```/;
const HEADING = /^(#{1,6})\s+(.*)$/;
const BULLET = /^\s*[-*+]\s+(.*)$/;
const NUMBERED = /^\s*\d+[.)]\s+(.*)$/;
const QUOTE = /^\s*>\s?(.*)$/;
const TABLE = /^\s*\|.*\|\s*$/;

const DISPLAY = /^\s*(\$\$|\\\[)/;

/** The formula opening at `lines[from]` and the line after it, once its closer has arrived. */
function displayMath(lines: string[], from: number): { source: string; next: number } | null {
  const open = DISPLAY.exec(lines[from]!)?.[1];
  if (!open) return null;
  const close = open === '$$' ? '$$' : '\\]';
  const body: string[] = [];
  for (let i = from; i < lines.length; i++) {
    const line = i === from ? lines[i]!.trimStart().slice(open.length) : lines[i]!;
    const end = line.indexOf(close);
    if (end < 0) body.push(line);
    else if (line.slice(end + close.length).trim()) return null;
    else return { source: [...body, line.slice(0, end)].join(' ').trim(), next: i + 1 };
  }
  return null;
}

const startsBlock = (line: string) =>
  [FENCE, HEADING, BULLET, NUMBERED, QUOTE, TABLE, DISPLAY].some((pattern) => pattern.test(line));

export function Markdown({ text, copyable = false, onOpen }: { text: string; copyable?: boolean; onOpen?: (id: string) => void }) {
  const resolve = useResolver(!!onOpen && HAS_LINK.test(text));
  const opener: LinkOpener | undefined = onOpen && resolve ? { resolve, open: onOpen } : undefined;
  const lines = text.split(/\r?\n/);
  const blocks: ComponentChildren[] = [];
  let i = 0;

  const take = (pattern: RegExp): string[] => {
    const items: string[] = [];
    while (i < lines.length && pattern.test(lines[i]!)) items.push(pattern.exec(lines[i++]!)![1] ?? '');
    return items;
  };

  while (i < lines.length) {
    const line = lines[i]!;
    const display = displayMath(lines, i);
    if (display) {
      blocks.push(
        <div class="md-math">
          <Formula source={display.source} />
        </div>,
      );
      i = display.next;
    } else if (!line.trim()) {
      i++;
    } else if (FENCE.test(line)) {
      const body: string[] = [];
      for (i++; i < lines.length && !FENCE.test(lines[i]!); i++) body.push(lines[i]!);
      i++;
      const code = body.join('\n');
      blocks.push(
        <pre dir="ltr">
          <code>{code}</code>
          {copyable && <CopyButton text={code} />}
        </pre>,
      );
    } else if (HEADING.test(line)) {
      const [, hashes, title] = HEADING.exec(line)!;
      const Tag = hashes!.length <= 2 ? 'h3' : 'h4';
      blocks.push(<Tag dir="auto">{inline(title!, opener)}</Tag>);
      i++;
    } else if (BULLET.test(line)) {
      blocks.push(
        <ul>
          {take(BULLET).map((item) => (
            <li dir="auto">{inline(item, opener)}</li>
          ))}
        </ul>,
      );
    } else if (NUMBERED.test(line)) {
      blocks.push(
        <ol>
          {take(NUMBERED).map((item) => (
            <li dir="auto">{inline(item, opener)}</li>
          ))}
        </ol>,
      );
    } else if (QUOTE.test(line)) {
      blocks.push(<blockquote dir="auto">{inline(take(QUOTE).join(' '), opener)}</blockquote>);
    } else if (TABLE.test(line)) {
      const rows: string[][] = [];
      while (i < lines.length && TABLE.test(lines[i]!)) {
        rows.push(lines[i++]!.trim().slice(1, -1).split('|').map((c) => c.trim()));
      }
      const body = rows.filter((cells) => !cells.every((c) => /^:?-{2,}:?$/.test(c)));
      blocks.push(
        <div class="md-table">
          <table>
            <tbody>
              {body.map((cells, r) => (
                <tr>{cells.map((c) => (r === 0 ? <th dir="auto">{inline(c, opener)}</th> : <td dir="auto">{inline(c, opener)}</td>))}</tr>
              ))}
            </tbody>
          </table>
        </div>,
      );
    } else {
      const para = [line];
      for (i++; i < lines.length && lines[i]!.trim() && !startsBlock(lines[i]!); i++) para.push(lines[i]!);
      blocks.push(<p dir="auto">{inline(para.join('\n'), opener)}</p>);
    }
  }
  return <div class="md">{blocks}</div>;
}
