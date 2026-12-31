import { useEffect, useRef, useState } from 'preact/hooks';
import { call, errorText } from '../api';
import type { ComponentChildren } from 'preact';
import { BRAND } from '../brand.generated';
import { type MessageKey, t, tn } from '../i18n';
import type { Conversation, Subject, Topic } from '../types';
import { BrandMark, Icon, type IconName } from './Icons';
import { ConfirmButton, notify } from './ui';

export type SmartView =
  | 'all'
  | 'due'
  | 'lesson'
  | 'board'
  | 'notebook'
  | 'slideshow'
  | 'quiz'
  | 'test'
  | 'flashcards'
  | 'cheatsheet'
  | 'sources'
  | 'weak'
  | 'pinned'
  | 'graph'
  | 'trash';

export interface LibraryFilter {
  view: SmartView;
  subjectId?: string;
  topicId?: string;
}

const VIEWS: [SmartView, MessageKey, IconName][] = [
  ['all', 'nav.all', 'library'],
  ['due', 'nav.due', 'due'],
  ['graph', 'nav.graph', 'graph'],
  ['pinned', 'nav.pinned', 'pin'],
];

/** Subject colours are free text in the database; only plain hex reaches the page. */
export const subjectColor = (color: string): string => (/^#[0-9a-f]{3,8}$/i.test(color) ? color : '#F7D16C');

const SWATCHES = ['#F7D16C', '#6EE7B7', '#7DB8F0', '#F4A261', '#E58FB1', '#B7A3F0', '#F87171'];

function InlineAdd(props: { label: string; onAdd: (name: string) => Promise<void>; onDone: () => void }) {
  const [name, setName] = useState('');
  const input = useRef<HTMLInputElement>(null);
  useEffect(() => input.current?.focus(), []);
  return (
    <form
      class="inline-add"
      onSubmit={async (event) => {
        event.preventDefault();
        const value = (input.current?.value ?? name).trim();
        if (!value) return props.onDone();
        try {
          await props.onAdd(value);
          props.onDone();
        } catch (error) {
          notify(errorText(error), 'bad');
        }
      }}
    >
      <input
        ref={input}
        aria-label={props.label}
        placeholder={props.label}
        maxLength={80}
        value={name}
        onInput={(e) => setName(e.currentTarget.value)}
        onKeyDown={(e) => e.key === 'Escape' && props.onDone()}
        onBlur={() => !name.trim() && props.onDone()}
      />
    </form>
  );
}

export interface NavRailProps {
  /** Chats with a finished lesson the learner has not opened. */
  readyChats?: ReadonlySet<string>;
  collapsed: boolean;
  filter: LibraryFilter;
  libraryActive: boolean;
  /** Opens Code mode; absent in builds without it and while Kiosk Mode is locked. */
  onCode?: () => void;
  codeActive?: boolean;
  dueCount: number;
  subjects: Subject[];
  conversations: Conversation[];
  activeConversationId: string | null;
  onFilter: (filter: LibraryFilter) => void;
  onSearch: () => void;
  onNewChat: () => void;
  onSelectChat: (id: string) => void;
  onDeleteChat: (id: string) => void;
  onLibraryChanged: () => void;
  /** False until the first subjects snapshot loads, so boot hydration doesn't expand every subject. */
  libraryReady?: boolean;
  onSubjectUpserted?: (subject: Subject) => void;
  onTopicUpserted?: (subjectId: string, topic: Topic) => void;
  /** The one anchor for everything that is not learning: the Studio menu. */
  footer?: ComponentChildren;
}

export function NavRail(props: NavRailProps) {
  const [open, setOpen] = useState<Record<string, boolean>>({});
  const [adding, setAdding] = useState<string | null>(null);
  const prevTopics = useRef<Map<string, number> | null>(null);
  const { filter } = props;
  const selected = (view: SmartView) => props.libraryActive && filter.view === view && !filter.subjectId;

  // Auto-expand any subject that gains a topic (via +, Syllabus, or the AI tutor).
  useEffect(() => {
    if (props.libraryReady === false) {
      prevTopics.current = null;
      return;
    }
    const nextCounts = new Map(props.subjects.map((s) => [s.id, s.topics.length]));
    if (prevTopics.current === null) {
      prevTopics.current = nextCounts;
      return;
    }
    const toExpand: string[] = [];
    for (const subject of props.subjects) {
      const prior = prevTopics.current.get(subject.id);
      if ((prior !== undefined && subject.topics.length > prior) || (prior === undefined && subject.topics.length > 0)) {
        toExpand.push(subject.id);
      }
    }
    prevTopics.current = nextCounts;
    if (toExpand.length > 0) {
      setOpen((prev) => {
        let changed = false;
        const next = { ...prev };
        for (const id of toExpand) {
          if (!next[id]) {
            next[id] = true;
            changed = true;
          }
        }
        return changed ? next : prev;
      });
    }
  }, [props.subjects, props.libraryReady]);

  const remove = async (cmd: 'delete_subject' | 'delete_topic', id: string) => {
    try {
      await call(cmd, { id });
      if (filter.subjectId === id || filter.topicId === id) props.onFilter({ view: 'all' });
      props.onLibraryChanged();
    } catch (error) {
      notify(errorText(error), 'bad');
    }
  };

  return (
    <nav class="rail" aria-label={t('nav.library')}>
      <div class="rail-head">
        <div class="brand">
          <BrandMark />
          <span class="wordmark">{BRAND.DISPLAY}</span>
        </div>
        <button type="button" class="rail-search" onClick={props.onSearch} title={t('nav.quickSearchTitle')}>
          <Icon name="search" />
          <span>{t('nav.quickSearch')}</span>
          <kbd dir="ltr">⌘K</kbd>
        </button>
        <button type="button" class="button primary rail-new" onClick={props.onNewChat} title={t('nav.newChatTitle')}>
          <Icon name="plus" />
          <span>{t('nav.newChat')}</span>
        </button>
      </div>

      <div class="rail-scroll">
        <ul class="rail-list">
          {VIEWS.map(([view, key, icon]) => {
            const label = t(key);
            return (
            <li key={view}>
              <button
                type="button"
                class="rail-item"
                aria-current={selected(view) ? 'page' : undefined}
                title={label}
                onClick={() => props.onFilter({ view })}
              >
                <Icon name={icon} />
                <span>{label}</span>
                {view === 'due' && props.dueCount > 0 && (
                  <span class="count hot" aria-label={t('nav.cardsDue', { cards: tn('count.card', props.dueCount) })}>
                    {props.dueCount}
                  </span>
                )}
              </button>
            </li>
            );
          })}
        </ul>

        {props.onCode && (
          <ul class="rail-list">
            <li>
              <button
                type="button"
                class="rail-item"
                aria-current={props.codeActive ? 'page' : undefined}
                title={t('nav.code')}
                onClick={props.onCode}
              >
                <Icon name="tool" />
                <span>{t('nav.code')}</span>
              </button>
            </li>
          </ul>
        )}

        <section class="rail-section">
          <header>
            <h2>{t('nav.subjects')}</h2>
            <button type="button" class="icon-button" aria-label={t('nav.addSubject')} title={t('nav.addSubject')} onClick={() => setAdding('')}>
              <Icon name="plus" size={14} />
            </button>
          </header>
          {adding === '' && (
            <InlineAdd
              label={t('nav.newSubject')}
              onDone={() => setAdding(null)}
              onAdd={async (name) => {
                const color = SWATCHES[props.subjects.length % SWATCHES.length];
                const created = await call<Subject>('upsert_subject', { name, color });
                if (created && typeof created === 'object' && typeof created.id === 'string') {
                  props.onSubjectUpserted?.(created);
                }
                props.onLibraryChanged();
              }}
            />
          )}
          {props.subjects.length === 0 && adding === null && (
            <button type="button" class="rail-item subtle" onClick={() => setAdding('')}>
              <Icon name="plus" size={13} />
              <span>{t('nav.addSubject')}</span>
            </button>
          )}
          <ul class="rail-list">
            {props.subjects.map((subject) => {
              const expanded = open[subject.id] ?? filter.subjectId === subject.id;
              return (
                <li key={subject.id}>
                  <div class="rail-row">
                    <button
                      type="button"
                      class="twisty"
                      aria-expanded={expanded}
                      aria-label={t(expanded ? 'nav.collapse' : 'nav.expand', { name: subject.name })}
                      onClick={() => setOpen({ ...open, [subject.id]: !expanded })}
                    >
                      <Icon name={expanded ? 'down' : 'chevron'} size={13} />
                    </button>
                    <button
                      type="button"
                      class="rail-item"
                      title={subject.name}
                      aria-current={props.libraryActive && filter.subjectId === subject.id && !filter.topicId ? 'page' : undefined}
                      onClick={() => {
                        setOpen({ ...open, [subject.id]: true });
                        props.onFilter({ view: 'all', subjectId: subject.id });
                      }}
                      onKeyDown={(e) => {
                        const rtl = document.documentElement.dir === 'rtl';
                        const expandKey = rtl ? 'ArrowLeft' : 'ArrowRight';
                        const collapseKey = rtl ? 'ArrowRight' : 'ArrowLeft';
                        if (e.key === expandKey && !expanded) {
                          e.preventDefault();
                          setOpen({ ...open, [subject.id]: true });
                        } else if (e.key === collapseKey && expanded) {
                          e.preventDefault();
                          setOpen({ ...open, [subject.id]: false });
                        }
                      }}
                    >
                      <span class="dot" style={{ background: subjectColor(subject.color) }} />
                      <span class="ellipsis" dir="auto">{subject.name}</span>
                      <span class="count">{subject.explainerCount}</span>
                    </button>
                    <ConfirmButton
                      class="row-action"
                      label={t('nav.deleteSubject', { name: subject.name })}
                      confirmLabel={t('nav.confirmDelete', { name: subject.name })}
                      onConfirm={() => void remove('delete_subject', subject.id)}
                    />
                  </div>
                  {expanded && (
                    <ul class="rail-topics">
                      {subject.topics.map((topic) => (
                        <li key={topic.id} class="rail-row">
                          <button
                            type="button"
                            class="rail-item"
                            title={topic.name}
                            aria-current={props.libraryActive && filter.topicId === topic.id ? 'page' : undefined}
                            onClick={() => props.onFilter({ view: 'all', subjectId: subject.id, topicId: topic.id })}
                          >
                            <span class="ellipsis" dir="auto">{topic.name}</span>
                            <span class="mastery-pill" title={t('nav.topicMastery', { items: tn('count.item', topic.explainerCount) })}>
                              {Math.round(topic.masteryPct)}%
                            </span>
                          </button>
                          <ConfirmButton
                            class="row-action"
                            label={t('nav.deleteTopic', { name: topic.name })}
                            confirmLabel={t('nav.confirmDelete', { name: topic.name })}
                            onConfirm={() => void remove('delete_topic', topic.id)}
                          />
                        </li>
                      ))}
                      <li>
                        {adding === subject.id ? (
                          <InlineAdd
                            label={t('nav.newTopic')}
                            onDone={() => setAdding(null)}
                            onAdd={async (name) => {
                              const created = await call<Topic>('upsert_topic', { subjectId: subject.id, name });
                              setOpen((prev) => ({ ...prev, [subject.id]: true }));
                              if (created && typeof created === 'object' && typeof created.id === 'string') {
                                props.onTopicUpserted?.(subject.id, created);
                              }
                              props.onLibraryChanged();
                            }}
                          />
                        ) : (
                          <button type="button" class="rail-item subtle" onClick={() => setAdding(subject.id)}>
                            <Icon name="plus" size={13} />
                            <span>{t('nav.topic')}</span>
                          </button>
                        )}
                      </li>
                    </ul>
                  )}
                </li>
              );
            })}
          </ul>
        </section>

        <section class="rail-section chats">
          <header>
            <h2>{t('nav.recentChats')}</h2>
          </header>
          {props.conversations.length === 0 && <p class="rail-hint">{t('nav.chatsHint')}</p>}
          <ul class="rail-list">
            {props.conversations.map((c) => (
              <li key={c.id} class="rail-row">
                <button
                  type="button"
                  class="rail-item"
                  title={c.title}
                  aria-current={c.id === props.activeConversationId ? 'true' : undefined}
                  onClick={() => props.onSelectChat(c.id)}
                >
                  <Icon name="chat" size={14} />
                  <span class="ellipsis" dir="auto">{c.title}</span>
                  {props.readyChats?.has(c.id) && (
                    <span class="rail-ready" role="img" aria-label={t('nav.lessonReady')} title={t('nav.lessonReady')} />
                  )}
                </button>
                <button
                  type="button"
                  class="icon-button danger row-action"
                  aria-label={t('nav.deleteChat', { name: c.title })}
                  title={t('nav.deleteChat', { name: c.title })}
                  onClick={(event) => {
                    event.stopPropagation();
                    props.onDeleteChat(c.id);
                  }}
                >
                  <Icon name="trash" size={14} />
                </button>
              </li>
            ))}
          </ul>
        </section>
      </div>

      {props.footer && <div class="rail-foot">{props.footer}</div>}
    </nav>
  );
}
