import { useEffect, useState } from 'preact/hooks';
import { call, errorText } from '../api';
import { type MessageKey, t, tn } from '../i18n';
import { coverageKey, useSyllabusCoverage } from '../lib/coverage';
import { isFading, kindLabel, type LibrarySort, percent, relativeTime, searchQuery, sortExplainers } from '../lib/format';
import { downloadBase64 } from '../lib/files';
import type { ExplainerDetail, ExplainerSummary, Misconception, PracticeItem, SearchQuery, Subject } from '../types';
import { Icon } from './Icons';
import { type LibraryFilter, subjectColor } from './NavRail';
import { EmptyState, MasteryRing, notify, SubjectPill } from './ui';

/** What the shelf holds: each option is a library view. */
const KIND_VIEW_OPTIONS: [LibraryFilter['view'], MessageKey][] = [
  ['all', 'library.all'],
  ['lesson', 'nav.lessons'],
  ['quiz', 'nav.quizzes'],
  ['flashcards', 'nav.flashcards'],
  ['weak', 'nav.weak'],
];

const SORTS: [LibrarySort, MessageKey][] = [
  ['recent', 'library.recent'],
  ['mastery', 'library.mastery'],
  ['due', 'library.dueCards'],
  ['fading', 'library.fading'],
];

const KIND_VIEWS = ['lesson', 'quiz', 'flashcards'] as const;

