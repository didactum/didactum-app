// Draws scanned blocks. A block whose source has not changed is not drawn again, so earlier
// paragraphs and formulas stay put while a reply streams.

import { Component, type ComponentChildren } from 'preact';
import type { ExplainerSummary } from '../../types';
import { Callout, Compare, type Draw, type SourceRef } from './forms';
import { healInline } from './healInline';
import { type Inline, scanInline } from './inline';
import { safeHref } from './links';
import { Formula } from './math';
import { type Block, parse, type Parsed } from './scan';

export interface Context {
  resolve?: (href: string, label: string) => ExplainerSummary | null;
  open: (id: string) => void;
  source?: (source: SourceRef) => void;
  copy?: (code: string) => ComponentChildren;
  /** Changes when something outside the source changes what a block shows. */
  version: string;
}

// Models also write LaTeX with no delimiters. A run of symbols is math once it holds a command.
const COMMAND =
  '\\\\(?:mathbf|mathbb|boldsymbol|mathrm|text|operatorname|frac|sqrt|vec|hat|to|rightarrow|Rightarrow|mapsto|implies|iff|cdot|times|in|neq?|leq?|geq?|approx|lambda|alpha|beta|theta|pi|sum|int)(?![a-zA-Z])';
const GROUP = '\\{(?:[^{}\\n]|\\{[^{}\\n]*\\})*\\}';
const TERM = `(?:${COMMAND}|${GROUP}|(?<![a-zA-Z])[a-zA-Z](?![a-zA-Z])|\\d+(?:\\.\\d+)?|[=+\\-<>^_()|])`;
const BARE = new RegExp(`(${TERM}(?:[ ,]*${TERM})*)`, 'g');
const HAS_COMMAND = new RegExp(COMMAND);

/** Prose between delimited tokens, with any undelimited LaTeX typeset. */
function prose(text: string, partial: boolean): ComponentChildren[] {
  if (!HAS_COMMAND.test(text)) return [text];
  return text.split(BARE).map((part, i) => (i % 2 && HAS_COMMAND.test(part) ? <Formula source={part} partial={partial} /> : part));
}

function inline(nodes: Inline[], context: Context, tail: boolean, unfinished?: Inline): ComponentChildren[] {
  return nodes.flatMap((node): ComponentChildren[] => {
    switch (node.kind) {
      case 'text':
        return prose(node.text, tail);
      case 'code':
        return [
          <bdi dir="ltr">
            <code dir="ltr">{node.text}</code>
          </bdi>,
        ];
      case 'math':
        return [<Formula source={node.source} partial={node === unfinished} />];
      case 'link': {
        const hit = context.resolve?.(node.href, node.label);
        return [
          hit ? (
            <button type="button" class="md-link open" title={hit.title} onClick={() => context.open(hit.id)}>
              {node.label}
            </button>
          ) : (
            <span class="md-link" title={safeHref(node.href)}>
              {node.label}
            </span>
          ),
        ];
      }
      default: {
        const Tag = node.kind;
        return [<Tag>{inline(node.children, context, tail, unfinished)}</Tag>];
      }
    }
  });
}

/** One run of text; `tail` heals what is still being typed at its end. */
function text(source: string, context: Context, tail: boolean): ComponentChildren[] {
  const healed = tail ? healInline(source) : { text: source, openMath: false };
  const nodes = scanInline(healed.text);
  const last = (list: Inline[]): Inline | undefined => {
    const node = list[list.length - 1];
    return node && 'children' in node ? last(node.children) : node;
  };
  return inline(nodes, context, tail, healed.openMath ? last(nodes) : undefined);
}

function block(node: Block, context: Context, tail: boolean): ComponentChildren {
  const draw: Draw = {
    blocks: (lines, open) => <Blocks parsed={parse(lines.join('\n'), open)} context={context} />,
    text: (source, open) => text(source, context, open),
    resolve: context.resolve,
    open: context.open,
    source: context.source,
  };
  switch (node.kind) {
    case 'p':
      return <p dir="auto">{text(node.text, context, tail)}</p>;
    case 'heading': {
      const Tag = node.level === 3 ? 'h3' : 'h4';
      return <Tag dir="auto">{text(node.text, context, tail)}</Tag>;
    }
    case 'ul':
    case 'ol': {
      const Tag = node.kind;
      return (
        <Tag>
          {node.items.map((item, i) => (
            <li dir="auto">{text(item, context, tail && i === node.items.length - 1)}</li>
          ))}
        </Tag>
      );
    }
    case 'quote':
      return <blockquote dir="auto">{text(node.text, context, tail)}</blockquote>;
    case 'code':
      return (
        <pre dir="ltr">
          <code>{node.code}</code>
          {context.copy?.(node.code)}
        </pre>
      );
    case 'math':
      return (
        <div class="md-math">
          <Formula source={node.source} partial={node.open} />
        </div>
      );
    case 'table':
      return (
        <div class="md-table">
          <table>
            <tbody>
              {node.rows.map((row, r) => (
                <tr>
                  {row.map((cell, c) => {
                    const Cell = r === 0 ? 'th' : 'td';
                    const open = tail && r === node.rows.length - 1 && !row.slice(c + 1).join('');
                    return <Cell dir="auto">{text(cell, context, open)}</Cell>;
                  })}
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      );
    case 'callout':
      return <Callout type={node.type} title={node.title} body={node.body} tail={tail} draw={draw} />;
    case 'compare':
      return <Compare columns={node.columns} tail={tail} draw={draw} />;
  }
}

interface BlockProps {
  node: Block;
  tail: boolean;
  context: Context;
  version: string;
}

class BlockView extends Component<BlockProps> {
  shouldComponentUpdate(next: BlockProps) {
    const { node, tail, version } = this.props;
    return next.node.raw !== node.raw || next.node.kind !== node.kind || next.tail !== tail || next.version !== version;
  }

  render({ node, tail, context }: BlockProps) {
    return <>{block(node, context, tail)}</>;
  }
}

export function Blocks({ parsed, context }: { parsed: Parsed; context: Context }) {
  return (
    <>
      {parsed.blocks.map((node) => (
        <BlockView key={node.from} node={node} context={context} version={context.version} tail={parsed.streaming && node.to === parsed.end} />
      ))}
    </>
  );
}
