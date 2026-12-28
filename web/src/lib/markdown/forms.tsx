// The six reply forms a tutor can open with `> [!KIND]`. Each draws as soon as its marker
// arrives and fills while the reply streams.

import type { ComponentChildren } from 'preact';
import { useId, useRef, useState } from 'preact/hooks';
import { Icon, type IconName } from '../../components/Icons';
import type { ExplainerSummary } from '../../types';
import { healInline } from './healInline';
import { type Inline, scanInline } from './inline';
import { safeHref } from './links';
import type { CalloutType, Column } from './scan';
import { word } from './strings';

export interface SourceRef {
  label: string;
  href?: string;
}

/** How a form draws the Markdown inside it; `tail` marks text that is still arriving. */
export interface Draw {
  blocks: (lines: string[], tail: boolean) => ComponentChildren;
  text: (text: string, tail: boolean) => ComponentChildren;
  resolve?: (href: string, label: string) => ExplainerSummary | null;
  open: (id: string) => void;
  source?: (source: SourceRef) => void;
}

interface Section {
  label: string;
  lines: string[];
}

const FENCE = /^\s*```/;

/** Splits `lines` where `marker` matches outside code; what comes before the first match is the intro. */
function split(lines: string[], marker: RegExp): { intro: string[]; parts: Section[] } {
  const intro: string[] = [];
  const parts: Section[] = [];
  let fenced = false;
  for (const line of lines) {
    const found = fenced ? null : marker.exec(line);
    if (FENCE.test(line)) fenced = !fenced;
    if (found) parts.push({ label: found[1] ?? found[2] ?? '', lines: [] });
    else (parts[parts.length - 1]?.lines ?? intro).push(line);
  }
  return { intro, parts };
}

/** Whether a heading has a word to show yet: a lone `**` still arriving does not. */
const named = (title: string, tail: boolean): boolean => (tail ? healInline(title).text : title) !== '';

const SECTION = /^(?:#{1,6}\s+(.+?)|\*\*([^*]+?):?\*\*:?)\s*$/;

/** A tab or column starts at a heading, or at a line that is only bold. */
function sections(body: string[], tail: boolean) {
  const last = body[body.length - 1] ?? '';
  const header = SECTION.exec(last);
  // A name still being typed waits, rather than showing up in the section before it.
  const waiting = tail && (/^\*\*[^*\n]{0,24}\*?$/.test(last) || (!!header && !named(header[1] ?? header[2]!, true)));
  return split(waiting ? body.slice(0, -1) : body, SECTION);
}

const STEP_MARKERS = [/^\d{1,3}[.)]\s+(.*)$/, /^[-*+]\s+(.*)$/, /^#{2,6}\s+(.*)$/];

/** One step per top-level list item or heading, whichever comes first; else one per paragraph. */
function steps(body: string[]): { intro: string[]; items: string[][] } {
  const first = body.find((line) => STEP_MARKERS.some((m) => m.test(line)));
  const marker = STEP_MARKERS.find((m) => m.test(first ?? ''));
  if (!marker) {
    const paragraphs = body.join('\n').split(/\n\s*\n/).filter((p) => p.trim());
    return { intro: [], items: paragraphs.map((p) => p.split('\n')) };
  }
  const { intro, parts } = split(body, marker);
  return { intro, items: parts.map((p) => [p.label, ...p.lines.map((line) => line.replace(/^ {1,3}/, ''))]) };
}

const items = (body: string[]) =>
  body.map((line) => line.replace(/^\s*(?:[-*+]|\d{1,3}[.)])\s+/, '').trim()).filter(Boolean);

/** `**42%** of light`, `Speed: 3 m/s` or `| 42% | of light |` as a value and its label. */
function stat(line: string): { value: string; label: string } {
  const row = line.replace(/^\||\|$/g, '').trim();
  const bold = /\*\*([^*]+)\*\*/.exec(row);
  if (bold) {
    const rest = row.slice(0, bold.index) + row.slice(bold.index + bold[0].length);
    return { value: bold[1]!, label: rest.replace(/^[\s:|·—–-]+|[\s:|·—–-]+$/g, '') };
  }
  const [, left, mark, right] = /^(.*?)\s*(:(?=\s)|\||\s[—–](?=\s))\s*(.*)$/.exec(row) ?? [];
  if (mark === undefined) return { value: row, label: '' };
  return mark === '|' ? { value: left!, label: right! } : { value: right!, label: left! };
}

const plain = (nodes: Inline[]): string =>
  nodes.map((n) => (n.kind === 'link' ? n.label : n.kind === 'math' ? n.source : 'children' in n ? plain(n.children) : n.text)).join('');

function Title({ text, tail, draw }: { text: string; tail: boolean; draw: Draw }) {
  return named(text, tail) ? (
    <p class="md-form-title" dir="auto">
      {draw.text(text, tail)}
    </p>
  ) : null;
}

function Tabs({ title, body, tail, draw }: FormProps) {
  const [chosen, setChosen] = useState(0);
  const id = useId();
  const buttons = useRef<(HTMLButtonElement | null)[]>([]);
  const { intro, parts } = sections(body, tail);
  const active = Math.min(chosen, parts.length - 1);
  const choose = (next: number) => {
    setChosen(next);
    buttons.current[next]?.focus();
  };
  const onKeyDown = (event: KeyboardEvent) => {
    const forward = document.documentElement.dir === 'rtl' ? 'ArrowLeft' : 'ArrowRight';
    const step = event.key === forward ? 1 : event.key === 'ArrowLeft' || event.key === 'ArrowRight' ? -1 : 0;
    const next = event.key === 'Home' ? 0 : event.key === 'End' ? parts.length - 1 : step ? (active + step + parts.length) % parts.length : null;
    if (next === null) return;
    event.preventDefault();
    choose(next);
  };
  return (
    <div class="md-form">
      <Title text={title} tail={tail && !body.length} draw={draw} />
      {draw.blocks(intro, tail && !parts.length)}
      {parts.length > 0 && (
        <div class="md-tabs">
          <div role="tablist" aria-label={title || undefined} onKeyDown={onKeyDown}>
            {parts.map((part, i) => (
              <button
                type="button"
                role="tab"
                id={`${id}-tab-${i}`}
                aria-controls={`${id}-panel-${i}`}
                aria-selected={i === active}
                tabIndex={i === active ? 0 : -1}
                ref={(node) => void (buttons.current[i] = node)}
                onClick={() => setChosen(i)}
                dir="auto"
              >
                {draw.text(part.label, tail && i === parts.length - 1 && !part.lines.length)}
              </button>
            ))}
          </div>
          {parts.map((part, i) => (
            <div role="tabpanel" class="md-body" id={`${id}-panel-${i}`} aria-labelledby={`${id}-tab-${i}`} tabIndex={0} hidden={i !== active}>
              {draw.blocks(part.lines, tail && i === parts.length - 1)}
            </div>
          ))}
        </div>
      )}
    </div>
  );
}

function Steps({ title, body, tail, draw }: FormProps) {
  const { intro, items: list } = steps(body);
  return (
    <div class="md-form">
      <Title text={title} tail={tail && !body.length} draw={draw} />
      {draw.blocks(intro, tail && !list.length)}
      <ol class="md-steps" aria-label={word('steps')}>
        {list.map((lines, i) => (
          <li>
            <div class="md-body">{draw.blocks(lines, tail && i === list.length - 1)}</div>
          </li>
        ))}
      </ol>
    </div>
  );
}

function Stats({ title, body, tail, draw }: FormProps) {
  const lines = items(body).filter((line) => !/^\|?[\s:|-]+\|?$/.test(line));
  return (
    <div class="md-form">
      <Title text={title} tail={tail && !body.length} draw={draw} />
      <dl class="md-stats">
        {lines.map((line, i) => {
          const last = tail && i === lines.length - 1;
          const { value, label } = stat(last ? healInline(line).text : line);
          return (
            <div>
              {/* `bdi` keeps each side's reading order while both align with the card. */}
              <dt>
                <bdi>{draw.text(label, false)}</bdi>
              </dt>
              <dd>
                <bdi>{draw.text(value, false)}</bdi>
              </dd>
            </div>
          );
        })}
      </dl>
    </div>
  );
}

function Sources({ title, body, tail, draw }: FormProps) {
  const lines = items(body);
  const chips = lines.flatMap((line, i) => {
    const nodes = scanInline(tail && i === lines.length - 1 ? healInline(line).text : line);
    const links = nodes.flatMap((n) => (n.kind === 'link' ? [n] : []));
    if (links.length > 1) return links.map((link) => ({ label: link.label, link }));
    return [{ label: plain(nodes), link: links[0] }];
  });
  const open = tail && !body.length;
  return (
    <div class="md-sources">
      <span class="md-sources-label" dir="auto">
        {named(title, open) ? draw.text(title, open) : word('sources')}
      </span>
      <ul>
        {chips.map(({ label, link }) => {
          const href = safeHref(link?.href);
          const hit = link ? draw.resolve?.(link.href, link.label) : null;
          const pick = hit ? () => draw.open(hit.id) : draw.source ? () => draw.source!({ label, href }) : null;
          const face = (
            <>
              <Icon name="file" size={12} />
              <bdi>{label}</bdi>
            </>
          );
          return (
            <li>
              {pick ? (
                <button type="button" class="md-source" title={hit?.title} onClick={pick}>
                  {face}
                </button>
              ) : (
                <span class="md-source" title={href}>
                  {face}
                </span>
              )}
            </li>
          );
        })}
      </ul>
    </div>
  );
}

const ICONS = { note: 'pen', tip: 'spark', warning: 'alert' } as const satisfies Record<string, IconName>;

function Note({ type, title, body, tail, draw }: FormProps & { type: keyof typeof ICONS }) {
  return (
    <div class={`md-callout md-${type}`} role="note" aria-label={word(type)}>
      <p class="md-callout-label" dir="auto">
        <Icon name={ICONS[type]} size={14} />
        {named(title, tail && !body.length) ? draw.text(title, tail && !body.length) : word(type)}
      </p>
      <div class="md-body">{draw.blocks(body, tail)}</div>
    </div>
  );
}

interface FormProps {
  title: string;
  body: string[];
  tail: boolean;
  draw: Draw;
}

export function Callout({ type, ...props }: FormProps & { type: CalloutType }) {
  if (type === 'steps') return <Steps {...props} />;
  if (type === 'tabs') return <Tabs {...props} />;
  if (type === 'stats') return <Stats {...props} />;
  if (type === 'sources') return <Sources {...props} />;
  return <Note type={type} {...props} />;
}

/** `[!PROS]` + `[!CONS]`, or a `[!COMPARE]` split by headings, side by side. */
export function Compare({ columns, tail, draw }: { columns: Column[]; tail: boolean; draw: Draw }) {
  const shown = columns.flatMap((column, i) => {
    const last = tail && i === columns.length - 1;
    if (column.tone) return [{ ...column, last }];
    const { intro, parts } = sections(column.body, last);
    if (!parts.length) return [{ ...column, last }];
    const lead = intro.join('').trim() ? [{ tone: null, title: column.title, body: intro, last: false }] : [];
    return [...lead, ...parts.map((p, n) => ({ tone: null, title: p.label, body: p.lines, last: last && n === parts.length - 1 }))];
  });
  return (
    <div class="md-compare">
      {shown.map(({ tone, title, body, last }) => (
        <section class={tone ? `md-column md-${tone}` : 'md-column'}>
          {(tone || named(title, last && !body.length)) && (
            <h4 dir="auto">{named(title, last && !body.length) ? draw.text(title, last && !body.length) : word(tone!)}</h4>
          )}
          <div class="md-body">{draw.blocks(body, last)}</div>
        </section>
      ))}
    </div>
  );
}