function queryFor(filter: LibraryFilter): SearchQuery {
  const viewKind = KIND_VIEWS.find((k) => k === filter.view);
  return searchQuery({
    subject: filter.subjectId,
    topic: filter.topicId,
    kind: viewKind,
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

/** A topic's (or topicless subject's) first lesson carries its quizzes and decks; position follows the best-sorted member. */
function cluster(items: ExplainerSummary[]): { item: ExplainerSummary; companions: ExplainerSummary[] }[] {
  const shelf = (item: ExplainerSummary) => item.topicId ?? item.subjectId;
  const isCompanion = (item: ExplainerSummary) => item.kind === 'quiz' || item.kind === 'flashcards';
  const leads = new Map<string, ExplainerSummary>();
  for (const item of items) {
    const key = shelf(item);
    if (key && item.kind === 'lesson' && !leads.has(key)) leads.set(key, item);
  }
  const leadOf = (item: ExplainerSummary) => (isCompanion(item) ? (leads.get(shelf(item) ?? '') ?? item) : item);
  const groups = new Map<ExplainerSummary, ExplainerSummary[]>();
  for (const item of items) {
    const lead = leadOf(item);
    const companions = groups.get(lead) ?? [];
    if (lead !== item) companions.push(item);
    groups.set(lead, companions);
  }
  return [...groups].map(([item, companions]) => ({ item, companions }));
}

function Card({
  item,
  companions,
  showTopic,
  showKind,
  pinning,
  onOpen,
  onReview,
  onTogglePin,
  onExportDeck,
  fading,
}: {
  fading: boolean;
  item: ExplainerSummary;
  companions: ExplainerSummary[];
  showTopic: boolean;
  showKind: boolean;
  pinning: boolean;
  onOpen: (id: string) => void;
  onReview: (explainerId: string) => void;
  onTogglePin: (item: ExplainerSummary) => void;
  onExportDeck: (explainerId: string, format: 'apkg' | 'tsv') => void;
}) {
  return (
    <li>
      <article class="card" onClick={() => onOpen(item.id)}>
        <div class="card-top">
          {showTopic && (
            <SubjectPill name={item.topicName ?? item.subjectName} color={item.subjectColor && subjectColor(item.subjectColor)} />
          )}
          <button
            type="button"
            class="icon-button card-pin-btn"
            aria-label={t(item.pinned ? 'stage.unpin' : 'stage.pin')}
            title={t(item.pinned ? 'stage.unpin' : 'stage.pin')}
            aria-pressed={item.pinned}
            disabled={pinning}
            onClick={(e) => {
              e.stopPropagation();
              onTogglePin(item);
            }}
          >
            <Icon name="pin" size={14} class={item.pinned ? 'card-pin' : undefined} />
          </button>
          <MasteryRing score={item.masteryScore} />
        </div>
        <h2 class="card-title" dir="auto">
          <button
            type="button"
            class="card-open"
            onClick={(e) => {
              e.stopPropagation();
              onOpen(item.id);
            }}
          >
            {item.title}
          </button>
        </h2>
        {item.summary && <span class="card-summary" dir="auto">{item.summary}</span>}
        {companions.length > 0 && (
          <ul class="card-companions">
            {companions.map((companion) => {
              const deck = companion.kind === 'flashcards';
              const alone = companions.filter((c) => c.kind === companion.kind).length === 1;
              const verb = t(deck ? 'library.practice' : 'kind.quiz');
              return (
                <li key={companion.id}>
                  <button
                    type="button"
                    class="button small"
                    title={companion.title}
                    aria-label={`${verb}: ${companion.title}`}
                    onClick={(e) => {
                      e.stopPropagation();
                      if (deck && companion.dueCards > 0) onReview(companion.id);
                      else onOpen(companion.id);
                    }}
                  >
                    <Icon name={companion.kind} size={13} />
                    <span dir="auto">{alone ? verb : companion.title}</span>
                  </button>
                  {companion.dueCards > 0 && (
                    <button
                      type="button"
                      class="badge due"
                      onClick={(e) => {
                        e.stopPropagation();
                        onReview(companion.id);
                      }}
                    >
                      {t('nav.cardsDue', { cards: tn('count.card', companion.dueCards) })}
                    </button>
                  )}
                  {deck && (
                    <>
                      <button
                        type="button"
                        class="button ghost small"
                        aria-label={`${t('deck.exportApkg')}: ${companion.title}`}
                        title={t('deck.exportApkg')}
                        onClick={(e) => {
                          e.stopPropagation();
                          onExportDeck(companion.id, 'apkg');
                        }}
                      >
                        .apkg
                      </button>
                      <button
                        type="button"
                        class="button ghost small"
                        aria-label={`${t('deck.exportTsv')}: ${companion.title}`}
                        title={t('deck.exportTsv')}
                        onClick={(e) => {
                          e.stopPropagation();
                          onExportDeck(companion.id, 'tsv');
                        }}
                      >
                        .tsv
                      </button>
                    </>
                  )}
                </li>
              );
            })}
          </ul>
        )}
        <div class="card-foot">
          {item.dueCards > 0 && (
            <button
              type="button"
              class="badge due"
              onClick={(e) => {
                e.stopPropagation();
                onReview(item.id);
              }}
            >
              {t('nav.cardsDue', { cards: tn('count.card', item.dueCards) })}
            </button>
          )}
          {item.kind === 'flashcards' && (
            <>
              <button
                type="button"
                class="button ghost small"
                aria-label={`${t('deck.exportApkg')}: ${item.title}`}
                title={t('deck.exportApkg')}
                onClick={(e) => {
                  e.stopPropagation();
                  onExportDeck(item.id, 'apkg');
                }}
              >
                .apkg
              </button>
              <button
                type="button"
                class="button ghost small"
                aria-label={`${t('deck.exportTsv')}: ${item.title}`}
                title={t('deck.exportTsv')}
                onClick={(e) => {
                  e.stopPropagation();
                  onExportDeck(item.id, 'tsv');
                }}
              >
                .tsv
              </button>
            </>
          )}
          <span class="card-meta">
            {showKind && `${kindLabel(item.kind)} · `}
            {fading && `${t('library.fading')} · `}
            <span class="card-when">
              {item.lastStudiedAt
                ? t('library.studiedWhen', { when: relativeTime(item.lastStudiedAt) })
                : relativeTime(item.updatedAt)}
            </span>
          </span>
        </div>
      </article>
    </li>
  );
}

export function LibraryView(props: {
  filter: LibraryFilter;
  subjects: Subject[];
  revision: number;
  onFilter: (filter: LibraryFilter) => void;
  onOpen: (id: string) => void;
  onReview: (scope: { subjectSlug?: string; topicId?: string; explainerId?: string; trap?: number; exam?: number }) => void;
  /** A prompt seeded from the shelf the learner is standing in front of. */
  onStartLesson: (prompt: string) => void;
  onLibraryChanged?: () => void;
  /** Opens the app's one Syllabus drawer. */
  onSyllabus?: () => void;
  tutorName: string;
}) {
  const { filter } = props;
  const [sort, setSort] = useState<LibrarySort>('recent');
  const [items, setItems] = useState<ExplainerSummary[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [retry, setRetry] = useState(0);
  const [recall, setRecall] = useState<Record<string, number>>({});
  const [missed, setMissed] = useState<ReadonlySet<string>>(new Set());
  const [traps, setTraps] = useState<Misconception[]>([]);
  const [pinningId, setPinningId] = useState<string | null>(null);
  const coverage = useSyllabusCoverage(props.revision);
  const fixedKind = KIND_VIEWS.some((k) => k === filter.view);

  useEffect(() => {
    setSort(filter.view === 'weak' ? 'mastery' : 'recent');
  }, [filter.view, filter.subjectId, filter.topicId]);

  useEffect(() => {
    let stale = false;
    setError(null);
    call<ExplainerSummary[]>('list_explainers', { query: queryFor(filter) }).then(
      (list) => !stale && setItems(list),
      (reason) => !stale && setError(errorText(reason)),
    );
    return () => {
      stale = true;
    };
  }, [filter.view, filter.subjectId, filter.topicId, props.revision, props.subjects, retry]);

  // The pulse is a refinement: a failed read leaves the cards without it.
  useEffect(() => {
    let stale = false;
    call<Record<string, number>>('list_retrievability').then(
      (map) => !stale && setRecall(map),
      () => {},
    );
    call<PracticeItem[]>('list_practice_candidates', { limit: 500 }).then(
      (list) =>
        !stale && Array.isArray(list) && setMissed(new Set(list.filter((x) => x.missed).map((x) => x.explainerId))),
      () => {},
    );
    call<Misconception[]>('list_open_misconceptions').then(
      (list) => !stale && Array.isArray(list) && setTraps(list),
      () => {},
    );
    return () => {
      stale = true;
    };
  }, [props.revision]);

  const subject = props.subjects.find((s) => s.id === filter.subjectId);
  // Weakest: things the student has touched or can be tested on, lowest first.
  const shown = sortExplainers(
    (items ?? []).filter((item) => filter.view !== 'weak' || item.masteryScore < 0.6),
    sort,
    recall,
    missed,
  );
  const topic = subject?.topics.find((x) => x.id === filter.topicId);
  const subjectCoverage =
    subject && coverage ? coverage.subjects.find((c) => coverageKey(c.name) === coverageKey(subject.name)) : undefined;
  const coverTotal = subjectCoverage ? subjectCoverage.units.length : (coverage?.unitCount ?? 0);
  const coverCovered = subjectCoverage ? coverTotal - subjectCoverage.uncovered.length : (coverage?.coveredCount ?? 0);
  const uncoveredUnits = filter.topicId ? [] : (subjectCoverage?.uncovered ?? []);
  const seed =
    filter.view === 'weak'
      ? t('app.quizWeak')
      : topic && subject
        ? t('app.teachTopic', { topic: topic.name, subject: subject.name })
        : subject
          ? t('app.teachSubject', { subject: subject.name })
          : t('app.teachMe');
  const due = shown.reduce((sum, item) => sum + item.dueCards, 0);
  const avgMastery =
    shown.length > 0 ? percent(shown.reduce((sum, item) => sum + item.masteryScore, 0) / shown.length) : 0;
  // The whole shelf counts every open trap; a subject counts those of its lessons.
  const trapCount = subject ? traps.filter((x) => shown.some((item) => item.id === x.explainerId)).length : traps.length;
  const nextTarget =
    shown.length > 0
      ? [...shown].sort(
          (a, b) =>
            Number(a.masteryScore >= 0.7) - Number(b.masteryScore >= 0.7) ||
            a.masteryScore - b.masteryScore ||
            b.dueCards - a.dueCards ||
            (a.lastStudiedAt ?? 0) - (b.lastStudiedAt ?? 0) ||
            b.updatedAt - a.updatedAt,
        )[0]!
      : null;

  const isFadingItem = (item: ExplainerSummary) => isFading(recall[item.id], missed.has(item.id));
  const clusters = filter.view === 'all' ? cluster(shown) : shown.map((item) => ({ item, companions: [] }));
  // Coverage counts a whole subject, so a single topic's shelf leaves it out.
  const showCoverage = shown.length > 0 && !filter.topicId && coverTotal > 0;
  const coverageText = t('syllabus.coverage', { covered: coverCovered, total: coverTotal });

  const togglePin = async (item: ExplainerSummary) => {
    if (pinningId === item.id) return;
    setPinningId(item.id);
    try {
      const updated = await call<ExplainerDetail>('organize_explainer', {
        explainerId: item.id,
        pinned: !item.pinned,
      });
      setItems((prev) =>
        prev ? prev.map((x) => (x.id === item.id ? { ...x, pinned: updated?.pinned ?? !item.pinned } : x)) : prev,
      );
      props.onLibraryChanged?.();
    } catch (reason) {
      notify(errorText(reason), 'bad');
    } finally {
      setPinningId((cur) => (cur === item.id ? null : cur));
    }
  };

  const exportDeck = async (explainerId: string, format: 'apkg' | 'tsv') => {
    try {
      const { filename, mimeType, dataBase64 } = await call<{
        filename: string;
        mimeType: string;
        dataBase64: string;
      }>('export_flashcard_deck', { explainerId, format });
      downloadBase64(filename, dataBase64, mimeType);
      notify(t('stage.exported', { file: filename }));
    } catch (reason) {
      notify(errorText(reason), 'bad');
    }
  };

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
          <div class="library-heading">
            <h1>{titleFor(filter, props.subjects)}</h1>
            {shown.length > 0 && (
              <p class="study-pulse">
                {due > 0 ? (
                  <button
                    type="button"
                    class="pulse-link pulse-due"
                    onClick={() => props.onReview({ subjectSlug: subject?.slug, topicId: filter.topicId })}
                  >
                    {t('library.pulseDue', { n: due })}
                  </button>
                ) : (
                  <span class="pulse-stat">{t('library.pulseDue', { n: due })}</span>
                )}
                <span class="pulse-sep" aria-hidden="true">·</span>
                {filter.view !== 'weak' ? (
                  <button type="button" class="pulse-link pulse-weak" onClick={() => props.onFilter({ view: 'weak', subjectId: filter.subjectId, topicId: filter.topicId })}>
                    {t('library.pulseMastery', { value: avgMastery })}
                  </button>
                ) : (
                  <span class="pulse-stat">{t('library.pulseMastery', { value: avgMastery })}</span>
                )}
                {showCoverage && (
                  <>
                    <span class="pulse-sep" aria-hidden="true">·</span>
                    {props.onSyllabus ? (
                      <button type="button" class="pulse-link pulse-coverage" onClick={props.onSyllabus}>
                        {coverageText}
                      </button>
                    ) : (
                      <span class="pulse-stat pulse-coverage">{coverageText}</span>
                    )}
                  </>
                )}
                {trapCount > 0 && (
                  <>
                    <span class="pulse-sep" aria-hidden="true">·</span>
                    <button
                      type="button"
                      class="pulse-link pulse-traps"
                      onClick={() => props.onReview({ subjectSlug: subject?.slug, topicId: filter.topicId, trap: Date.now() })}
                    >
                      {t('trap.open', { n: trapCount })}
                    </button>
                  </>
                )}
                {nextTarget && (
                  <>
                    <span class="pulse-sep" aria-hidden="true">·</span>
                    <button
                      type="button"
                      class="pulse-link pulse-next"
                      title={nextTarget.title}
                      onClick={() => props.onOpen(nextTarget.id)}
                    >
                      {t('library.pulseNext', { topic: nextTarget.title })}
                    </button>
                  </>
                )}
              </p>
            )}
          </div>
          <div class="panel-actions">
            {props.onSyllabus && !showCoverage && !filter.topicId && (
              <button type="button" class="button ghost" onClick={props.onSyllabus}>
                <Icon name="library" />
                {t('syllabus.title')}
              </button>
            )}
            {shown.length > 0 && (
              <button
                type="button"
                class="button"
                onClick={() => props.onReview({ subjectSlug: subject?.slug, topicId: filter.topicId, exam: Date.now() })}
              >
                <Icon name="check" />
                {t('library.exam')}
              </button>
            )}
          </div>
        </div>
        <div class="filter-bar">
          <select
            aria-label={t('library.kind')}
            value={filter.view}
            onChange={(e) =>
              props.onFilter({
                view: e.currentTarget.value as LibraryFilter['view'],
                subjectId: filter.subjectId,
                topicId: filter.topicId,
              })
            }
          >
            {KIND_VIEW_OPTIONS.map(([view, label]) => (
              <option key={view} value={view}>
                {t(label)}
              </option>
            ))}
            {filter.view === 'pinned' && <option value="pinned">{t('nav.pinned')}</option>}
          </select>
          <select aria-label={t('library.sortBy')} value={sort} onChange={(e) => setSort(e.currentTarget.value as LibrarySort)}>
            {SORTS.map(([value, label]) => (
              <option key={value} value={value}>
                {t(label)}
              </option>
            ))}
          </select>
        </div>
      </header>

      {uncoveredUnits.length > 0 && subject && (
        <details key={subject.id} class="unit-launch">
          <summary>
            <Icon name="chevron" size={12} />
            {t('library.nextUnits', { n: uncoveredUnits.length })}
          </summary>
          <ul aria-label={t('syllabus.title')}>
            {uncoveredUnits.map((unit) => (
              <li key={unit}>
                <button
                  type="button"
                  class="button ghost small"
                  onClick={() => props.onStartLesson(t('app.teachTopic', { topic: unit, subject: subject.name }))}
                >
                  {unit}
                </button>
              </li>
            ))}
          </ul>
        </details>
      )}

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
          {clusters.map(({ item, companions }) => (
            <Card
              key={item.id}
              item={item}
              companions={companions}
              showTopic={!filter.topicId}
              showKind={!fixedKind}
              pinning={pinningId === item.id}
              fading={[item, ...companions].some(isFadingItem)}
              onOpen={props.onOpen}
              onReview={(explainerId) => props.onReview({ explainerId })}
              onTogglePin={(it) => void togglePin(it)}
              onExportDeck={(id, fmt) => void exportDeck(id, fmt)}
            />
          ))}
        </ul>
      )}
    </section>
  );
}
