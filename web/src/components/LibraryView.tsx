import { useEffect, useState } from 'preact/hooks';
import { call, errorText } from '../api';
import { type MessageKey, t, tn } from '../i18n';
import { type LibrarySort, relativeTime, searchQuery, sortExplainers } from '../lib/format';
import type { ExplainerKind, ExplainerSummary, SearchQuery, Subject } from '../types';
import { Icon } from './Icons';
import { type LibraryFilter, subjectColor } from './NavRail';
import { SyllabusModal } from './SyllabusModal';
import { EmptyState, KindBadge, MasteryRing, SubjectPill } from './ui';

const KIND_TABS: [ExplainerKind | null, MessageKey][] = [
  [null, 'library.all'],
  ['lesson', 'nav.lessons'],
  ['quiz', 'nav.quizzes'],
  ['flashcards', 'nav.flashcards'],
  ['explainer', 'library.explainers'],
  ['cheatsheet', 'library.cheatsheets'],
];

const SORTS: [LibrarySort, MessageKey][] = [
  ['recent', 'library.recent'],
  ['mastery', 'library.mastery'],
  ['due', 'library.dueCards'],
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
  const titles: Partial<Record<LibraryFilter['view'], MessageKey>> = {
    lesson: 'nav.lessons',
    quiz: 'nav.quizzes',
    flashcards: 'library.flashcardDecks',
    weak: 'library.weak',
    pinned: 'nav.pinned',
  };
  return t(titles[filter.view] ?? 'library.yours');
}

function Card({ item, showKind, onOpen }: { item: ExplainerSummary; showKind: boolean; onOpen: (id: string) => void }) {
  return (
    <li>
      <button type="button" class="card" onClick={() => onOpen(item.id)}>
        <span class="card-top">
          <SubjectPill name={item.topicName ?? item.subjectName} color={item.subjectColor && subjectColor(item.subjectColor)} />
          {item.pinned && <Icon name="pin" size={14} class="card-pin" />}
          <MasteryRing score={item.masteryScore} />
        </span>
        <span class="card-title" dir="auto">{item.title}</span>
        {item.summary && <span class="card-summary" dir="auto">{item.summary}</span>}
        <span class="card-tags">
          {item.tags.slice(0, 4).map((tag) => (
            <span key={tag} class="tag">
              #{tag}
            </span>
          ))}
        </span>
        <span class="card-foot">
          {showKind && <KindBadge kind={item.kind} />}
          {item.dueCards > 0 && <span class="badge due">{t('nav.cardsDue', { cards: tn('count.card', item.dueCards) })}</span>}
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
  onReview: (scope: { subjectSlug?: string; topicId?: string }) => void;
  /** A prompt seeded from the shelf the learner is standing in front of. */
  onStartLesson: (prompt: string) => void;
  onLibraryChanged?: () => void;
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
  }, [filter.view, filter.subjectId, filter.topicId, kind, props.revision, props.subjects, retry]);

  const subject = props.subjects.find((s) => s.id === filter.subjectId);
  // Weakest: things the student has touched or can be tested on, lowest first.
  const shown = sortExplainers(
    (items ?? []).filter((item) => filter.view !== 'weak' || item.masteryScore < 0.6),
    sort,
  );
  const topic = subject?.topics.find((x) => x.id === filter.topicId);
  const seed =
    filter.view === 'weak'
      ? t('app.quizWeak')
      : topic && subject
        ? t('app.teachTopic', { topic: topic.name, subject: subject.name })
        : subject
          ? t('app.teachSubject', { subject: subject.name })
          : t('app.teachMe');
  const due = shown.reduce((sum, item) => sum + item.dueCards, 0);

  return (
    <section class="library" aria-label={t('nav.library')}>
      <header class="library-head">
        {subject && (
          <nav class="crumbs" aria-label={t('library.breadcrumb')}>
            <button type="button" onClick={() => props.onFilter({ view: 'all' })}>
              {t('nav.library')}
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
              {t('syllabus.title')}
            </button>
            {due > 0 && (
              <button type="button" class="button primary" onClick={() => props.onReview({ subjectSlug: subject?.slug, topicId: filter.topicId })}>
                <Icon name="flashcards" />
                {t('library.review', { cards: tn('count.card', due) })}
              </button>
            )}
          </div>
        </div>
        {syllabusOpen && (
          <SyllabusModal
            onClose={() => setSyllabusOpen(false)}
            onLibraryChanged={props.onLibraryChanged}
          />
        )}
        <div class="filter-bar">
          {!fixedKind && (
            <div class="segmented" role="group" aria-label={t('library.kind')}>
              {KIND_TABS.map(([value, label]) => (
                <button key={label} type="button" aria-pressed={kind === value} onClick={() => setKind(value)}>
                  {t(label)}
                </button>
              ))}
            </div>
          )}
          <div class="segmented sort" role="group" aria-label={t('library.sortBy')}>
            {SORTS.map(([value, label]) => (
              <button key={value} type="button" aria-pressed={sort === value} onClick={() => setSort(value)}>
                {t(label)}
              </button>
            ))}
          </div>
        </div>
      </header>

      {error ? (
        <EmptyState title={t('library.loadFailed')}>
          <p>{error}</p>
          <button type="button" class="button" onClick={() => setRetry((n) => n + 1)}>
            {t('common.tryAgain')}
          </button>
        </EmptyState>
      ) : items === null ? (
        <ul class="card-grid" aria-busy="true">
          {[0, 1, 2, 3, 4, 5].map((n) => (
            <li key={n} class="card skeleton" />
          ))}
        </ul>
      ) : shown.length === 0 ? (
        <EmptyState title={t(filter.view === 'weak' ? 'library.noWeak' : 'library.emptyShelf')}>
          <p>
            {filter.view === 'weak'
              ? t('library.weakHint')
              : filter.view === 'pinned'
                ? t('library.pinnedHint')
                : t('library.emptyHint', { tutor: props.tutorName })}
          </p>
          <button type="button" class="button primary" onClick={() => props.onStartLesson(seed)}>
            {t('library.ask', { tutor: props.tutorName })}
          </button>
        </EmptyState>
      ) : (
        <ul class="card-grid">
          {shown.map((item) => (
            <Card key={item.id} item={item} showKind={!fixedKind && kind === null} onOpen={props.onOpen} />
          ))}
        </ul>
      )}
    </section>
  );
}
