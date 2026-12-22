import { useEffect, useState } from 'preact/hooks';
import { call, errorText } from '../api';
import { type MessageKey, t, tn } from '../i18n';
import { coverageKey, useSyllabusCoverage } from '../lib/coverage';
import { downloadBase64, downloadText } from '../lib/files';
import {
  examCountdownText,
  isFading,
  kindLabel,
  type LibrarySort,
  percent,
  relativeTime,
  searchQuery,
  sortExplainers,
} from '../lib/format';
import type {
  AttachmentRecord,
  DeletedItem,
  ExplainerDetail,
  ExplainerSummary,
  Misconception,
  PracticeItem,
  PreExamSprintItem,
  SearchQuery,
  StudyDigest,
  StudySessionKind,
  Subject,
} from '../types';
import { Icon } from './Icons';
import { type LibraryFilter, subjectColor } from './NavRail';
import type { ReviewScope } from './ReviewDeck';
import { EmptyState, IconButton, MasteryRing, notify, SubjectPill } from './ui';

/** Render compact inline TeX (`$\theta \approx 137.5^\circ$`) cleanly on library cards. */
function formatCardMath(raw: string): string {
  if (!raw.includes('$') && !raw.includes('\\')) return raw;
  const sub: Record<string, string> = { '0': '₀', '1': '₁', '2': '₂', '3': '₃', '4': '₄', '5': '₅', '6': '₆', '7': '₇', '8': '₈', '9': '₉', n: 'ₙ', i: 'ᵢ', x: 'ₓ' };
  const sup: Record<string, string> = { '0': '⁰', '1': '¹', '2': '²', '3': '³', '4': '⁴', '5': '⁵', '6': '⁶', '7': '⁷', '8': '⁸', '9': '⁹', '-': '⁻', '+': '⁺', n: 'ⁿ' };
  return raw
    .replace(/\$\$([\s\S]*?)\$\$/g, '$1')
    .replace(/(?<!\d)\$([^\s$](?:[^$]*[^\s$])?)\$(?!\d)/g, '$1')
    .replace(/\$(?=[A-Za-z\\])/g, '')
    .replace(/\\frac\{([^{}]+)\}\{([^{}]+)\}/g, '($1)/($2)')
    .replace(/\\sqrt\{([a-zA-Z0-9])\}/g, '√$1')
    .replace(/\\sqrt\{([^{}]+)\}/g, '√($1)')
    .replace(/\^\{\\circ\}|\^\\circ/g, '°')
    .replace(/\\theta(?![a-zA-Z])/g, 'θ')
    .replace(/\\varphi(?![a-zA-Z])|\\phi(?![a-zA-Z])/g, 'φ')
    .replace(/\\pi(?![a-zA-Z])/g, 'π')
    .replace(/\\omega(?![a-zA-Z])/g, 'ω')
    .replace(/\\lambda(?![a-zA-Z])/g, 'λ')
    .replace(/\\Delta(?![a-zA-Z])/g, 'Δ')
    .replace(/\\Sigma(?![a-zA-Z])/g, 'Σ')
    .replace(/\\alpha(?![a-zA-Z])/g, 'α')
    .replace(/\\beta(?![a-zA-Z])/g, 'β')
    .replace(/\\gamma(?![a-zA-Z])/g, 'γ')
    .replace(/\\approx(?![a-zA-Z])/g, '≈')
    .replace(/\\neq(?![a-zA-Z])|\\ne(?![a-zA-Z])/g, '≠')
    .replace(/\\leq(?![a-zA-Z])|\\le(?![a-zA-Z])/g, '≤')
    .replace(/\\geq(?![a-zA-Z])|\\ge(?![a-zA-Z])/g, '≥')
    .replace(/\\times(?![a-zA-Z])/g, '×')
    .replace(/\\cdot(?![a-zA-Z])/g, '·')
    .replace(/\\pm(?![a-zA-Z])/g, '±')
    .replace(/\\infty(?![a-zA-Z])/g, '∞')
    .replace(/\\to(?![a-zA-Z])|\\rightarrow(?![a-zA-Z])/g, '→')
    .replace(/\\int(?![a-zA-Z])/g, '∫')
    .replace(/\\,|\\;|\\:|\\!/g, ' ')
    .replace(/\\left|\\right/g, '')
    .replace(/_\{([^{}]+)\}/g, (_, g: string) => [...g].map((c) => sub[c] ?? c).join(''))
    .replace(/_([0-9nix])/g, (_, c: string) => sub[c] ?? c)
    .replace(/\^\{([^{}]+)\}/g, (_, g: string) => [...g].map((c) => sup[c] ?? c).join(''))
    .replace(/\^([0-9n+-])/g, (_, c: string) => sup[c] ?? c)
    .replace(/\s{2,}/g, ' ')
    .trim();
}

