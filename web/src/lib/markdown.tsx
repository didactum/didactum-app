// A small Markdown renderer for tutor replies. It builds elements, never HTML strings, so
// model output cannot inject markup. Links are shown, not followed: the app is offline.
// Scanning, streaming repair and the reply forms live in `markdown/`.

import { useEffect, useRef, useState } from 'preact/hooks';
import { call } from '../api';
import { getLocale, t } from '../i18n';
import { searchQuery } from './format';
import type { ExplainerSummary } from '../types';
import type { SourceRef } from './markdown/forms';
import { Blocks, type Context } from './markdown/render';
import { parse, type Parsed } from './markdown/scan';

export type { SourceRef };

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
  let path = href.replace(/^[a-z]+:\/*|^\/+/i, '').replace(/^(?:explainers?|lessons?|quizzes|quiz|decks?|flashcards?|cheatsheets?)\//i, '');
  try {
    path = decodeURIComponent(path);
  } catch {
    // A half-streamed or stray `%` is matched as written.
  }
  const key = norm(path);
  const byKey = items.find((i) => i.id === key || norm(i.slug) === key || norm(i.title) === key);
  return byKey ?? items.find((i) => norm(i.title) === norm(label)) ?? null;
}

function useLibrary(active: boolean): ExplainerSummary[] | null {
  const [items, setItems] = useState<ExplainerSummary[] | null>(null);
  useEffect(() => {
    if (!active) return;
    let live = true;
    void libraryItems().then((found) => live && setItems(found));
    return () => void (live = false);
  }, [active]);
  return items;
}

const HAS_LINK = /\[[^\]\n]+\]\([^)\s]+\)/;

interface MarkdownProps {
  text: string;
  copyable?: boolean;
  onOpen?: (id: string) => void;
  /** Makes `[!SOURCES]` chips that name no lesson clickable. */
  onSource?: (source: SourceRef) => void;
  /** The reply is still arriving: hold back or close whatever is half typed at its end. */
  streaming?: boolean;
}

export function Markdown({ text, copyable = false, onOpen, onSource, streaming = false }: MarkdownProps) {
  const items = useLibrary(!!onOpen && HAS_LINK.test(text));
  const previous = useRef<Parsed>();
  const parsed = (previous.current = parse(text, streaming, previous.current));
  // Unchanged blocks are not redrawn, so their buttons must call whatever the parent passed last.
  const latest = useRef({ onOpen, onSource });
  latest.current = { onOpen, onSource };
  const [stable] = useState(() => ({
    open: (id: string) => latest.current.onOpen?.(id),
    source: (source: SourceRef) => latest.current.onSource?.(source),
  }));
  const context: Context = {
    resolve: onOpen && items ? (href, label) => resolveLibraryLink(items, href, label) : undefined,
    open: stable.open,
    source: onSource ? stable.source : undefined,
    copy: copyable ? (code) => <CopyButton text={code} /> : undefined,
    version: [getLocale(), copyable, !!onSource, onOpen && items ? items.length : -1].join(),
  };
  return (
    <div class="md">
      <Blocks parsed={parsed} context={context} />
    </div>
  );
}
