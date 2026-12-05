import { useEffect, useState } from 'preact/hooks';
import { call, errorText } from '../api';
import { type LibrarySort, plural, relativeTime, searchQuery, sortExplainers } from '../lib/format';
import type { ExplainerKind, ExplainerSummary, SearchQuery, Subject } from '../types';
import { Icon } from './Icons';
import { type LibraryFilter, subjectColor } from './NavRail';
import { SyllabusModal } from './SyllabusModal';
import { EmptyState, KindBadge, MasteryRing, SubjectPill } from './ui';

const KIND_TABS: [ExplainerKind | null, string][] = [
  [null, 'All'],
  ['lesson', 'Lessons'],
  ['quiz', 'Quizzes'],
  ['flashcards', 'Flashcards'],
  ['explainer', 'Explainers'],
  ['cheatsheet', 'Cheatsheets'],
];

const SORTS: [LibrarySort, string][] = [
  ['recent', 'Recent'],
  ['mastery', 'Mastery'],
  ['due', 'Due Cards'],
];

const KIND_VIEWS = ['lesson', 'quiz', 'flashcards'] as const;

function queryFor(filter: LibraryFilter, kind: ExplainerKind | null): SearchQuery {
  const viewKind = KIND_VIEWS.find((k) => k === filter.view);
  return searchQuery({
    subject: filter.subjectId,
    topic: filter.topicId,
    kind: viewKind ?? kind ?? undefined,
    pinnedOnly: filter.view === 'pinned',
    limit: 500,
  });
}

function titleFor(filter: LibraryFilter, subjects: Subject[]): string {
  const subject = subjects.find((s) => s.id === filter.subjectId);
  if (subject) return subject.topics.find((t) => t.id === filter.topicId)?.name ?? subject.name;
  const titles: Partial<Record<LibraryFilter['view'], string>> = {
    lesson: 'Lessons',
    quiz: 'Quizzes',
    flashcards: 'Flashcard decks',
    weak: 'Weakest concepts',
    pinned: 'Pinned',
  };
  return titles[filter.view] ?? 'Your library';
}

function Card({ item, onOpen }: { item: ExplainerSummary; onOpen: (id: string) => void }) {
  return (
    <li>
      <button type="button" class="card" onClick={() => onOpen(item.id)}>
        <span class="card-top">
          <SubjectPill name={item.topicName ?? item.subjectName} color={item.subjectColor && subjectColor(item.subjectColor)} />
          {item.pinned && <Icon name="pin" size={14} class="card-pin" />}
          <MasteryRing score={item.masteryScore} />
        </span>
        <span class="card-title">{item.title}</span>
        {item.summary && <span class="card-summary">{item.summary}</span>}
        <span class="card-tags">
          {item.tags.slice(0, 4).map((tag) => (
            <span key={tag} class="tag">
              #{tag}
            </span>
          ))}
        </span>
        <span class="card-foot">
          <KindBadge kind={item.kind} />
          {item.dueCards > 0 && <span class="badge due">{plural(item.dueCards, 'card')} due</span>}
          <span class="card-when">{relativeTime(item.updatedAt)}</span>
        </span>
      </button>
    </li>
  );
}