/** What the shelf holds: each option is a library view. */
const KIND_VIEW_OPTIONS: [LibraryFilter['view'], MessageKey][] = [
  ['all', 'library.all'],
  ['lesson', 'nav.lessons'],
  ['board', 'library.boards'],
  ['notebook', 'library.notebooks'],
  ['slideshow', 'library.slideshows'],
  ['quiz', 'nav.quizzes'],
  ['test', 'library.tests'],
  ['flashcards', 'nav.flashcards'],
  ['cheatsheet', 'library.cheatsheets'],
  ['sources', 'library.sources'],
  ['weak', 'nav.weak'],
  ['trash', 'library.recentlyDeleted'],
];

const SORTS: [LibrarySort, MessageKey][] = [
  ['recent', 'library.recent'],
  ['mastery', 'library.mastery'],
  ['due', 'library.dueCards'],
  ['fading', 'library.fading'],
];

const KIND_VIEWS = ['lesson', 'board', 'notebook', 'slideshow', 'quiz', 'test', 'flashcards', 'cheatsheet'] as const;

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
    board: 'library.boards',
    notebook: 'library.notebooks',
    slideshow: 'library.slideshows',
    quiz: 'nav.quizzes',
    test: 'library.tests',
    flashcards: 'library.flashcardDecks',
    cheatsheet: 'library.cheatsheets',
    sources: 'library.sources',
    weak: 'library.weak',
    pinned: 'nav.pinned',
    trash: 'library.recentlyDeleted',
  };
  return t(titles[filter.view] ?? 'library.yours');
}

