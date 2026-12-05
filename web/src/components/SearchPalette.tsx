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

const FACETS = ['kind:lesson', 'kind:quiz', 'kind:flashcards', 'due:today', 'mastery:low'];

const HIT_ICON: Record<SearchHit['hitType'], IconName> = {
  explainer: 'lesson',
  flashcard: 'flashcards',
  message: 'chat',
  attachment: 'file',
};

const DEBOUNCE_MS = 110;

/** Adds or removes a facet token; a new kind or subject replaces the old one. */
export function toggleFacet(query: string, facet: string): string {
  const tokens: string[] = query.match(/(?:[^\s"]+|"[^"]*"?)+/g) ?? [];
  if (tokens.includes(facet)) return tokens.filter((t) => t !== facet).join(' ');
  const prefix = facet.slice(0, facet.indexOf(':') + 1);
  return [...tokens.filter((t) => !t.startsWith(prefix)), facet].join(' ') + ' ';
}

export function SearchPalette(props: {
  subjects: Subject[];
  onClose: () => void;
  onPick: (hit: SearchHit) => void;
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

  useEffect(() => {
    const mine = ++sequence.current;
    const timer = setTimeout(
      () => {
        call<SearchHit[]>('search_library', { query: searchQuery({ q: text.trim(), scope, limit: 40 }) }).then(
          (found) => {
            if (mine !== sequence.current) return;
            setHits(found);
            setActive(0);
            setError(null);
          },
          (reason) => mine === sequence.current && setError(errorText(reason)),
        );
      },
      text ? DEBOUNCE_MS : 0,
    );
    return () => clearTimeout(timer);
  }, [text, scope]);

  useEffect(() => input.current?.focus(), []);
  useEffect(() => {
    list.current?.querySelector('[aria-selected="true"]')?.scrollIntoView({ block: 'nearest' });
  }, [active, hits]);

  const apply = (facet: string) => {
    setText((current) => toggleFacet(current, facet));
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
          aria-activedescendant={hits?.length ? `hit-${active}` : undefined}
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
          <button type="button" class="facet" aria-expanded={picking} onClick={() => setPicking(!picking)}>
            sub:
          </button>
          {FACETS.map((facet) => (
            <button key={facet} type="button" class="facet" aria-pressed={text.split(/\s+/).includes(facet)} onClick={() => apply(facet)}>
              {facet}
            </button>
          ))}
        </div>
        {picking && (
          <div class="facets subjects">
            {props.subjects.length === 0 && <span class="rail-hint">{t('search.noSubjects')}</span>}
            {props.subjects.map((s) => (
              <button
                key={s.id}
                type="button"
                class="facet"
                onClick={() => apply(/\s/.test(s.slug) ? `sub:"${s.slug}"` : `sub:${s.slug}`)}
              >
                sub:{s.slug}
              </button>
            ))}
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
      </ul>
      <p class="palette-foot" role="status">
        {error ?? (hits === null ? t('search.searching') : hits.length === 0 ? t('search.none') : t('search.help'))}
      </p>
    </Modal>
  );
}
