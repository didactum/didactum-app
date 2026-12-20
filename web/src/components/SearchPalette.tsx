import { useEffect, useRef, useState } from 'preact/hooks';
import { call, errorText } from '../api';
import { type MessageKey, t } from '../i18n';
import { percent, searchQuery } from '../lib/format';
import { Snippet } from '../lib/snippet';
import type { SearchHit, SearchScope, Subject } from '../types';
import { Icon, type IconName } from './Icons';
import { Modal } from './ui';

const SCOPES: [SearchScope, MessageKey][] = [
  ['all', 'library.all'],
  ['explainers', 'library.explainers'],
  ['flashcards', 'nav.flashcards'],
  ['messages', 'search.chats'],
  ['attachments', 'search.files'],
];

// Each filter is a chip with a plain label; its query token is sent with the search, never typed into the box.
const FACETS: [string, MessageKey][] = [
  ['kind:lesson', 'nav.lessons'],
  ['kind:quiz', 'nav.quizzes'],
  ['kind:flashcards', 'nav.flashcards'],
  ['due:today', 'nav.due'],
  ['mastery:low', 'nav.weak'],
  ['is:pinned', 'nav.pinned'],
];

const HIT_ICON: Record<SearchHit['hitType'], IconName> = {
  explainer: 'lesson',
  flashcard: 'flashcards',
  message: 'chat',
  attachment: 'file',
};

const DEBOUNCE_MS = 110;

export type HitRoute =
  | { to: 'chat'; conversationId: string; explainerId: string | null }
  | { to: 'source'; attachmentId: string; conversationId: string | null }
  | { to: 'explainer'; id: string }
  | null;

/** Where a hit leads. A file opens on the Stage beside its chat; a chat hit belongs to its conversation, whatever lesson it also points at. */
export function routeHit(hit: SearchHit): HitRoute {
  if (hit.hitType === 'attachment') return { to: 'source', attachmentId: hit.id, conversationId: hit.conversationId };
  if (hit.hitType === 'message' && hit.conversationId) {
    return { to: 'chat', conversationId: hit.conversationId, explainerId: hit.explainerId };
  }
  if (hit.explainerId) return { to: 'explainer', id: hit.explainerId };
  if (hit.hitType === 'explainer') return { to: 'explainer', id: hit.id };
  if (hit.conversationId) return { to: 'chat', conversationId: hit.conversationId, explainerId: null };
  return null;
}

/**
 * Splits a search query into tokens, preserving double-quoted spans (`sub:"two words"`)
 * and dropping empty quotes (`""`). Mirrors `tokenize_raw_query` in
 * `crates/protocol/src/validation.rs`; `preserveQuotes` keeps `"` characters intact
 * when rewriting serialized facet tokens.
 */
function tokenizeQuery(query: string, preserveQuotes = false): string[] {
  const tokens: string[] = [];
  let current = '';
  let content = '';
  let inQuotes = false;

  for (const ch of query) {
    if (ch === '"') {
      inQuotes = !inQuotes;
      if (preserveQuotes) current += ch;
    } else if (/\s/.test(ch) && !inQuotes) {
      if (content) tokens.push(current);
      current = '';
      content = '';
    } else {
      current += ch;
      content += ch;
    }
  }
  if (content) tokens.push(current);
  return tokens;
}

const tokenize = (query: string): string[] => tokenizeQuery(query);

/** What is left once the facet tokens (`kind:lesson`, `sub:"a b"`) are taken out: the words to teach. */
export const plainQuery = (query: string): string =>
  tokenize(query)
    .filter((token) => !/^(sub|subject|topic|kind|tag|due|is|pinned|mastery):/i.test(token))
    .join(' ')
    .trim();

/** Adds or removes a facet token; a new kind or subject replaces the old one. */
export function toggleFacet(query: string, facet: string): string {
  const tokens = tokenizeQuery(query, true);
  if (tokens.includes(facet)) return tokens.filter((t) => t !== facet).join(' ');
  const prefix = facet.slice(0, facet.indexOf(':') + 1);
  return [...tokens.filter((t) => !t.startsWith(prefix)), facet].join(' ') + ' ';
}