/** A topic's (or topicless subject's) first lesson, board, slideshow or notebook carries its quizzes, tests and decks; position follows the best-sorted member. */
function cluster(items: ExplainerSummary[]): { item: ExplainerSummary; companions: ExplainerSummary[] }[] {
  const shelf = (item: ExplainerSummary) => item.topicId ?? item.subjectId;
  const isCompanion = (item: ExplainerSummary) =>
    item.kind === 'quiz' || item.kind === 'test' || item.kind === 'flashcards';
  const isLead = (item: ExplainerSummary) =>
    item.kind === 'lesson' || item.kind === 'board' || item.kind === 'slideshow' || item.kind === 'notebook';
  const leads = new Map<string, ExplainerSummary>();
  for (const item of items) {
    const key = shelf(item);
    if (key && isLead(item) && !leads.has(key)) leads.set(key, item);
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
        {item.summary && <span class="card-summary" dir="auto">{formatCardMath(item.summary)}</span>}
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

function sourceDisplayName(att: AttachmentRecord): string {
  const name = att.filename;
  if (att.sourceApp) {
    const prefix = `${att.sourceApp} - `;
    const stripped = name.startsWith(prefix) ? name.slice(prefix.length) : name;
    return stripped.replace(/\.txt$/i, '') || name;
  }
  return name;
}

function sourceExcerpt(att: AttachmentRecord): string {
  const raw = att.extractedText?.trim();
  if (!raw) return '';
  const body = raw.split('\n\n[Truncated:')[0]!.replace(/\s+/g, ' ').trim();
  return body.length > 140 ? `${body.slice(0, 139).trimEnd()}…` : body;
}

function SourceCard({ att, onOpen }: { att: AttachmentRecord; onOpen?: (attachmentId: string) => void }) {
  const title = sourceDisplayName(att);
  const excerpt = sourceExcerpt(att);
  return (
    <li>
      <article class="card source-card" onClick={() => onOpen?.(att.id)}>
        <div class="card-top">
          {att.sourceApp && <span class="source-app-pill">{att.sourceApp}</span>}
          <Icon name="file" size={14} class="source-card-icon" />
        </div>
        <h2 class="card-title" dir="auto">
          <button
            type="button"
            class="card-open"
            onClick={(e) => {
              e.stopPropagation();
              onOpen?.(att.id);
            }}
          >
            {title}
          </button>
        </h2>
        {excerpt && <span class="card-summary" dir="auto">{excerpt}</span>}
        <div class="card-foot">
          <span class="card-meta">
            {att.pageCount ? `${tn('count.page', att.pageCount)} · ` : ''}
            <span class="card-when">{relativeTime(att.createdAt)}</span>
          </span>
        </div>
      </article>
    </li>
  );
}

const tzOffsetSecs = () => -new Date().getTimezoneOffset() * 60;

const sessionKindLabel = (kind: StudySessionKind): string => t(`digest.kind.${kind}` as MessageKey);

export function WeeklyDigestDrawer(props: {
  id?: string;
  digest: StudyDigest;
  profileId?: string;
  learnerName?: string;
  onOpenExplainer?: (id: string) => void;
  onClose: () => void;
}) {
  const { digest } = props;
  const [exporting, setExporting] = useState(false);
  const maxDay = Math.max(1, ...digest.days.map((d) => d.sessionsCompleted));

  const handleExport = async () => {
    if (exporting) return;
    setExporting(true);
    try {
      const { filename, html } = await call<{ filename: string; html: string }>('export_study_digest_html', {
        ...(props.profileId ? { profileId: props.profileId } : {}),
        tzOffsetSecs: tzOffsetSecs(),
      });
      downloadText(filename, html);
      notify(t('digest.exported', { file: filename }));
    } catch (reason) {
      notify(errorText(reason), 'bad');
    } finally {
      setExporting(false);
    }
  };

  return (
    <section id={props.id} class="digest-drawer" aria-label={t('digest.title')}>
      <header class="digest-head">
        <div>
          <h2>{props.learnerName ? t('digest.titleFor', { name: props.learnerName }) : t('digest.title')}</h2>
          <p class="digest-note">{t('digest.privacyNote')}</p>
        </div>
        <div class="digest-actions">
          <button
            type="button"
            class="button small digest-export"
            disabled={exporting}
            onClick={() => void handleExport()}
          >
            <Icon name="download" size={14} />
            <span>{t('digest.export')}</span>
          </button>
          <IconButton icon="close" label={t('common.close')} onClick={props.onClose} />
        </div>
      </header>

      <div class="digest-rhythm" aria-label={t('digest.rhythm')}>
        {digest.days.map((day) => {
          const pct = day.sessionsCompleted > 0 ? Math.max(24, Math.round((day.sessionsCompleted / maxDay) * 100)) : 8;
          return (
            <div
              key={day.date}
              class={`digest-day ${day.sessionsCompleted > 0 ? 'is-active' : ''}`}
              title={`${day.date}: ${day.sessionsCompleted}`}
            >
              <span class="digest-day-track" aria-hidden="true">
                <span class="digest-day-fill" style={{ height: `${pct}%` }} />
              </span>
              <span class="digest-day-count">{day.sessionsCompleted}</span>
              <span class="digest-day-date">{day.date.slice(5)}</span>
            </div>
          );
        })}
      </div>

      <table class="digest-table">
        <thead>
          <tr>
            <th>{t('digest.metric')}</th>
            <th class="num">{t('digest.week')}</th>
            <th class="num">{t('digest.month')}</th>
          </tr>
        </thead>
        <tbody>
          <tr>
            <td>{t('digest.sessions')}</td>
            <td class="num"><strong>{digest.week.sessionsCompleted}</strong></td>
            <td class="num">{digest.month.sessionsCompleted}</td>
          </tr>
          <tr>
            <td>{t('digest.activeDays')}</td>
            <td class="num"><strong>{digest.week.activeDays} / 7</strong></td>
            <td class="num">{digest.month.activeDays} / 30</td>
          </tr>
          <tr>
            <td>{t('digest.cards')}</td>
            <td class="num"><strong>{digest.week.cardsReviewed}</strong></td>
            <td class="num">{digest.month.cardsReviewed}</td>
          </tr>
          <tr>
            <td>{t('digest.quizzes')}</td>
            <td class="num"><strong>{digest.week.quizzesPassed}</strong></td>
            <td class="num">{digest.month.quizzesPassed}</td>
          </tr>
          <tr>
            <td>{t('digest.cleared')}</td>
            <td class="num"><strong>{digest.week.misconceptionsCleared}</strong></td>
            <td class="num">{digest.month.misconceptionsCleared}</td>
          </tr>
        </tbody>
      </table>

      {digest.subjects.length > 0 && (
        <div class="digest-section">
          <h3>{t('digest.subjects')}</h3>
          <ul class="digest-list">
            {digest.subjects.map((sub) => (
              <li key={sub.subjectId || sub.subjectName} class="digest-row">
                <span class="subject-pill">
                  <span class="dot" style={{ background: subjectColor(sub.subjectColor) }} />
                  <span>{sub.subjectName}</span>
                </span>
                <span class="digest-meta">
                  {tn('count.lesson', sub.lessonCount)} · {percent(sub.averageMastery)}%
                </span>
              </li>
            ))}
          </ul>
        </div>
      )}

      {digest.repairedMisconceptions.length > 0 && (
        <div class="digest-section">
          <h3>{t('digest.repaired')}</h3>
          <ul class="digest-list">
            {digest.repairedMisconceptions.map((item) => (
              <li key={item.id} class="digest-misconception">
                <div class="digest-row">
                  <strong>{item.concept}</strong>
                  <span class="digest-meta">{relativeTime(item.resolvedAt)}</span>
                </div>
                <p>{item.correction}</p>
                {props.onOpenExplainer ? (
                  <button type="button" class="link digest-source" onClick={() => props.onOpenExplainer!(item.explainerId)}>
                    {item.explainerTitle}
                  </button>
                ) : (
                  <span class="digest-meta">{item.explainerTitle}</span>
                )}
              </li>
            ))}
          </ul>
        </div>
      )}

      {digest.recentSessions.length > 0 ? (
        <div class="digest-section">
          <h3>{t('digest.recent')}</h3>
          <ul class="digest-list">
            {digest.recentSessions.slice(0, 6).map((s) => (
              <li key={s.id} class="digest-row">
                <span class="digest-session-title">
                  <span class="badge">{sessionKindLabel(s.kind)}</span>
                  <span class="ellipsis" dir="auto">{s.title}</span>
                </span>
                <span class="digest-meta">
                  {s.cardsReviewed > 0 ? `${tn('count.card', s.cardsReviewed)} · ` : ''}
                  {s.score !== null ? `${percent(s.score)}% · ` : ''}
                  {relativeTime(s.createdAt)}
                </span>
              </li>
            ))}
          </ul>
        </div>
      ) : (
        digest.subjects.length === 0 && digest.repairedMisconceptions.length === 0 && (
          <p class="digest-note">{t('digest.empty')}</p>
        )
      )}
    </section>
  );
}

function daysRemaining(expiresAt: number): number {
  const now = Math.floor(Date.now() / 1000);
  return Math.max(0, Math.ceil((expiresAt - now) / 86_400));
}

function DeletedCard({
  item,
  busy,
  onRestore,
  onPurge,
}: {
  item: DeletedItem;
  busy: boolean;
  onRestore: (item: DeletedItem) => void;
  onPurge: (item: DeletedItem) => void;
}) {
  const days = daysRemaining(item.expiresAt);
  const countText =
    item.itemType === 'explainer'
      ? item.itemCount > 0
        ? tn('count.card', item.itemCount)
        : null
      : tn('trash.messageCount', item.itemCount);
  const kindText = item.kind ? kindLabel(item.kind) : t('trash.chat');
  const meta = [kindText, countText, relativeTime(item.deletedAt)].filter(Boolean).join(' · ');

  return (
    <li>
      <article class="card deleted-card">
        <div class="card-top">
          {item.itemType === 'explainer' ? (
            <SubjectPill
              name={item.topicName ?? item.subjectName}
              color={item.subjectColor && subjectColor(item.subjectColor)}
            />
          ) : (
            <span class="subject-pill">
              <Icon name="chat" size={12} />
              {t('trash.chat')}
            </span>
          )}
          <span class="deleted-days">{tn('trash.daysLeft', days)}</span>
        </div>
        <h2 class="card-title" dir="auto">{item.title}</h2>
        {item.summary && <span class="card-summary" dir="auto">{formatCardMath(item.summary)}</span>}
        <div class="card-foot">
          <span class="card-meta">{meta}</span>
        </div>
        <div class="deleted-card-actions">
          <button type="button" class="button primary small" disabled={busy} onClick={() => onRestore(item)}>
            {t('trash.restore')}
          </button>
          <button type="button" class="button ghost small danger" disabled={busy} onClick={() => onPurge(item)}>
            {t('trash.deleteForever')}
          </button>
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
  onOpenSource?: (attachmentId: string) => void;
  onReview: (scope: ReviewScope) => void;
  /** A prompt seeded from the shelf the learner is standing in front of. */
  onStartLesson: (prompt: string) => void;
  onLibraryChanged?: () => void;
  onConversationsChanged?: () => void;
  /** Opens the app's one Syllabus drawer. */
  onSyllabus?: () => void;
  tutorName: string;
}) {
  const { filter } = props;
  const [sort, setSort] = useState<LibrarySort>('recent');
  const [items, setItems] = useState<ExplainerSummary[] | null>(null);
  const [deletedItems, setDeletedItems] = useState<DeletedItem[] | null>(null);
  const [trashBusyId, setTrashBusyId] = useState<string | null>(null);
  const [sources, setSources] = useState<AttachmentRecord[]>([]);
  const [error, setError] = useState<string | null>(null);
  const [retry, setRetry] = useState(0);
  const [recall, setRecall] = useState<Record<string, number>>({});
  const [practiceItems, setPracticeItems] = useState<PracticeItem[]>([]);
  const [sprintItems, setSprintItems] = useState<PreExamSprintItem[] | null>(null);
  const [traps, setTraps] = useState<Misconception[]>([]);
  const [digest, setDigest] = useState<StudyDigest | null>(null);
  const [digestOpen, setDigestOpen] = useState(false);
  const [pinningId, setPinningId] = useState<string | null>(null);
  const [buildingCheatsheet, setBuildingCheatsheet] = useState(false);
  const coverage = useSyllabusCoverage(props.revision);
  const readiness = coverage?.readiness ?? null;
  const fixedKind = KIND_VIEWS.some((k) => k === filter.view);
  const isTrash = filter.view === 'trash';
  const isSourcesView = filter.view === 'sources';

  useEffect(() => {
    setSort(filter.view === 'weak' ? 'mastery' : 'recent');
  }, [filter.view, filter.subjectId, filter.topicId]);

  useEffect(() => {
    let stale = false;
    setError(null);
    if (isTrash) {
      call<DeletedItem[]>('list_recently_deleted').then(
        (list) => !stale && setDeletedItems(Array.isArray(list) ? list : []),
        (reason) => !stale && setError(errorText(reason)),
      );
      return () => {
        stale = true;
      };
    }
    call<ExplainerSummary[]>('list_explainers', { query: queryFor(filter) }).then(
      (list) => !stale && setItems(list),
      (reason) => !stale && setError(errorText(reason)),
    );
    return () => {
      stale = true;
    };
  }, [filter.view, filter.subjectId, filter.topicId, isTrash, props.revision, props.subjects, retry]);

  // The pulse is a refinement: a failed read leaves the cards without it.
  useEffect(() => {
    let stale = false;
    call<Record<string, number>>('list_retrievability').then(
      (map) => !stale && setRecall(map),
      () => {},
    );
    call<PracticeItem[]>('list_practice_candidates', { limit: 500 }).then(
      (list) => !stale && Array.isArray(list) && setPracticeItems(list),
      () => {},
    );
    call<Misconception[]>('list_open_misconceptions').then(
      (list) => !stale && Array.isArray(list) && setTraps(list),
      () => {},
    );
    call<AttachmentRecord[]>('list_attachments', { limit: 100 }).then(
      (list) => !stale && Array.isArray(list) && setSources(list),
      () => {},
    );
    call<StudyDigest>('get_study_digest', { tzOffsetSecs: tzOffsetSecs() }).then(
      (reply) => {
        if (!stale && reply && typeof reply === 'object' && reply.week && Array.isArray(reply.days)) {
          setDigest(reply);
        }
      },
      () => {},
    );
    return () => {
      stale = true;
    };
  }, [props.revision]);

  const missed = new Set(practiceItems.filter((x) => x.missed).map((x) => x.explainerId));
  const scopedIds = filter.subjectId || filter.topicId ? new Set((items ?? []).map((x) => x.id)) : null;
  const fadingItems = scopedIds ? practiceItems.filter((x) => scopedIds.has(x.explainerId)) : practiceItems;
  const subject = props.subjects.find((s) => s.id === filter.subjectId);
  useEffect(() => {
    if (!readiness) {
      setSprintItems(null);
      return;
    }
    let stale = false;
    call<PreExamSprintItem[]>('pre_exam_sprint', {
      subjectSlug: subject?.slug,
      topicId: filter.topicId,
      limit: 500,
    }).then(
      (list) => !stale && Array.isArray(list) && setSprintItems(list),
      () => !stale && setSprintItems(null),
    );
    return () => {
      stale = true;
    };
  }, [readiness?.targetDate, subject?.slug, filter.topicId, props.revision]);
  const sprintCount = sprintItems !== null ? sprintItems.length : (readiness?.sprintCount ?? 0);
  // Weakest: things the student has touched or can be tested on, lowest first.
  const shown = isTrash
    ? []
    : sortExplainers(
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

  const buildCheatsheet = async () => {
    if (buildingCheatsheet || (!subject && !topic)) return;
    setBuildingCheatsheet(true);
    try {
      const res = await call<{ explainerId: string }>('build_cheatsheet', {
        subjectId: subject?.id,
        subjectSlug: subject?.slug,
        topicId: topic?.id,
      });
      props.onLibraryChanged?.();
      if (res?.explainerId) props.onOpen(res.explainerId);
    } catch (reason) {
      notify(errorText(reason), 'bad');
    } finally {
      setBuildingCheatsheet(false);
    }
  };

  const restoreDeleted = async (item: DeletedItem) => {
    if (trashBusyId === item.id) return;
    setTrashBusyId(item.id);
    try {
      if (item.itemType === 'explainer') {
        await call('restore_explainer', { explainerId: item.id });
      } else {
        await call('restore_conversation', { id: item.id });
        props.onConversationsChanged?.();
      }
      setDeletedItems((prev) => (prev ? prev.filter((x) => x.id !== item.id) : prev));
      props.onLibraryChanged?.();
      notify(t('trash.restored', { title: item.title }));
    } catch (reason) {
      notify(errorText(reason), 'bad');
    } finally {
      setTrashBusyId((cur) => (cur === item.id ? null : cur));
    }
  };

  const purgeDeleted = async (item: DeletedItem) => {
    if (trashBusyId === item.id) return;
    setTrashBusyId(item.id);
    try {
      if (item.itemType === 'explainer') {
        await call('purge_explainer', { explainerId: item.id });
      } else {
        await call('purge_conversation', { id: item.id });
        props.onConversationsChanged?.();
      }
      setDeletedItems((prev) => (prev ? prev.filter((x) => x.id !== item.id) : prev));
      props.onLibraryChanged?.();
    } catch (reason) {
      notify(errorText(reason), 'bad');
    } finally {
      setTrashBusyId((cur) => (cur === item.id ? null : cur));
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
            {isSourcesView ? (
              sources.length > 0 && (
                <p class="study-pulse">
                  <span class="pulse-stat">{tn('library.sourcesCount', sources.length)}</span>
                </p>
              )
            ) : (
              shown.length > 0 && (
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
                  {readiness && (
                    <>
                      <span class="pulse-sep" aria-hidden="true">·</span>
                      {props.onSyllabus ? (
                        <button type="button" class="pulse-link pulse-exam" onClick={props.onSyllabus}>
                          {examCountdownText(readiness.daysRemaining)} · {t('exam.readiness', { value: readiness.readinessPct })}
                        </button>
                      ) : (
                        <span class="pulse-stat pulse-exam">
                          {examCountdownText(readiness.daysRemaining)} · {t('exam.readiness', { value: readiness.readinessPct })}
                        </span>
                      )}
                      {sprintCount > 0 && readiness.daysRemaining >= 0 && (
                        <>
                          <span class="pulse-sep" aria-hidden="true">·</span>
                          <button
                            type="button"
                            class="pulse-link pulse-sprint"
                            onClick={() => props.onReview({ subjectSlug: subject?.slug, topicId: filter.topicId, sprint: Date.now() })}
                          >
                            {t('exam.sprintOpen', { n: sprintCount })}
                          </button>
                        </>
                      )}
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
                  {digest && (
                    <>
                      <span class="pulse-sep" aria-hidden="true">·</span>
                      <button
                        type="button"
                        class="pulse-link pulse-rhythm"
                        aria-expanded={digestOpen}
                        aria-controls="library-weekly-digest"
                        onClick={() => setDigestOpen((open) => !open)}
                      >
                        <span class="rhythm-bars" aria-hidden="true">
                          {digest.days.map((day) => {
                            const level = day.sessionsCompleted > 0 ? Math.min(4, day.sessionsCompleted) : 0;
                            return (
                              <span
                                key={day.date}
                                class={`rhythm-bar ${level > 0 ? 'is-active' : ''}`}
                                style={{ height: `${level === 0 ? 3 : 4 + level * 2}px` }}
                              />
                            );
                          })}
                        </span>
                        <span>
                          {t('digest.pulseSummary', {
                            days: digest.week.activeDays,
                            sessions: digest.week.sessionsCompleted,
                          })}
                        </span>
                      </button>
                    </>
                  )}
                </p>
              )
            )}
          </div>
          <div class="panel-actions">
            {!isSourcesView && !isTrash && props.onSyllabus && !showCoverage && !filter.topicId && (
              <button type="button" class="button ghost" onClick={props.onSyllabus}>
                <Icon name="library" />
                {t('syllabus.title')}
              </button>
            )}
            {filter.view === 'weak' && fadingItems.length > 0 && (
              <button
                type="button"
                class="button primary practice-open"
                onClick={() => props.onReview({ subjectSlug: subject?.slug, topicId: filter.topicId, practice: Date.now() })}
              >
                <Icon name="flashcards" />
                {t('review.fadingOpen', { n: fadingItems.length })}
              </button>
            )}
            {!isSourcesView && !isTrash && shown.length > 0 && (
              <button
                type="button"
                class="button"
                onClick={() => props.onReview({ subjectSlug: subject?.slug, topicId: filter.topicId, exam: Date.now() })}
              >
                <Icon name="check" />
                {t('library.exam')}
              </button>
            )}
            {(subject || topic) && shown.length > 0 && (
              <button
                type="button"
                class="button library-build-cheatsheet"
                disabled={buildingCheatsheet}
                onClick={() => void buildCheatsheet()}
              >
                <Icon name="cheatsheet" />
                {t(buildingCheatsheet ? 'library.buildingCheatsheet' : 'library.buildCheatsheet')}
              </button>
            )}
          </div>
        </div>
        <div class="filter-bar">
          <select
            aria-label={t('library.kind')}
            value={filter.view}
            onChange={(e) => {
              const nextView = e.currentTarget.value as LibraryFilter['view'];
              props.onFilter(
                nextView === 'trash'
                  ? { view: 'trash' }
                  : { view: nextView, subjectId: filter.subjectId, topicId: filter.topicId },
              );
            }}
          >
            {KIND_VIEW_OPTIONS.map(([view, label]) => (
              <option key={view} value={view}>
                {t(label)}
              </option>
            ))}
            {filter.view === 'pinned' && <option value="pinned">{t('nav.pinned')}</option>}
          </select>
          {!isSourcesView && !isTrash && (
            <select aria-label={t('library.sortBy')} value={sort} onChange={(e) => setSort(e.currentTarget.value as LibrarySort)}>
              {SORTS.map(([value, label]) => (
                <option key={value} value={value}>
                  {t(label)}
                </option>
              ))}
            </select>
          )}
        </div>
      </header>

      {digestOpen && digest && (
        <WeeklyDigestDrawer
          id="library-weekly-digest"
          digest={digest}
          onOpenExplainer={props.onOpen}
          onClose={() => setDigestOpen(false)}
        />
      )}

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

      {isTrash ? (
        error ? (
          <EmptyState title={t('library.loadFailed')}>
            <p>{error}</p>
            <button type="button" class="button" onClick={() => setRetry((n) => n + 1)}>
              {t('common.tryAgain')}
            </button>
          </EmptyState>
        ) : deletedItems === null ? (
          <ul class="card-grid" aria-busy="true">
            {[0, 1, 2].map((n) => (
              <li key={n} class="card skeleton" />
            ))}
          </ul>
        ) : deletedItems.length === 0 ? (
          <EmptyState title={t('library.trashEmpty')}>
            <p>{t('library.trashHint')}</p>
          </EmptyState>
        ) : (
          <ul class="card-grid">
            {deletedItems.map((item) => (
              <DeletedCard
                key={`${item.itemType}:${item.id}`}
                item={item}
                busy={trashBusyId === item.id}
                onRestore={(it) => void restoreDeleted(it)}
                onPurge={(it) => void purgeDeleted(it)}
              />
            ))}
          </ul>
        )
      ) : filter.view === 'sources' ? (
        sources.length === 0 ? (
          <EmptyState title={t('library.sourcesEmpty')}>
            <p>{t('library.sourcesHint')}</p>
          </EmptyState>
        ) : (
          <section class="sources-shelf" aria-label={t('library.sources')}>
            <ul class="card-grid sources-grid">
              {sources.map((att) => (
                <SourceCard key={att.id} att={att} onOpen={props.onOpenSource} />
              ))}
            </ul>
          </section>
        )
      ) : error ? (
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
      ) : shown.length === 0 && (filter.view !== 'all' || filter.subjectId || filter.topicId || sources.length === 0) ? (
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
        <>
          {shown.length > 0 && (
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
          {filter.view === 'all' && !filter.subjectId && !filter.topicId && sources.length > 0 && (
            <section class="sources-shelf" aria-label={t('library.sources')}>
              <h2 class="sources-shelf-title">{t('library.sources')}</h2>
              <ul class="card-grid sources-grid">
                {sources.map((att) => (
                  <SourceCard key={att.id} att={att} onOpen={props.onOpenSource} />
                ))}
              </ul>
            </section>
          )}
        </>
      )}
    </section>
  );
}