export function LibraryView(props: {
  filter: LibraryFilter;
  subjects: Subject[];
  revision: number;
  onFilter: (filter: LibraryFilter) => void;
  onOpen: (id: string) => void;
  onReview: (subjectSlug?: string) => void;
  onStartLesson: () => void;
  tutorName: string;
}) {
  const { filter } = props;
  const [kind, setKind] = useState<ExplainerKind | null>(null);
  const [sort, setSort] = useState<LibrarySort>('recent');
  const [items, setItems] = useState<ExplainerSummary[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [retry, setRetry] = useState(0);
  const [syllabusOpen, setSyllabusOpen] = useState(false);
  const fixedKind = KIND_VIEWS.some((k) => k === filter.view);

  useEffect(() => {
    setKind(null);
    setSort(filter.view === 'weak' ? 'mastery' : 'recent');
  }, [filter.view, filter.subjectId, filter.topicId]);

  useEffect(() => {
    let stale = false;
    setError(null);
    call<ExplainerSummary[]>('list_explainers', { query: queryFor(filter, kind) }).then(
      (list) => !stale && setItems(list),
      (reason) => !stale && setError(errorText(reason)),
    );
    return () => {
      stale = true;
    };
  }, [filter.view, filter.subjectId, filter.topicId, kind, props.revision, retry]);

  const subject = props.subjects.find((s) => s.id === filter.subjectId);
  // Weakest: things the student has touched or can be tested on, lowest first.
  const shown = sortExplainers(
    (items ?? []).filter((item) => filter.view !== 'weak' || item.masteryScore < 0.6),
    sort,
  );
  const due = shown.reduce((sum, item) => sum + item.dueCards, 0);

  return (
    <section class="library" aria-label="Library">
      <header class="library-head">
        {subject && (
          <nav class="crumbs" aria-label="Breadcrumb">
            <button type="button" onClick={() => props.onFilter({ view: 'all' })}>
              Library
            </button>
            <Icon name="chevron" size={12} />
            {filter.topicId && (
              <>
                <button type="button" onClick={() => props.onFilter({ view: 'all', subjectId: subject.id })}>
                  {subject.name}
                </button>
                <Icon name="chevron" size={12} />
              </>
            )}
          </nav>
        )}
        <div class="library-title">
          <h1>{titleFor(filter, props.subjects)}</h1>
          <div class="panel-actions">
            <button type="button" class="button ghost" onClick={() => setSyllabusOpen(true)}>
              <Icon name="library" />
              Syllabus
            </button>
            {due > 0 && (
              <button type="button" class="button primary" onClick={() => props.onReview(subject?.slug)}>
                <Icon name="flashcards" />
                Review {plural(due, 'card')}
              </button>
            )}
          </div>
        </div>
        {syllabusOpen && <SyllabusModal tutorName={props.tutorName} onClose={() => setSyllabusOpen(false)} />}
        <div class="filter-bar">
          {!fixedKind && (
            <div class="segmented" role="group" aria-label="Kind">
              {KIND_TABS.map(([value, label]) => (
                <button key={label} type="button" aria-pressed={kind === value} onClick={() => setKind(value)}>
                  {label}
                </button>
              ))}
            </div>
          )}
          <div class="segmented sort" role="group" aria-label="Sort by">
            {SORTS.map(([value, label]) => (
              <button key={value} type="button" aria-pressed={sort === value} onClick={() => setSort(value)}>
                {label}
              </button>
            ))}
          </div>
        </div>
      </header>

      {error ? (
        <EmptyState title="The library would not load">
          <p>{error}</p>
          <button type="button" class="button" onClick={() => setRetry((n) => n + 1)}>
            Try again
          </button>
        </EmptyState>
      ) : items === null ? (
        <ul class="card-grid" aria-busy="true">
          {[0, 1, 2, 3, 4, 5].map((n) => (
            <li key={n} class="card skeleton" />
          ))}
        </ul>
      ) : shown.length === 0 ? (
        <EmptyState title={filter.view === 'weak' ? 'No weak spots right now' : 'Nothing on this shelf yet'}>
          <p>
            {filter.view === 'weak'
              ? 'Concepts below 60% mastery gather here after quizzes and reviews.'
              : filter.view === 'pinned'
                ? 'Pin an explainer from its header to keep it close.'
                : `Ask ${props.tutorName} to teach you something, or attach your slides, and the lesson will be filed here.`}
          </p>
          <button type="button" class="button primary" onClick={props.onStartLesson}>
            Ask {props.tutorName}
          </button>
        </EmptyState>
      ) : (
        <ul class="card-grid">
          {shown.map((item) => (
            <Card key={item.id} item={item} onOpen={props.onOpen} />
          ))}
        </ul>
      )}
    </section>
  );
}
