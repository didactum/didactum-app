import { useEffect, useRef, useState } from 'preact/hooks';
import { call, errorText } from '../api';
import { aiStatus, plural } from '../lib/format';
import type { Conversation, KioskStatus, OmlxStatus, Subject } from '../types';
import { BrandMark, Icon, type IconName } from './Icons';
import { ConfirmButton, notify } from './ui';

export type SmartView = 'all' | 'due' | 'lesson' | 'quiz' | 'flashcards' | 'weak' | 'pinned' | 'graph';

export interface LibraryFilter {
  view: SmartView;
  subjectId?: string;
  topicId?: string;
}

const VIEWS: [SmartView, string, IconName][] = [
  ['all', 'All Library', 'library'],
  ['due', 'Due Today', 'due'],
  ['lesson', 'Lessons', 'lesson'],
  ['quiz', 'Quizzes', 'quiz'],
  ['flashcards', 'Flashcards', 'flashcards'],
  ['weak', 'Weakest Concepts', 'weak'],
  ['pinned', 'Pinned', 'pin'],
  ['graph', 'Concept Graph', 'graph'],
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
        if (!name.trim()) return props.onDone();
        try {
          await props.onAdd(name.trim());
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
  collapsed: boolean;
  filter: LibraryFilter;
  libraryActive: boolean;
  dueCount: number;
  subjects: Subject[];
  conversations: Conversation[];
  activeConversationId: string | null;
  status: OmlxStatus | null;
  /** The loaded model's family (`Qwen4`), or `Tutor`. */
  tutorName: string;
  kiosk: KioskStatus | null;
  onFilter: (filter: LibraryFilter) => void;
  onSearch: () => void;
  onNewChat: () => void;
  onSelectChat: (id: string) => void;
  onDeleteChat: (id: string) => void;
  onOpenSettings: () => void;
  onOpenProfile: () => void;
  onToggleKiosk: () => void;
  /** Absent when sharing is not allowed (exam Kiosk Mode). */
  onShareApp?: () => void;
  onLibraryChanged: () => void;
}

export function NavRail(props: NavRailProps) {
  const [open, setOpen] = useState<Record<string, boolean>>({});
  const [adding, setAdding] = useState<string | null>(null);
  const ai = aiStatus(props.status);
  const { filter } = props;
  const selected = (view: SmartView) => props.libraryActive && filter.view === view && !filter.subjectId;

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
    <nav class="rail" aria-label="Library">
      <div class="rail-head">
        <div class="brand">
          <BrandMark />
          <span class="wordmark">Didactum</span>
        </div>
        <button type="button" class="rail-search" onClick={props.onSearch} title="Quick Search (⌘K)">
          <Icon name="search" />
          <span>Quick Search</span>
          <kbd>⌘K</kbd>
        </button>
        <button type="button" class="button primary rail-new" onClick={props.onNewChat} title="New Chat (⌘N)">
          <Icon name="plus" />
          <span>New Chat</span>
        </button>
      </div>

      <div class="rail-scroll">
        <ul class="rail-list">
          {VIEWS.map(([view, label, icon]) => (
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
                  <span class="count hot" aria-label={plural(props.dueCount, 'card') + ' due'}>
                    {props.dueCount}
                  </span>
                )}
              </button>
            </li>
          ))}
        </ul>

        <section class="rail-section">
          <header>
            <h2>Subjects</h2>
            <button type="button" class="icon-button" aria-label="Add subject" title="Add subject" onClick={() => setAdding('')}>
              <Icon name="plus" size={14} />
            </button>
          </header>
          {adding === '' && (
            <InlineAdd
              label="New subject name"
              onDone={() => setAdding(null)}
              onAdd={async (name) => {
                const color = SWATCHES[props.subjects.length % SWATCHES.length];
                await call('upsert_subject', { name, color });
                props.onLibraryChanged();
              }}
            />
          )}
          {props.subjects.length === 0 && adding === null && (
            <p class="rail-hint">{props.tutorName} files new lessons into subjects as it creates them.</p>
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
                      aria-label={`${expanded ? 'Collapse' : 'Expand'} ${subject.name}`}
                      onClick={() => setOpen({ ...open, [subject.id]: !expanded })}
                    >
                      <Icon name={expanded ? 'down' : 'chevron'} size={13} />
                    </button>
                    <button
                      type="button"
                      class="rail-item"
                      aria-current={props.libraryActive && filter.subjectId === subject.id && !filter.topicId ? 'page' : undefined}
                      onClick={() => {
                        setOpen({ ...open, [subject.id]: true });
                        props.onFilter({ view: 'all', subjectId: subject.id });
                      }}
                    >
                      <span class="dot" style={{ background: subjectColor(subject.color) }} />
                      <span class="ellipsis">{subject.name}</span>
                      <span class="count">{subject.explainerCount}</span>
                    </button>
                    <ConfirmButton
                      class="row-action"
                      label={`Delete subject ${subject.name} (explainers are kept)`}
                      confirmLabel={`Confirm: delete ${subject.name}`}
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
                            aria-current={props.libraryActive && filter.topicId === topic.id ? 'page' : undefined}
                            onClick={() => props.onFilter({ view: 'all', subjectId: subject.id, topicId: topic.id })}
                          >
                            <span class="ellipsis">{topic.name}</span>
                            <span class="mastery-pill" title={`${plural(topic.explainerCount, 'item')}, mastery`}>
                              {Math.round(topic.masteryPct)}%
                            </span>
                          </button>
                          <ConfirmButton
                            class="row-action"
                            label={`Delete topic ${topic.name} (explainers are kept)`}
                            confirmLabel={`Confirm: delete ${topic.name}`}
                            onConfirm={() => void remove('delete_topic', topic.id)}
                          />
                        </li>
                      ))}
                      <li>
                        {adding === subject.id ? (
                          <InlineAdd
                            label="New topic name"
                            onDone={() => setAdding(null)}
                            onAdd={async (name) => {
                              await call('upsert_topic', { subjectId: subject.id, name });
                              props.onLibraryChanged();
                            }}
                          />
                        ) : (
                          <button type="button" class="rail-item subtle" onClick={() => setAdding(subject.id)}>
                            <Icon name="plus" size={13} />
                            <span>Topic</span>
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
            <h2>Recent Study Chats</h2>
          </header>
          {props.conversations.length === 0 && <p class="rail-hint">Your study chats will be listed here.</p>}
          <ul class="rail-list">
            {props.conversations.map((c) => (
              <li key={c.id} class="rail-row">
                <button
                  type="button"
                  class="rail-item"
                  aria-current={c.id === props.activeConversationId ? 'true' : undefined}
                  onClick={() => props.onSelectChat(c.id)}
                >
                  <Icon name="chat" size={14} />
                  <span class="ellipsis">{c.title}</span>
                </button>
                <ConfirmButton
                  class="row-action"
                  label={`Delete chat ${c.title}`}
                  confirmLabel={`Confirm: delete ${c.title}`}
                  onConfirm={() => props.onDeleteChat(c.id)}
                />
              </li>
            ))}
          </ul>
        </section>
      </div>

      <ul class="rail-list rail-foot">
        <li>
          <button type="button" class="rail-item" title="My Profile: the brackets your tutor reads" onClick={props.onOpenProfile}>
            <Icon name="user" />
            <span>My Profile</span>
          </button>
        </li>
        {props.onShareApp && (
          <li>
            <button type="button" class="rail-item" title="Send Didactum to a nearby Mac with AirDrop" onClick={props.onShareApp}>
              <Icon name="airdrop" />
              <span>Share Didactum (AirDrop)</span>
            </button>
          </li>
        )}
        {props.kiosk && !props.kiosk.active && (
          <li>
            <button type="button" class="rail-item" title="Kiosk Mode (⌘⇧L)" onClick={props.onToggleKiosk}>
              <Icon name="lock" />
              <span>Kiosk Mode</span>
              <kbd>⌘⇧L</kbd>
            </button>
          </li>
        )}
      </ul>

      {props.kiosk?.active ? (
        <div class={`ai-pill static ai-${ai.state}`} role="status" title={ai.label}>
          <span class="ai-light" />
          <span class="ellipsis">{ai.label}</span>
        </div>
      ) : (
        <button type="button" class={`ai-pill ai-${ai.state}`} onClick={props.onOpenSettings} title={`${ai.label}. Local AI settings`}>
          <span class="ai-light" />
          <span class="ellipsis">{ai.label}</span>
          <Icon name="cpu" />
        </button>
      )}
    </nav>
  );
}