export function SearchPalette(props: {
  subjects: Subject[];
  onClose: () => void;
  onPick: (hit: SearchHit) => void;
  /** Nothing matched: teach the plain words instead of stopping at a dead end. */
  onAsk: (query: string) => void;
  tutorName: string;
}) {
  const [text, setText] = useState('');
  const [scope, setScope] = useState<SearchScope>('all');
  const [hits, setHits] = useState<SearchHit[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [active, setActive] = useState(0);
  const [picking, setPicking] = useState(false);
  const input = useRef<HTMLInputElement>(null);
  const list = useRef<HTMLUListElement>(null);
  const sequence = useRef(0);
  const [facets, setFacets] = useState<string[]>([]);
  const query = [text.trim(), ...facets].filter(Boolean).join(' ');
  const askQuery = hits?.length === 0 ? plainQuery(text) : '';

  useEffect(() => {
    const mine = ++sequence.current;
    const timer = setTimeout(
      () => {
        call<SearchHit[]>('search_library', { query: searchQuery({ q: query, scope, limit: 40 }) }).then(
          (found) => {
            if (mine !== sequence.current) return;
            setHits(found);
            setActive(0);
            setError(null);
          },
          (reason) => mine === sequence.current && setError(errorText(reason)),
        );
      },
      query ? DEBOUNCE_MS : 0,
    );
    return () => clearTimeout(timer);
  }, [query, scope]);

  useEffect(() => input.current?.focus(), []);
  useEffect(() => {
    list.current?.querySelector('[aria-selected="true"]')?.scrollIntoView({ block: 'nearest' });
  }, [active, hits]);

  const apply = (facet: string) => {
    setFacets((current) => tokenizeQuery(toggleFacet(current.join(' '), facet), true));
    setPicking(false);
    input.current?.focus();
  };

  const onKey = (event: KeyboardEvent) => {
    const count = hits?.length ?? 0;
    if (event.key === 'ArrowDown' || event.key === 'ArrowUp') {
      event.preventDefault();
      if (count) setActive((i) => (i + (event.key === 'ArrowDown' ? 1 : count - 1)) % count);
    } else if (event.key === 'Enter' && !event.isComposing) {
      event.preventDefault();
      const hit = hits?.[active];
      if (hit) props.onPick(hit);
      else if (askQuery) props.onAsk(askQuery);
    } else if (event.key === 'Escape') {
      event.preventDefault();
      props.onClose();
    }
  };

  return (
    <Modal label={t('search.label')} class="palette" onClose={props.onClose}>
      <div class="palette-input">
        <Icon name="search" size={18} />
        <input
          ref={input}
          value={text}
          role="combobox"
          aria-expanded="true"
          aria-controls="palette-results"
          aria-activedescendant={hits?.length ? `hit-${active}` : askQuery ? 'hit-ask' : undefined}
          aria-label={t('search.placeholder')}
          placeholder={t('search.placeholder')}
          dir="auto"
          spellcheck={false}
          onInput={(e) => setText(e.currentTarget.value)}
          onKeyDown={onKey}
        />
        <kbd>Esc</kbd>
      </div>
      <div class="palette-controls">
        <div class="segmented" role="group" aria-label={t('search.scope')}>
          {SCOPES.map(([value, label]) => (
            <button
              key={value}
              type="button"
              aria-pressed={scope === value}
              onClick={() => {
                setScope(value);
                // The arrow keys and Enter live on the search field.
                input.current?.focus();
              }}
            >
              {t(label)}
            </button>
          ))}
        </div>
        <div class="facets">
          <button
            type="button"
            class="facet"
            aria-expanded={picking}
            aria-pressed={facets.some((token) => token.startsWith('sub:'))}
            onClick={() => setPicking(!picking)}>
            {t('organize.subject')}
          </button>
          {FACETS.map(([facet, label]) => (
            <button key={facet} type="button" class="facet" aria-pressed={facets.includes(facet)} onClick={() => apply(facet)}>
              {t(label)}
            </button>
          ))}
        </div>
        {picking && (
          <div class="facets subjects">
            {props.subjects.length === 0 && <span class="rail-hint">{t('search.noSubjects')}</span>}
            {props.subjects.map((s) => {
              const facet = /\s/.test(s.slug) ? `sub:"${s.slug}"` : `sub:${s.slug}`;
              return (
                <button key={s.id} type="button" class="facet" aria-pressed={facets.includes(facet)} onClick={() => apply(facet)}>
                  {s.name}
                </button>
              );
            })}
          </div>
        )}
      </div>
      <ul class="results" id="palette-results" role="listbox" aria-label={t('search.results')} ref={list}>
        {hits?.map((hit, i) => (
          <li
            key={`${hit.hitType}-${hit.id}`}
            id={`hit-${i}`}
            role="option"
            aria-selected={i === active}
            onMouseMove={() => setActive(i)}
            onClick={() => props.onPick(hit)}
          >
            <Icon name={hit.kind && hit.hitType === 'explainer' ? hit.kind : HIT_ICON[hit.hitType]} />
            <div>
              <p class="hit-title ellipsis" dir="auto">{hit.title}</p>
              {hit.snippet && (
                <p class="hit-snippet" dir="auto">
                  <Snippet text={hit.snippet} />
                </p>
              )}
            </div>
            <span class="hit-meta">
              {[hit.subjectName, hit.topicName].filter(Boolean).join(' › ')}
              {hit.masteryScore !== null && hit.masteryScore !== undefined ? ` · ${percent(hit.masteryScore)}%` : ''}
            </span>
          </li>
        ))}
        {askQuery && (
          <li id="hit-ask" role="option" aria-selected="true" onClick={() => props.onAsk(askQuery)}>
            <Icon name="spark" />
            <div>
              <p class="hit-title ellipsis" dir="auto">{t('search.ask', { tutor: props.tutorName, query: askQuery })}</p>
            </div>
          </li>
        )}
      </ul>
      <p class="palette-foot" role="status">
        {error ?? (hits === null ? t('search.searching') : hits.length === 0 ? t('search.none') : t('search.help'))}
      </p>
    </Modal>
  );
}
