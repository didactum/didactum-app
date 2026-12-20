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

export interface PaletteQuickAction {
  id: string;
  label: string;
  meta: string;
  icon: IconName;
  keywords: string;
  run: () => void;
}

/** Filters Cmd+K quick actions cleanly against plain query text (supports optional leading `>`). */
export function matchQuickActions(
  actions: readonly PaletteQuickAction[],
  rawText: string,
  hasFacets = false,
): PaletteQuickAction[] {
  if (actions.length === 0) return [];
  const trimmed = rawText.trim();
  const stripped = trimmed.startsWith('>') ? trimmed.slice(1).trim() : plainQuery(trimmed);
  if (!stripped) {
    return hasFacets ? [] : [...actions];
  }
  const terms = stripped.toLowerCase().split(/\s+/).filter(Boolean);
  return actions.filter((action) => {
    const haystack = `${action.label} ${action.meta} ${action.keywords}`.toLowerCase();
    return terms.every((term) => haystack.includes(term));
  });
}

export function SearchPalette(props: {
  subjects: Subject[];
  onClose: () => void;
  onPick: (hit: SearchHit) => void;
  /** Nothing matched: teach the plain words instead of stopping at a dead end. */
  onAsk: (query: string) => void;
  tutorName: string;
  /** Optional Cmd+K Spotlight quick actions (zero extra modal or toolbar clutter). */
  voiceListening?: boolean;
  onToggleVoice?: () => void;
  onOpenKcMap?: () => void;
  onTeachBack?: () => void;
  onExportMp4?: () => void;
  onOpenEngines?: () => void;
  onOpenProfile?: () => void;
  onOpenKiosk?: () => void;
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

  const allActions: PaletteQuickAction[] = [];
  if (props.onToggleVoice) {
    allActions.push({
      id: 'voice',
      label: props.voiceListening ? t('chat.micStop') : t('chat.mic'),
      meta: 'Voice',
      icon: 'mic',
      keywords: 'voice mic microphone dictate speak listen toggle',
      run: props.onToggleVoice,
    });
  }
  if (props.onOpenKcMap) {
    allActions.push({
      id: 'kc-map',
      label: t('nav.graph'),
      meta: 'KC Map',
      icon: 'graph',
      keywords: 'kc map concept graph zoom out knowledge overview',
      run: props.onOpenKcMap,
    });
  }
  if (props.onTeachBack) {
    allActions.push({
      id: 'teach-back',
      label: t('teachBack.action'),
      meta: 'Sheet',
      icon: 'spark',
      keywords: 'teach back explain memory sheet active recall',
      run: props.onTeachBack,
    });
  }
  if (props.onExportMp4) {
    allActions.push({
      id: 'export-mp4',
      label: 'Export Sheet MP4',
      meta: 'Video',
      icon: 'download',
      keywords: 'export sheet mp4 video render movie download',
      run: props.onExportMp4,
    });
  }
  if (props.onOpenEngines) {
    allActions.push({
      id: 'engines',
      label: 'Settings & Engines',
      meta: 'Settings',
      icon: 'settings',
      keywords: 'settings engines model setup local cloud preferences',
      run: props.onOpenEngines,
    });
  }
  if (props.onOpenProfile) {
    allActions.push({
      id: 'profile',
      label: t('profile.title'),
      meta: 'Profile',
      icon: 'user',
      keywords: 'profile learner preferences language',
      run: props.onOpenProfile,
    });
  }
  if (props.onOpenKiosk) {
    allActions.push({
      id: 'kiosk',
      label: t('app.kioskShortcut'),
      meta: 'Kiosk',
      icon: 'lock',
      keywords: 'kiosk lock exam mode educator',
      run: props.onOpenKiosk,
    });
  }

  const matchedActions = matchQuickActions(allActions, text, facets.length > 0);
  const hitList = hits ?? [];

  type PaletteRow =
    | { kind: 'action'; domId: string; action: PaletteQuickAction }
    | { kind: 'hit'; domId: string; hit: SearchHit }
    | { kind: 'ask'; domId: string; query: string };

  const rows: PaletteRow[] = [
    ...matchedActions.map((action): PaletteRow => ({ kind: 'action', domId: `action-${action.id}`, action })),
    ...hitList.map((hit, i): PaletteRow => ({ kind: 'hit', domId: `hit-${i}`, hit })),
    ...(askQuery ? [{ kind: 'ask', domId: 'hit-ask', query: askQuery } as PaletteRow] : []),
  ];

  const activeIndex = rows.length > 0 ? Math.min(active, rows.length - 1) : -1;

  const runAction = (action: PaletteQuickAction) => {
    props.onClose();
    action.run();
  };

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

  useEffect(() => {
    setActive(0);
  }, [text]);

  useEffect(() => input.current?.focus(), []);
  useEffect(() => {
    list.current?.querySelector('[aria-selected="true"]')?.scrollIntoView?.({ block: 'nearest' });
  }, [activeIndex, hits, matchedActions.length]);

  const apply = (facet: string) => {
    setFacets((current) => tokenizeQuery(toggleFacet(current.join(' '), facet), true));
    setPicking(false);
    input.current?.focus();
  };

  const onKey = (event: KeyboardEvent) => {
    const count = rows.length;
    if (event.key === 'ArrowDown' || event.key === 'ArrowUp') {
      event.preventDefault();
      if (count) setActive((i) => (i + (event.key === 'ArrowDown' ? 1 : count - 1)) % count);
    } else if (event.key === 'Enter' && !event.isComposing) {
      event.preventDefault();
      const row = activeIndex >= 0 ? rows[activeIndex] : undefined;
      if (!row) return;
      if (row.kind === 'action') runAction(row.action);
      else if (row.kind === 'hit') props.onPick(row.hit);
      else props.onAsk(row.query);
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
          aria-activedescendant={activeIndex >= 0 ? rows[activeIndex]?.domId : undefined}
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
        {rows.map((row, idx) => {
          if (row.kind === 'action') {
            return (
              <li
                key={row.domId}
                id={row.domId}
                class="palette-action"
                role="option"
                data-action-id={row.action.id}
                aria-selected={idx === activeIndex}
                onMouseMove={() => setActive(idx)}
                onClick={() => runAction(row.action)}
              >
                <Icon name={row.action.icon} />
                <div>
                  <p class="hit-title ellipsis" dir="auto">{row.action.label}</p>
                </div>
                <span class="hit-meta palette-action-badge">{row.action.meta}</span>
              </li>
            );
          }
          if (row.kind === 'hit') {
            const { hit } = row;
            return (
              <li
                key={`${hit.hitType}-${hit.id}`}
                id={row.domId}
                role="option"
                aria-selected={idx === activeIndex}
                onMouseMove={() => setActive(idx)}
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
            );
          }
          return (
            <li
              key={row.domId}
              id={row.domId}
              role="option"
              aria-selected={idx === activeIndex}
              onMouseMove={() => setActive(idx)}
              onClick={() => props.onAsk(row.query)}
            >
              <Icon name="spark" />
              <div>
                <p class="hit-title ellipsis" dir="auto">{t('search.ask', { tutor: props.tutorName, query: row.query })}</p>
              </div>
            </li>
          );
        })}
      </ul>
      <p class="palette-foot" role="status">
        {error ?? (hits === null && matchedActions.length === 0 ? t('search.searching') : rows.length === 0 ? t('search.none') : t('search.help'))}
      </p>
    </Modal>
  );
}
