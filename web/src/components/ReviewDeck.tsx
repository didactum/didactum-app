import { coverageKey, useSyllabusCoverage } from '../lib/coverage';
import { useCallback, useEffect, useRef, useState } from 'preact/hooks';
import { call, errorText } from '../api';
import { type MessageKey, t, tn, useLocale } from '../i18n';
import { useVoiceInput } from '../hooks/useVoiceInput';
import { toggleSpeech } from '../lib/speech';
import { examCountdownText, searchQuery } from '../lib/format';
import { Markdown } from '../lib/markdown';
import { takeRestored, peekRestored, useCheckpoint } from '../lib/checkpoint';
import { diffRecall, type RecallWord } from '../lib/recall';
import type { ExamQuestion, ExamResult, ExplainerSummary, Flashcard, FlashcardRating, FlashcardSnapshot, PracticeItem, PreExamSprintItem, TrapQuestion } from '../types';
import { Icon } from './Icons';
import { EmptyState, notify, Progress } from './ui';

const RATINGS: [FlashcardRating, MessageKey][] = [
  ['again', 'rate.again'],
  ['hard', 'rate.hard'],
  ['good', 'rate.good'],
  ['easy', 'rate.easy'],
];

/** The scheduler's ease floor and longest gap (`crates/db/src/sm2.rs`); `sm2-contract.test.ts` holds them equal. */
const EASE_FLOOR = 1.3;
const MAX_INTERVAL_DAYS = 36_500;

/**
 * The interval each rating would give next: the scheduler's classic SM-2 transition
 * (`compute_sm2` in `crates/db/src/sm2.rs`). Damaged state is pulled into range the same way, and
 * `crates/db/tests/fixtures/sm2_contract.json` pins every row of it.
 */
export function sm2Interval(card: Pick<Flashcard, 'easeFactor' | 'intervalDays' | 'repetitions'>, rating: FlashcardRating): number {
  const ease = Number.isFinite(card.easeFactor) ? Math.max(card.easeFactor, EASE_FLOOR) : 2.5;
  const days = Math.min(Math.max(card.intervalDays, 0), MAX_INTERVAL_DAYS);
  const reps = Math.max(card.repetitions, 0);
  const next = (): number => {
    switch (rating) {
      case 'again':
        return 1;
      case 'hard':
        return reps === 0 ? 1 : reps === 1 ? 3 : Math.max(Math.round(days * 1.2), days + 1);
      case 'good':
        return reps === 0 ? 1 : reps === 1 ? 6 : Math.max(Math.round(days * ease), 1);
      case 'easy':
        return reps === 0 ? 4 : reps === 1 ? 8 : Math.max(Math.round(days * ease * 1.3), days + 1);
    }
  };
  return Math.min(next(), MAX_INTERVAL_DAYS);
}

/** `<1d` for a card that comes straight back; otherwise days, months or years. */
export function intervalLabel(days: number, rating: FlashcardRating): string {
  if (rating === 'again') return t('review.intervalSoon');
  if (days >= 365) return t('review.intervalYears', { n: Math.round(days / 365) });
  if (days >= 30) return t('review.intervalMonths', { n: Math.round(days / 30) });
  return t('review.intervalDays', { n: days });
}

/** Reads the visible face aloud with the system voice; a second press stops it. */
const speak = (text: string, lang: string) => void toggleSpeech(text, lang);

const typing = (target: EventTarget | null) =>
  target instanceof HTMLElement && (target.isContentEditable || /^(INPUT|TEXTAREA|SELECT)$/.test(target.tagName));

/** A drill has no schedule to tune: the card was recalled or it was not. */
const PRACTICE_RATINGS: [FlashcardRating, MessageKey][] = [
  ['again', 'rate.again'],
  ['good', 'review.gotIt'],
];

const isConcept = (card: Flashcard) => card.id.startsWith('missed:');

/** What the learner typed beside what the card says, with the words that differ marked. */
function RecallCheck({ typed, expected }: { typed: string; expected: string }) {
  // A concept card has no written answer to compare against.
  if (!expected) return <span class="recall-check">{typed}</span>;
  const diff = diffRecall(typed, expected);
  const row = (label: MessageKey, words: RecallWord[], mark: string) => (
    <span class="recall-row">
      <span class="recall-label">{t(label)}</span>
      <span dir="auto">
        {words.map((w, i) => (
          <span key={i}>{w.same ? w.text : <mark class={mark}>{w.text}</mark>}{w.gap}</span>
        ))}
      </span>
    </span>
  );
  return (
    <span class="recall-check">
      {row('review.youTyped', diff.typed, 'recall-extra')}
      {row('review.expected', diff.expected, 'recall-missed')}
    </span>
  );
}

interface UndoEntry {
  card: Flashcard;
  rating: FlashcardRating;
  prior?: FlashcardSnapshot;
  wasNewMiss: boolean;
}

export interface ReviewScope {
  subjectSlug?: string;
  topicId?: string;
  explainerId?: string;
  /** Open straight into a Trap Check; a new value asks again. */
  trap?: number;
  /** Open a Practice Exam over the scope; a new value asks for a new one. */
  exam?: number;
  /** Open straight into a Fading Recall drill; a new value starts again. */
  practice?: number;
  /** Open straight into a Pre-Exam Sprint; a new value starts again. */
  sprint?: number;
}

interface ExamRound {
  /** `null` while the questions are being drawn. */
  questions: ExamQuestion[] | null;
  at: number;
  /** Question id to the option text picked. */
  picks: Record<string, string>;
  result: ExamResult | null;
  error: string | null;
}

const NEW_EXAM: ExamRound = { questions: null, at: 0, picks: {}, result: null, error: null };

const newStudySessionId = () =>
  typeof crypto !== 'undefined' && typeof crypto.randomUUID === 'function'
    ? crypto.randomUUID()
    : `${Date.now().toString(16)}-${Math.random().toString(16).slice(2, 10)}`;

const recordStudySession = (sessionKind: 'review_round' | 'quiz' | 'practice_exam' | 'teach_back', sessionId: string) => {
  void Promise.resolve(call('telemetry_record_study', { sessionKind, sessionId })).catch(() => {});
};

interface TrapRound {
  questions: TrapQuestion[];
  at: number;
  picked: number | null;
  cleared: number;
  /** Opened from a lesson or the Library, so finishing goes back there. */
  direct: boolean;
}

/** The Trap Check for a scope. A subject or topic is narrowed to its own lessons. */
async function forgeTraps({ subjectSlug, topicId, explainerId }: ReviewScope): Promise<TrapQuestion[]> {
  const questions = await call<TrapQuestion[]>('forge_trap_exam', { explainerId, count: 50, seed: Date.now() });
  if (!Array.isArray(questions)) return [];
  if (explainerId || (!subjectSlug && !topicId) || questions.length === 0) return questions;
  const lessons = await call<ExplainerSummary[]>('list_explainers', {
    query: searchQuery({ subject: subjectSlug, topic: topicId, limit: 500 }),
  });
  const ids = new Set(lessons.map((lesson) => lesson.id));
  return questions.filter((q) => ids.has(q.explainerId));
}

export interface MasteryUpdate {
  explainerId: string;
  summary: string;
  nonce: number;
}

export interface TeachBackRound {
  cardId: string;
  explainerId: string;
  concept: string;
  baselineRevision: number;
  baselineMasteryNonce: number;
  baselineTrapIds: string[];
  status: 'active' | 'settled';
  masteryScore?: number;
  clearedCount?: number;
  detectedCount?: number;
}

function parseMasteryPercent(summary: string): number | undefined {
  const match = summary.match(/(\d+(?:\.\d+)?)%/);
  if (!match) return undefined;
  const n = Number(match[1]);
  return Number.isFinite(n) ? Math.max(0, Math.min(1, n / 100)) : undefined;
}


/** The lessons a review covers; every checkpoint of a round carries it so a relaunch reopens the same one. */
type RoundScope = Pick<ReviewScope, 'subjectSlug' | 'topicId' | 'explainerId'>;

interface RoundCheckpoint {
  scope: RoundScope;
  queue: string[];
  done: number;
  lapses: number;
  misses: Record<string, number>;
  missedCards: Flashcard[];
  flipped: boolean;
  hinted: boolean;
}

interface DraftCheckpoint {
  scope: RoundScope;
  id: string;
  text: string;
  mode: 'type' | 'teach';
}

interface QuizCheckpoint {
  scope: RoundScope;
  trap?: TrapRound;
  exam?: Pick<ExamRound, 'questions' | 'at' | 'picks'>;
}

const roundScope = ({ subjectSlug, topicId, explainerId }: ReviewScope): RoundScope => ({ subjectSlug, topicId, explainerId });
const sameScope = (a: RoundScope | undefined, b: RoundScope) =>
  !!a && a.subjectSlug === b.subjectSlug && a.topicId === b.topicId && a.explainerId === b.explainerId;

/** The review the last launch left unfinished, if any. */
export function restoredReviewScope(): ReviewScope | null {
  for (const kind of ['review_round', 'recall_draft', 'teachback_draft', 'quiz_progress'] as const) {
    const saved = peekRestored<{ scope?: RoundScope }>(kind, 'review');
    if (saved?.scope && typeof saved.scope === 'object') return { ...saved.scope };
  }
  return null;
}

/** The learner's place in a review: held by the app so it outlives the deck's own mount. */
export function useReviewSession(scope: ReviewScope, enabled = true, persist = false) {
  const [queue, setQueue] = useState<Flashcard[] | null>(null);
  const [done, setDone] = useState(0);
  const [lapses, setLapses] = useState(0);
  const [misses, setMisses] = useState<Record<string, number>>({});
  const [missedCards, setMissedCards] = useState<Flashcard[]>([]);
  const [history, setHistory] = useState<UndoEntry[]>([]);
  const [flipped, setFlipped] = useState(false);
  const [hinted, setHinted] = useState(false);
  const [next, setNext] = useState('');
  const [error, setError] = useState<string | null>(null);
  const [attempt, setAttempt] = useState(0);
  const [practice, setPracticeState] = useState(false);
  const practiceRef = useRef(false);
  const setPractice = useCallback((value: boolean) => {
    practiceRef.current = value;
    setPracticeState(value);
  }, []);
  const [wantPractice, setWantPractice] = useState(false);
  const [sprint, setSprintState] = useState(false);
  const sprintRef = useRef(false);
  const setSprint = useCallback((value: boolean) => {
    sprintRef.current = value;
    setSprintState(value);
  }, []);
  const [wantSprint, setWantSprint] = useState(false);
  const [trap, setTrap] = useState<TrapRound | null>(null);
  const [wantTrap, setWantTrap] = useState(false);
  const [exam, setExam] = useState<ExamRound | null>(null);
  /** Typed or Teach-Back recall for one card; kept here so a trip to the lesson does not wipe it. */
  const [draft, setDraft] = useState<{ id: string; text: string; mode?: 'type' | 'teach' } | null>(null);
  const [teachBackRound, setTeachBackRound] = useState<TeachBackRound | null>(null);
  const roundSessionIdRef = useRef<string>(newStudySessionId());
  const roundReportedRef = useRef<boolean>(false);
  const examSessionIdRef = useRef<string>(newStudySessionId());
  const examReportedRef = useRef<boolean>(false);
  const trapSessionIdRef = useRef<string>(newStudySessionId());
  const trapReportedRef = useRef<boolean>(false);

  useEffect(() => {
    let stale = false;
    roundSessionIdRef.current = newStudySessionId();
    roundReportedRef.current = false;
    setError(null);
    setQueue(null);
    setDone(0);
    setLapses(0);
    setMisses({});
    setMissedCards([]);
    setHistory([]);
    setFlipped(false);
    setHinted(false);
    setNext('');
    setPractice(false);
    setWantPractice(false);
    setSprint(false);
    setWantSprint(false);
    setTrap(null);
    setWantTrap(false);
    setExam(null);
    setDraft(null);
    setTeachBackRound(null);
    if (!enabled) return;
    const { subjectSlug, topicId, explainerId } = scope;
    const here = roundScope(scope);
    const round = persist ? takeRestored<RoundCheckpoint>('review_round', 'review') : null;
    const recall = persist ? takeRestored<DraftCheckpoint>('recall_draft', 'review') : null;
    const teach = persist ? takeRestored<DraftCheckpoint>('teachback_draft', 'review') : null;
    const quiz = persist ? takeRestored<QuizCheckpoint>('quiz_progress', 'review') : null;
    call<Flashcard[]>('list_due_flashcards', { subjectSlug, topicId, explainerId, limit: 200 }).then(
      (all) => {
        if (stale || practiceRef.current || sprintRef.current) return;
        // A backend that does not narrow by lesson still must not show another lesson's cards.
        const cards = explainerId ? all.filter((c) => c.explainerId === explainerId) : all;
        // Resume only what is still due: a card rated before the kill is already scheduled forward.
        const byId = new Map(cards.map((c) => [c.id, c]));
        const left = sameScope(round?.scope, here) ? (round!.queue ?? []).flatMap((id) => byId.get(id) ?? []) : [];
        if (round && left.length > 0) {
          setQueue(left);
          setDone(round.done);
          setLapses(round.lapses);
          setMisses(round.misses ?? {});
          setMissedCards(round.missedCards ?? []);
          setFlipped(round.flipped === true);
          setHinted(round.hinted === true);
        } else setQueue(cards);
        const front = (round && left.length > 0 ? left : cards)[0];
        const draft = [recall, teach].find((d) => d && sameScope(d.scope, here) && d.id === front?.id && d.text);
        if (draft) setDraft({ id: draft.id, text: draft.text, mode: draft.mode === 'teach' ? 'teach' : 'type' });
        if (sameScope(quiz?.scope, here)) {
          if (quiz!.trap?.questions?.length) setTrap(quiz!.trap);
          else if (quiz!.exam?.questions?.length) setExam({ ...NEW_EXAM, ...quiz!.exam });
        }
      },
      (reason) => !stale && setError(errorText(reason)),
    );
    return () => {
      stale = true;
    };
  }, [enabled, scope.subjectSlug, scope.topicId, scope.explainerId, attempt]);

  // Declared after the reset above, so a fresh session still opens into the check or drill.
  useEffect(() => {
    if (enabled && scope.trap) setWantTrap(true);
  }, [enabled, scope.trap]);

  useEffect(() => {
    if (enabled && scope.practice) setWantPractice(true);
  }, [enabled, scope.practice]);

  useEffect(() => {
    if (enabled && scope.sprint) setWantSprint(true);
  }, [enabled, scope.sprint]);

  useEffect(() => {
    if (!enabled || !scope.exam) return;
    let stale = false;
    const { subjectSlug, topicId, explainerId } = scope;
    examSessionIdRef.current = newStudySessionId();
    examReportedRef.current = false;
    setExam(NEW_EXAM);
    call<ExamQuestion[]>('forge_subject_exam', { subjectSlug, topicId, explainerId, count: 12, seed: Date.now() }).then(
      (questions) => !stale && setExam({ ...NEW_EXAM, questions }),
      (reason) => !stale && setExam({ ...NEW_EXAM, error: errorText(reason) }),
    );
    return () => {
      stale = true;
    };
  }, [enabled, scope.exam, scope.subjectSlug, scope.topicId, scope.explainerId, attempt]);

  const inRound = persist && queue !== null && queue.length > 0 && !practice && !sprint && !trap && !exam;
  const here = roundScope(scope);
  useCheckpoint(
    'review_round',
    'review',
    inRound && (done > 0 || missedCards.length > 0)
      ? { scope: here, queue: queue.map((c) => c.id), done, lapses, misses, missedCards, flipped, hinted }
      : null,
  );
  const typing = persist && draft && draft.text.trim() !== '' ? draft : null;
  useCheckpoint('recall_draft', 'review', typing && typing.mode !== 'teach' ? { scope: here, ...typing, mode: 'type' } : null);
  useCheckpoint('teachback_draft', 'review', typing && typing.mode === 'teach' ? { scope: here, ...typing, mode: 'teach' } : null);
  const quizPlace: QuizCheckpoint | null = !persist
    ? null
    : trap && trap.at < trap.questions.length
      ? { scope: here, trap }
      : exam?.questions?.length && !exam.result
        ? { scope: here, exam: { questions: exam.questions, at: exam.at, picks: exam.picks } }
        : null;
  useCheckpoint('quiz_progress', 'review', quizPlace);

  return {
    queue, setQueue, done, setDone, lapses, setLapses, misses, setMisses, missedCards, setMissedCards,
    history, setHistory, flipped, setFlipped, hinted, setHinted, next, setNext, error, attempt, setAttempt,
    practice, setPractice, wantPractice, setWantPractice, sprint, setSprint, wantSprint, setWantSprint,
    trap, setTrap, wantTrap, setWantTrap, exam, setExam, draft, setDraft, teachBackRound, setTeachBackRound,
    roundSessionIdRef, roundReportedRef, examSessionIdRef, examReportedRef, trapSessionIdRef, trapReportedRef,
  };
}

export type ReviewSession = ReturnType<typeof useReviewSession>;

/** Questions or cards still waiting in a session; zero when there is nothing to come back to. */
export function reviewLeft({ trap, queue, exam }: Pick<ReviewSession, 'trap' | 'queue' | 'exam'>): number {
  if (exam) {
    if (exam.result) return exam.result.misses.length;
    // All picked but not yet handed in is still something to come back to.
    return exam.questions?.length ? Math.max(1, exam.questions.length - Object.keys(exam.picks).length) : 0;
  }
  if (trap && trap.at < trap.questions.length) return trap.questions.length - trap.at;
  return queue?.length ?? 0;
}

/** Syllabus units with no lesson yet, each one click from a lesson request. */
function UncoveredUnits(props: { subjectName: string; revision: number; onStartLesson: (prompt: string) => void }) {
  const coverage = useSyllabusCoverage(props.revision);
  const key = coverageKey(props.subjectName);
  const units = coverage?.subjects.find((c) => coverageKey(c.name) === key)?.uncovered ?? [];
  if (!units.length) return null;
  return (
    <ul class="unit-launch" aria-label={t('syllabus.title')}>
      {units.map((unit) => (
        <li key={unit}>
          <button
            type="button"
            class="button ghost small"
            onClick={() => props.onStartLesson(t('app.teachTopic', { topic: unit, subject: props.subjectName }))}
          >
            {unit}
          </button>
        </li>
      ))}
    </ul>
  );
}

export function ReviewDeck(props: {
  subjectSlug?: string;
  topicId?: string;
  explainerId?: string;
  trap?: number;
  exam?: number;
  practice?: number;
  sprint?: number;
  /** Hoisted session; the deck keeps its own when none is given. */
  session?: ReviewSession;
  tutorName: string;
  /** For the header scope and syllabus units an empty exam can start lessons on. */
  subjectName?: string;
  topicName?: string;
  explainerTitle?: string;
  revision?: number;
  lastMastery?: MasteryUpdate | null;
  /** Hands the tutor a lesson request; absent when it cannot be sent. */
  onStartLesson?: (prompt: string) => void;
  onExit: () => void;
  onOpenExplainer: (id: string, version?: number) => void;
  /** Repair or tutor-built lesson ready to open without interrupting the active session. */
  pendingLesson?: { idOrSlug: string; version?: number } | null;
  onOpenPendingLesson?: (lesson: { idOrSlug: string; version?: number }) => void;
  /** Stuck on a card: hand its front (and any attempt) to the tutor without leaking unflipped answers. */
  onAskTutor: (card: Flashcard, prompt?: string) => void;
  /** `cardId` is set when that card was scheduled forward and is no longer due. */
  onRated: (cardId?: string) => void;
}) {
  const own = useReviewSession(props, !props.session);
  const {
    queue, setQueue, done, setDone, lapses, setLapses, misses, setMisses, missedCards, setMissedCards,
    history, setHistory, flipped, setFlipped, hinted, setHinted, next, setNext, error, attempt, setAttempt,
    practice, setPractice, wantPractice, setWantPractice, sprint, setSprint, wantSprint, setWantSprint,
    trap, setTrap, wantTrap, setWantTrap, exam, setExam, draft, setDraft, teachBackRound, setTeachBackRound,
    roundSessionIdRef, roundReportedRef, examSessionIdRef, examReportedRef, trapSessionIdRef, trapReportedRef,
  } = props.session ?? own;
  const [saving, setSaving] = useState(false);
  const [buildingCheatsheet, setBuildingCheatsheet] = useState(false);
  const [offer, setOffer] = useState<Flashcard[]>([]);
  const [sprintOffer, setSprintOffer] = useState<PreExamSprintItem[]>([]);
  const coverage = useSyllabusCoverage(props.revision ?? 0);
  const readiness = coverage?.readiness ?? null;
  /** Cards for what the handed-in exam got wrong. */
  const [examDrill, setExamDrill] = useState<Flashcard[]>([]);
  const root = useRef<HTMLElement>(null);

  useEffect(() => root.current?.focus(), []);

  const card = queue?.[0];
  const recalling = !!card && draft?.id === card.id && draft.mode !== 'teach';
  const teachingBack = !!card && draft?.id === card.id && draft.mode === 'teach';
  const activeRound = card && teachBackRound?.cardId === card.id ? teachBackRound : null;
  const typed = draft && card && draft.id === card.id ? draft.text : '';
  const locale = useLocale();
  // Spoken recall: the dictated words land in the same field the learner would type into.
  const spoken = useRef({ id: '', base: '' });
  const draftModeRef = useRef<'type' | 'teach'>('type');
  draftModeRef.current = teachingBack ? 'teach' : 'type';
  const voice = useVoiceInput({
    lang: locale,
    onTranscript: (text, isFinal) => {
      const { id, base } = spoken.current;
      if (!id) return;
      const joined = base ? `${base} ${text}` : text;
      setDraft({ id, text: joined, mode: draftModeRef.current });
      if (isFinal) spoken.current.base = joined;
    },
    onError: () => notify(t('chat.micDenied'), 'bad'),
  });
  const toggleMic = () => {
    if (!card) return;
    if (!voice.listening) spoken.current = { id: card.id, base: typed.trim() };
    voice.toggle();
  };
  const startRecall = () => {
    if (!card) return;
    setFlipped(false);
    setDraft({ id: card.id, text: typed, mode: 'type' });
  };
  const startTeachBack = () => {
    if (!card) return;
    setFlipped(false);
    setDraft({ id: card.id, text: typed, mode: 'teach' });
  };
  const cleared = queue?.length === 0;
  const { subjectSlug, topicId, explainerId } = props;
  useEffect(() => {
    setOffer([]);
    let stale = false;
    // Load practice candidates eagerly so Fading Recall is accessible without clearing due cards first.
    call<PracticeItem[]>('list_practice_candidates', { subjectSlug, topicId, explainerId }).then(
      (items) => {
        if (stale) return;
        const valid = Array.isArray(items)
          ? explainerId
            ? items.filter((c) => c.explainerId === explainerId)
            : items
          : [];
        setOffer(valid);
        if (valid.length === 0) setWantPractice(false);
      },
      () => !stale && setWantPractice(false),
    );
    return () => {
      stale = true;
    };
  }, [subjectSlug, topicId, explainerId, attempt, props.revision]);
  const needSprint = Boolean(readiness || props.sprint || wantSprint || sprint);
  useEffect(() => {
    if (!needSprint) {
      setSprintOffer([]);
      return;
    }
    let stale = false;
    call<PreExamSprintItem[]>('pre_exam_sprint', { subjectSlug, topicId, explainerId }).then(
      (items) => {
        if (stale) return;
        const valid = Array.isArray(items)
          ? explainerId
            ? items.filter((c) => c.explainerId === explainerId)
            : items
          : [];
        setSprintOffer(valid);
        if (valid.length === 0) setWantSprint(false);
      },
      () => !stale && setWantSprint(false),
    );
    return () => {
      stale = true;
    };
  }, [subjectSlug, topicId, explainerId, attempt, props.revision, readiness?.targetDate, needSprint]);
  const examResult = exam?.result;
  useEffect(() => {
    setExamDrill([]);
    if (!examResult?.misses.length) return;
    let stale = false;
    const lessons = new Set(examResult.misses.map((miss) => miss.explainerId));
    // A failed read leaves the result without the drill.
    call<PracticeItem[]>('list_practice_candidates', { subjectSlug, topicId, explainerId, limit: 500 }).then(
      (items) => !stale && Array.isArray(items) && setExamDrill(items.filter((x) => x.missed && lessons.has(x.explainerId))),
      () => {},
    );
    return () => {
      stale = true;
    };
  }, [examResult]);
  const [traps, setTraps] = useState<TrapQuestion[]>([]);
  const inTrap = trap !== null;
  useEffect(() => {
    if (inTrap) return;
    let stale = false;
    // A failed read leaves the deck without the check.
    forgeTraps({ subjectSlug, topicId, explainerId }).then(
      (questions) => {
        if (stale) return;
        setTraps(questions);
        // Nothing to check: a request from outside lapses instead of firing later.
        if (questions.length === 0) setWantTrap(false);
      },
      () => {},
    );
    return () => {
      stale = true;
    };
  }, [inTrap, subjectSlug, topicId, explainerId, props.revision]);

  // Reconcile an active Teach-Back round once `log_mastery` / `resolve_misconception` updates library state.
  useEffect(() => {
    if (!teachBackRound || teachBackRound.status !== 'active') return;
    const masteryHit =
      props.lastMastery &&
      props.lastMastery.explainerId === teachBackRound.explainerId &&
      props.lastMastery.nonce > teachBackRound.baselineMasteryNonce;
    const revisionHit = (props.revision ?? 0) > teachBackRound.baselineRevision;
    if (!masteryHit && !revisionHit) return;

    let stale = false;
    const settleRound = async () => {
      const freshTraps = await forgeTraps({ subjectSlug, topicId, explainerId }).catch(() => traps);
      if (stale) return;
      setTraps(freshTraps);
      const currentForExplainer = freshTraps.filter((q) => q.explainerId === teachBackRound.explainerId);
      const currentIds = new Set(currentForExplainer.map((q) => q.misconceptionId));
      const baselineSet = new Set(teachBackRound.baselineTrapIds);
      const clearedCount = teachBackRound.baselineTrapIds.filter((id) => !currentIds.has(id)).length;
      const detectedCount = currentForExplainer.filter((q) => !baselineSet.has(q.misconceptionId)).length;
      let masteryScore = masteryHit ? parseMasteryPercent(props.lastMastery!.summary) : undefined;
      if (masteryScore === undefined) {
        const detail = await call<ExplainerSummary>('get_explainer', { idOrSlug: teachBackRound.explainerId }).catch(() => null);
        if (!stale && detail && typeof detail.masteryScore === 'number') {
          masteryScore = detail.masteryScore;
        }
      }
      if (stale) return;
      setTeachBackRound((cur) =>
        cur && cur.cardId === teachBackRound.cardId && cur.status === 'active'
          ? {
              ...cur,
              status: 'settled',
              masteryScore,
              clearedCount,
              detectedCount,
            }
          : cur,
      );
    };
    void settleRound();
    return () => {
      stale = true;
    };
  }, [teachBackRound, props.revision, props.lastMastery]);

  const startTraps = (direct: boolean) => {
    trapSessionIdRef.current = newStudySessionId();
    trapReportedRef.current = false;
    setTrap({ questions: traps, at: 0, picked: null, cleared: 0, direct });
    root.current?.focus();
  };

  useEffect(() => {
    if (queue !== null && queue.length === 0 && done > 0 && !trap && !exam && !roundReportedRef.current) {
      roundReportedRef.current = true;
      if (!roundSessionIdRef.current) roundSessionIdRef.current = newStudySessionId();
      recordStudySession('review_round', roundSessionIdRef.current);
    }
  }, [queue, done, trap, exam]);

  useEffect(() => {
    if (trap && trap.questions.length > 0 && trap.at >= trap.questions.length && !trapReportedRef.current) {
      trapReportedRef.current = true;
      if (!trapSessionIdRef.current) trapSessionIdRef.current = newStudySessionId();
      recordStudySession('quiz', trapSessionIdRef.current);
    }
  }, [trap]);
  // Asked for from outside: a finished round is replaced, a running one is kept.
  useEffect(() => {
    if (!wantTrap) return;
    if (trap && trap.at < trap.questions.length) return setWantTrap(false);
    if (trap) return setTrap(null);
    if (traps.length === 0) return;
    setWantTrap(false);
    startTraps(true);
  }, [wantTrap, trap, traps]);

  const question = trap?.questions[trap.at];
  const answered = trap?.picked ?? null;
  const pickTrap = async (index: number) => {
    if (!trap || !question || answered !== null || saving || !question.options[index]) return;
    const right = index === question.correctIndex;
    if (right) {
      setSaving(true);
      try {
        await call('resolve_misconception', { id: question.misconceptionId });
        props.onRated();
      } catch (reason) {
        notify(errorText(reason), 'bad');
        return;
      } finally {
        setSaving(false);
      }
    }
    setTrap({ ...trap, picked: index, cleared: trap.cleared + (right ? 1 : 0) });
  };
  const nextTrap = () => {
    if (!trap) return;
    setTrap({ ...trap, at: trap.at + 1, picked: null });
    root.current?.focus();
  };
  const askCounterexample = () => {
    if (!question || answered === null) return;
    // Only the lesson and the belief travel: the tutor must not be handed the correction to quote.
    props.onAskTutor(
      { id: `trap:${question.misconceptionId}`, explainerId: question.explainerId } as Flashcard,
      t('trap.prompt', { concept: question.concept, belief: question.options[answered]!.text }),
    );
  };

  const paper = exam && !exam.result ? exam.questions : null;
  const item = paper?.[exam!.at];
  const examAnswered = exam ? Object.keys(exam.picks).length : 0;
  const lastItem = !!paper && exam!.at === paper.length - 1;
  const goExam = (at: number) => {
    setExam((e) => e && { ...e, at });
    root.current?.focus();
  };
  const unanswered = paper?.findIndex((q) => exam!.picks[q.id] === undefined) ?? -1;
  const pickExam = (index: number) => {
    const choice = item?.options[index];
    if (!item || choice === undefined || saving) return;
    // Nothing is revealed until the whole paper is in, so a pick just moves on.
    setExam((e) => e && { ...e, at: lastItem ? e.at : e.at + 1, picks: { ...e.picks, [item.id]: choice } });
    root.current?.focus();
  };
  const finishExam = async () => {
    if (!paper || saving) return;
    setSaving(true);
    try {
      const result = await call<ExamResult>('submit_subject_exam', {
        subjectSlug,
        topicId,
        explainerId,
        answers: paper.map((q) => ({ id: q.id, choice: exam!.picks[q.id] ?? '' })),
      });
      setExam((e) => e && { ...e, result });
      if (!examReportedRef.current) {
        examReportedRef.current = true;
        if (!examSessionIdRef.current) examSessionIdRef.current = newStudySessionId();
        recordStudySession('practice_exam', examSessionIdRef.current);
      }
      props.onRated();
      root.current?.focus();
    } catch (reason) {
      notify(errorText(reason), 'bad');
    } finally {
      setSaving(false);
    }
  };
  const repairMiss = (miss: ExamResult['misses'][number]) =>
    // The result holds no right answer, so there is none for the tutor to be handed.
    props.onAskTutor(
      { id: `exam:${miss.id}`, explainerId: miss.explainerId } as Flashcard,
      t('trap.prompt', { concept: miss.concept, belief: miss.picked }),
    );

  // Weakest topics first; the prompt carries topic names only, never a question or its answer.
  const repairTopics = exam?.result?.topics.filter((topic) => topic.correct < topic.total).slice(0, 3) ?? [];
  const repairLesson = () =>
    props.onStartLesson?.(t('exam.repairPrompt', { topics: repairTopics.map((topic) => topic.name).join(', ') }));
  const writeExam = () => props.onStartLesson?.(t('exam.writePrompt', { scope: props.subjectSlug ?? props.topicId ?? '' }));
  const buildExamCheatsheet = async () => {
    if (buildingCheatsheet || !exam?.result) return;
    setBuildingCheatsheet(true);
    try {
      const res = await call<{ explainerId: string }>('build_cheatsheet', {
        subjectSlug,
        topicId,
        explainerId,
        examResult: exam.result,
      });
      props.onRated();
      if (res?.explainerId) props.onOpenExplainer(res.explainerId);
    } catch (reason) {
      notify(errorText(reason), 'bad');
    } finally {
      setBuildingCheatsheet(false);
    }
  };

  const front = card && (isConcept(card) ? t('review.explainConcept', { concept: card.front }) : card.front);
  const back = card && (card.back || t('review.checkLesson'));
  const ratings = practice ? PRACTICE_RATINGS : RATINGS;
  const cardMisses = card ? (misses[card.id] ?? 0) : 0;
  const askTutor = () => {
    if (!card) return;
    voice.stop();
    const attempt = typed.trim();
    if (!flipped) {
      if (cardMisses >= 2) {
        props.onAskTutor(
          card,
          t('review.hookHintPrompt', { n: cardMisses, front: card.front }),
        );
      } else if (attempt) {
        props.onAskTutor(card, t('review.askAttemptPrompt', { front: card.front, attempt }));
      } else if (isConcept(card)) {
        props.onAskTutor(card, t('review.conceptPrompt', { concept: card.front }));
      } else {
        props.onAskTutor(card, t('review.askPrompt', { front: card.front }));
      }
      return;
    }
    if (cardMisses >= 2) {
      props.onAskTutor(
        card,
        t('review.hookPrompt', { n: cardMisses, front: card.front, back: card.back }),
      );
    } else if (isConcept(card)) {
      props.onAskTutor(card, t('review.conceptPrompt', { concept: card.front }));
    } else {
      props.onAskTutor(card);
    }
  };
  const checkExplanation = () => {
    if (!card) return;
    // Nothing written yet: the explanation is what gets checked, so ask for it first.
    if (!typed.trim()) return startRecall();
    voice.stop();
    props.onAskTutor(card, t('review.checkPrompt', { concept: card.front, answer: typed.trim() }));
  };
  const submitTeachBack = () => {
    if (!card) return;
    const clean = typed.trim();
    if (!clean) return startTeachBack();
    voice.stop();
    const baselineTrapIds = traps
      .filter((q) => q.explainerId === card.explainerId)
      .map((q) => q.misconceptionId);
    setTeachBackRound({
      cardId: card.id,
      explainerId: card.explainerId,
      concept: card.front,
      baselineRevision: props.revision ?? 0,
      baselineMasteryNonce: props.lastMastery?.nonce ?? 0,
      baselineTrapIds,
      status: 'active',
    });
    setDraft(null);
    recordStudySession('teach_back', newStudySessionId());
    props.onAskTutor(card, `/teach-back ${t('teachBack.cardPrompt', { front: card.front, explanation: clean })}`);
  };
  const lastUndo = history[history.length - 1];

  const rate = async (rating: FlashcardRating) => {
    if (!card || saving) return;
    setSaving(true);
    try {
      // A drill never pushes a card further out early; only forgetting is recorded.
      const persists = !practice || (rating === 'again' && !isConcept(card));
      const { card: updated, prior }: { card?: Flashcard; prior?: FlashcardSnapshot } = persists
        ? await call<{ card?: Flashcard; prior?: FlashcardSnapshot }>('rate_flashcard', { cardId: card.id, rating })
        : {};
      // Rating Good/Easy on a card whose concept matches an open misconception resolves that trap too.
      if (rating === 'good' || rating === 'easy') {
        const needle = card.front.trim().toLowerCase();
        const matchingTraps = traps.filter(
          (q) => q.explainerId === card.explainerId && q.concept.trim().toLowerCase() === needle,
        );
        for (const match of matchingTraps) {
          await call('resolve_misconception', { id: match.misconceptionId });
        }
        if (matchingTraps.length > 0) {
          const resolvedIds = new Set(matchingTraps.map((m) => m.misconceptionId));
          setTraps((cur) => cur.filter((q) => !resolvedIds.has(q.misconceptionId)));
        }
      }
      const nextCard = updated ?? card;
      const wasNewMiss = rating === 'again' && !missedCards.some((c) => c.id === card.id);
      setHistory((h) => [...h, { card, rating, prior, wasNewMiss }]);
      // A forgotten card comes round again before the session ends.
      if (rating === 'again') {
        setLapses((n) => n + 1);
        setMisses((m) => ({ ...m, [card.id]: (m[card.id] ?? 0) + 1 }));
        setMissedCards((list) =>
          list.some((c) => c.id === card.id) ? list.map((c) => (c.id === card.id ? nextCard : c)) : [...list, nextCard],
        );
        setQueue((q) => [...q!.slice(1), nextCard]);
      } else {
        setDone((n) => n + 1);
        setMissedCards((list) =>
          list.some((c) => c.id === card.id) ? list.map((c) => (c.id === card.id ? nextCard : c)) : list,
        );
        setQueue((q) => q!.slice(1));
      }
      setNext(
        rating === 'again'
          ? t('review.comesBack')
          : updated && !practice
            ? t('review.nextIn', { days: tn('count.day', updated.intervalDays) })
            : '',
      );
      setFlipped(false);
      setHinted(false);
      setDraft(null);
      setTeachBackRound(null);
      if (rating !== 'again' && queue && queue.length === 1) {
        void call('record_study_session', {
          kind: 'flashcards',
          explainerId: props.explainerId ?? card.explainerId,
          subjectSlug: props.subjectSlug,
          title: scopeParts.length > 0 ? scopeParts.join(' · ') : (card.explainerTitle ?? undefined),
          cardsReviewed: history.length + 1,
        }).catch(() => {});
      }
      props.onRated(persists && rating !== 'again' ? card.id : undefined);
      root.current?.focus();
    } catch (reason) {
      notify(errorText(reason), 'bad');
    } finally {
      setSaving(false);
    }
  };

  const undo = async () => {
    const entry = history[history.length - 1];
    if (!entry || saving) return;
    setSaving(true);
    try {
      let restored = entry.card;
      if (entry.prior) {
        const res = await call<{ card?: Flashcard }>('undo_flashcard_rating', { snapshot: entry.prior });
        if (res?.card) restored = res.card;
      }
      setHistory((h) => h.slice(0, -1));
      if (entry.rating === 'again') {
        setLapses((n) => Math.max(0, n - 1));
        setMisses((m) => {
          const remaining = (m[entry.card.id] ?? 1) - 1;
          if (remaining <= 0) {
            const copy = { ...m };
            delete copy[entry.card.id];
            return copy;
          }
          return { ...m, [entry.card.id]: remaining };
        });
        if (entry.wasNewMiss) {
          setMissedCards((list) => list.filter((c) => c.id !== entry.card.id));
        }
        setQueue((q) => {
          const cur = q ?? [];
          const idx = cur.map((c) => c.id).lastIndexOf(entry.card.id);
          const trimmed = idx >= 0 ? [...cur.slice(0, idx), ...cur.slice(idx + 1)] : cur;
          return [restored, ...trimmed];
        });
      } else {
        setDone((n) => Math.max(0, n - 1));
        setQueue((q) => [restored, ...(q ?? [])]);
      }
      setFlipped(true);
      setHinted(false);
      setDraft(null);
      setTeachBackRound(null);
      setNext(t('review.undone'));
      props.onRated();
      root.current?.focus();
    } catch (reason) {
      notify(errorText(reason), 'bad');
    } finally {
      setSaving(false);
    }
  };

  const restart = (cards: Flashcard[]) => {
    roundSessionIdRef.current = newStudySessionId();
    roundReportedRef.current = false;
    setQueue(cards);
    setDone(0);
    setLapses(0);
    setMisses({});
    setMissedCards([]);
    setHistory([]);
    setFlipped(false);
    setHinted(false);
    setDraft(null);
    setTeachBackRound(null);
    setNext('');
    root.current?.focus();
  };

  const drillMissed = () => {
    if (missedCards.length > 0) restart(missedCards);
  };

  const startPractice = () => {
    setExam(null);
    setTrap(null);
    setSprint(false);
    setPractice(true);
    restart(offer);
  };

  useEffect(() => {
    if (!wantPractice || offer.length === 0) return;
    setWantPractice(false);
    startPractice();
  }, [wantPractice, offer]);

  const startSprint = () => {
    setExam(null);
    setTrap(null);
    setPractice(false);
    setSprint(true);
    restart(sprintOffer);
  };

  useEffect(() => {
    if (!wantSprint || sprintOffer.length === 0) return;
    setWantSprint(false);
    startSprint();
  }, [wantSprint, sprintOffer]);

  const drillExam = () => {
    setExam(null);
    setPractice(true);
    restart(examDrill);
  };
  /** Any card with something typed or spoken offers the explanation check. */
  const answerToCheck = !!card && !!typed.trim();

  const keys = useRef<(event: KeyboardEvent) => void>(() => {});
  keys.current = (event) => {
    if (event.altKey || typing(event.target)) return;
    if (document.querySelector('dialog[open]')) return;
    const key = event.key.toLowerCase();
    if (exam) {
      if (event.metaKey || event.ctrlKey) return;
      if (event.key === 'Escape') return props.onExit();
      if (!paper || !item) return;
      const rtl = document.documentElement.dir === 'rtl';
      const forward = rtl ? 'ArrowLeft' : 'ArrowRight';
      const backKey = rtl ? 'ArrowRight' : 'ArrowLeft';
      if (event.key === forward) {
        if (!lastItem) {
          event.preventDefault();
          goExam(exam.at + 1);
        }
        return;
      }
      if (event.key === backKey) {
        if (exam.at > 0) {
          event.preventDefault();
          goExam(exam.at - 1);
        }
        return;
      }
      if (event.key === 'Enter' && !(event.target instanceof HTMLButtonElement)) {
        if (examAnswered === paper.length) {
          event.preventDefault();
          void finishExam();
        }
        return;
      }
      pickExam(Number(event.key) - 1);
      return;
    }
    if (trap) {
      if (event.metaKey || event.ctrlKey) return;
      if (event.key === 'Escape') return props.onExit();
      if (answered === null) void pickTrap(Number(event.key) - 1);
      else if ((event.key === 'Enter' || event.key === ' ') && !(event.target instanceof HTMLButtonElement)) {
        event.preventDefault();
        nextTrap();
      }
      return;
    }
    const mod = event.metaKey || event.ctrlKey;
    if (key === 'z' && !event.shiftKey) {
      if (history.length > 0) {
        event.preventDefault();
        void undo();
      }
      return;
    }
    if (mod) return;
    if (event.key === 'Escape') return props.onExit();
    if (!card) return;
    // Space on a focused button already clicks it.
    const onButton = event.target instanceof HTMLButtonElement;
    if ((event.key === ' ' || (event.key === 'Enter' && !flipped)) && !onButton) {
      event.preventDefault();
      setFlipped((f) => !f);
    } else if (key === 't' && !flipped) {
      event.preventDefault();
      startRecall();
    } else if (key === 'e' && !flipped) {
      event.preventDefault();
      startTeachBack();
    } else if (key === 's') {
      speak((flipped ? back : front)!, locale);
    } else if (key === 'a') {
      askTutor();
    } else if (key === 'h' && card.hint) {
      setHinted(true);
    } else if (flipped && ratings[Number(event.key) - 1]) {
      void rate(ratings[Number(event.key) - 1]![0]);
    }
  };
  useEffect(() => {
    const listener = (event: KeyboardEvent) => keys.current(event);
    document.addEventListener('keydown', listener);
    return () => document.removeEventListener('keydown', listener);
  }, []);

  const total = exam ? (exam.questions?.length ?? 0) : trap ? trap.questions.length : done + (queue?.length ?? 0);
  const passed = exam ? (exam.result ? total : examAnswered) : trap ? trap.at : done;
  const title = exam ? 'exam.title' : trap ? 'trap.title' : sprint ? 'exam.sprintTitle' : practice ? 'review.practiceTitle' : 'app.review';
  const lessonTitle =
    props.explainerTitle ??
    (props.explainerId
      ? (queue?.find((c) => c.explainerTitle)?.explainerTitle ??
        offer.find((c) => c.explainerTitle)?.explainerTitle ??
        missedCards.find((c) => c.explainerTitle)?.explainerTitle ??
        paper?.find((q) => q.explainerTitle)?.explainerTitle ??
        undefined)
      : undefined);
  const scopeParts = [props.subjectName ?? props.subjectSlug, props.topicName, lessonTitle].filter(
    (part, i, arr): part is string => Boolean(part) && arr.indexOf(part) === i,
  );
  const baseScopeLabel =
    scopeParts.length > 0
      ? scopeParts.join(' · ')
      : props.explainerId
        ? t('kind.lesson')
        : props.topicId
          ? t('nav.topic')
          : t('nav.all');
  const scopeLabel = readiness
    ? `${baseScopeLabel} · ${examCountdownText(readiness.daysRemaining)} · ${t('exam.readiness', { value: readiness.readinessPct })}`
    : baseScopeLabel;
  const rtl = document.documentElement.dir === 'rtl';

  return (
    <section ref={root} class="review" aria-label={t('review.label')} tabIndex={-1}>
      <header class="review-head">
        <div class="review-heading">
          <h1>{t(title)}</h1>
          <p class="review-scope" dir="auto">
            {scopeLabel}
          </p>
        </div>
        {total > 0 && (
          <Progress
            value={(passed / total) * 100}
            label={exam || trap ? t(title) : t('review.progress', { done, total })}
          />
        )}
        {total > 0 && (
          <span class="review-count">
            {passed} / {total}
          </span>
        )}
        <div class="review-head-actions">
          {!trap && !exam && !practice && !sprint && !cleared && sprintOffer.length > 0 && (
            <button type="button" class="button small sprint-open" onClick={startSprint}>
              {t('exam.sprintOpen', { n: sprintOffer.length })}
            </button>
          )}
          {!trap && !exam && !practice && !cleared && offer.length > 0 && (
            <button type="button" class="button small practice-open" onClick={startPractice}>
              {t('review.fadingOpen', { n: offer.length })}
            </button>
          )}
          {!trap && !exam && traps.length > 0 && (
            <button type="button" class="button small trap-open" onClick={() => startTraps(false)}>
              {t('trap.open', { n: traps.length })}
            </button>
          )}
          {props.pendingLesson && (
            <button
              type="button"
              class="badge due review-pill review-open-lesson"
              onClick={() =>
                props.onOpenPendingLesson
                  ? props.onOpenPendingLesson(props.pendingLesson!)
                  : props.onOpenExplainer(props.pendingLesson!.idOrSlug, props.pendingLesson!.version)
              }
            >
              <Icon name="link" size={13} />
              {t('review.openLesson')}
            </button>
          )}
          <button type="button" class="button ghost" onClick={props.onExit}>
            {t('review.end')}
            <kbd>Esc</kbd>
          </button>
        </div>
      </header>

      {exam?.result ? (
        <div class="deck exam-result">
          <h2 role="status">{t('exam.score', { correct: exam.result.correct, total: exam.result.total })}</h2>
          <ul class="exam-topics" aria-label={t('exam.topics')}>
            {exam.result.topics.map((topic, i) => (
              <li key={i}>
                <span dir="auto">{topic.name}</span>
                <Progress value={(topic.correct / topic.total) * 100} label={topic.name} />
                <span class="review-count">
                  {topic.correct} / {topic.total}
                </span>
              </li>
            ))}
          </ul>
          <ul class="exam-misses">
            {exam.result.misses.map((miss) => (
              <li key={miss.id}>
                <Markdown text={miss.prompt || miss.concept} />
                {miss.picked && (
                  <p class="exam-picked" dir="auto">
                    {t('exam.youPicked', { choice: miss.picked })}
                  </p>
                )}
                <div class="deck-meta">
                  <button type="button" class="link" onClick={() => props.onOpenExplainer(miss.explainerId)}>
                    <Icon name="link" size={13} />
                    {t('review.openSource')}
                  </button>
                  <button type="button" class="link" onClick={() => repairMiss(miss)}>
                    {t('trap.counter', { tutor: props.tutorName })}
                  </button>
                </div>
              </li>
            ))}
          </ul>
          <div class="rating-bar">
            <button type="button" class="button" onClick={() => setAttempt((n) => n + 1)}>
              {t('exam.again')}
            </button>
            <button type="button" class={`button ${examDrill.length ? '' : 'primary'}`} onClick={props.onExit}>
              {t('trap.done')}
            </button>
            {props.onStartLesson && repairTopics.length > 0 && (
              <button type="button" class="button" onClick={repairLesson}>
                {t('exam.repair')}
              </button>
            )}
            <button
              type="button"
              class="button exam-build-cheatsheet"
              disabled={buildingCheatsheet}
              onClick={() => void buildExamCheatsheet()}
            >
              <Icon name="cheatsheet" size={14} />
              {t(buildingCheatsheet ? 'library.buildingCheatsheet' : 'library.buildCheatsheet')}
            </button>
            {examDrill.length > 0 && (
              <button type="button" class="button primary" onClick={drillExam}>
                {tn('review.drillMissed', examDrill.length)}
              </button>
            )}
          </div>
        </div>
      ) : exam?.error ? (
        <EmptyState title={t('exam.loadFailed')}>
          <p>{exam.error}</p>
          <button type="button" class="button" onClick={() => setAttempt((n) => n + 1)}>
            {t('common.tryAgain')}
          </button>
        </EmptyState>
      ) : exam && !paper ? (
        <div class="board-loading" role="status">
          {t('exam.gathering')}
        </div>
      ) : exam && !item ? (
        <EmptyState title={t('exam.empty')}>
          {props.onStartLesson && (
            <button type="button" class="button primary" onClick={writeExam}>
              {t('exam.write')}
            </button>
          )}
          {props.onStartLesson && props.subjectName && !props.topicId && (
            <UncoveredUnits subjectName={props.subjectName} revision={props.revision ?? 0} onStartLesson={props.onStartLesson} />
          )}
          <button type="button" class={`button ${props.onStartLesson ? '' : 'primary'}`} onClick={props.onExit}>
            {t('trap.done')}
          </button>
        </EmptyState>
      ) : exam && item ? (
        <div class="deck trap">
          <ol class="exam-dots" aria-label={t('exam.questions')}>
            {paper!.map((q, i) => {
              const picked = exam.picks[q.id] !== undefined;
              const name = t(picked ? 'exam.dotAnswered' : 'exam.dotOpen', { n: i + 1 });
              return (
                <li key={q.id}>
                  <button
                    type="button"
                    class={picked ? 'exam-dot is-answered' : 'exam-dot'}
                    aria-current={i === exam.at ? 'step' : undefined}
                    aria-label={name}
                    title={name}
                    onClick={() => goExam(i)}
                  >
                    <span>{i + 1}</span>
                  </button>
                </li>
              );
            })}
          </ol>
          {item.prompt ? (
            <div class="trap-concept" dir="auto">
              <Markdown text={item.prompt} />
            </div>
          ) : (
            <>
              <h2 class="trap-concept" dir="auto">
                {item.concept}
              </h2>
              <p class="trap-ask">{t('trap.ask')}</p>
            </>
          )}
          <ol class="trap-options">
            {item.options.map((option, i) => (
              <li key={`${item.id}-${i}`}>
                <button
                  type="button"
                  class={`trap-option ${exam.picks[item.id] === option ? 'is-picked' : ''}`}
                  aria-pressed={exam.picks[item.id] === option}
                  disabled={saving}
                  onClick={() => pickExam(i)}
                >
                  <kbd>{i + 1}</kbd>
                  <Markdown text={option} />
                </button>
              </li>
            ))}
          </ol>
          <div class="rating-bar">
            {exam.at > 0 && (
              <button type="button" class="button" onClick={() => goExam(exam.at - 1)}>
                {t('exam.back')} <kbd>{rtl ? '→' : '←'}</kbd>
              </button>
            )}
            {!lastItem && (
              <button type="button" class="button" onClick={() => goExam(exam.at + 1)}>
                {t('trap.next')} <kbd>{rtl ? '←' : '→'}</kbd>
              </button>
            )}
            {examAnswered === paper!.length ? (
              <button type="button" class="button primary" disabled={saving} onClick={() => void finishExam()}>
                {t('exam.finish')} <kbd>Enter</kbd>
              </button>
            ) : (
              lastItem &&
              unanswered !== exam.at && (
                <button type="button" class="button primary" onClick={() => goExam(unanswered)}>
                  {t('exam.nextOpen')}
                </button>
              )
            )}
          </div>
        </div>
      ) : trap && question ? (
        <div class="deck trap">
          <h2 class="trap-concept" dir="auto">
            {question.concept}
          </h2>
          <p class="trap-ask">{t('trap.ask')}</p>
          <ol class="trap-options">
            {question.options.map((option, i) => (
              <li key={`${question.misconceptionId}-${i}`}>
                <button
                  type="button"
                  class={`trap-option ${answered === i ? (i === question.correctIndex ? 'is-right' : 'is-wrong') : ''}`}
                  disabled={answered !== null || saving}
                  onClick={() => void pickTrap(i)}
                >
                  <kbd>{i + 1}</kbd>
                  <Markdown text={option.text} />
                </button>
              </li>
            ))}
          </ol>
          <div class="deck-meta">
            <button type="button" class="link" onClick={() => props.onOpenExplainer(question.explainerId)}>
              <Icon name="link" size={13} />
              {t('review.openSource')}
            </button>
          </div>
          <p class="trap-verdict" role="status">
            {answered !== null &&
              t(answered === question.correctIndex ? 'trap.right' : question.options[answered]!.isTrap ? 'trap.caught' : 'trap.wrong')}
          </p>
          {answered !== null && (
            <div class="rating-bar">
              {answered !== question.correctIndex && (
                <button type="button" class="button" onClick={askCounterexample}>
                  {t('trap.counter', { tutor: props.tutorName })}
                </button>
              )}
              <button type="button" class="button primary" onClick={nextTrap}>
                {t('trap.next')}
              </button>
            </div>
          )}
        </div>
      ) : trap ? (
        <div class="celebrate" role="status">
          <h2>{t('trap.summary', { cleared: trap.cleared, total })}</h2>
          <div class="row">
            {trap.direct ? (
              <>
                <button type="button" class="button primary" onClick={props.onExit}>
                  {t('trap.done')}
                </button>
                {!!queue?.length && (
                  <button type="button" class="button" onClick={() => setTrap(null)}>
                    {t('trap.cards')}
                  </button>
                )}
              </>
            ) : (
              <button type="button" class="button primary" onClick={() => setTrap(null)}>
                {t('trap.back')}
              </button>
            )}
          </div>
        </div>
      ) : error ? (
        <EmptyState title={t('review.loadFailed')}>
          <p>{error}</p>
          <button type="button" class="button" onClick={() => setAttempt((n) => n + 1)}>
            {t('common.tryAgain')}
          </button>
        </EmptyState>
      ) : queue === null || wantPractice || wantSprint ? (
        <div class="board-loading" role="status">
          {t('review.gathering')}
        </div>
      ) : !card ? (
        <div class="celebrate" role="status">
          <svg viewBox="0 0 200 140" width="200" height="140" aria-hidden="true">
            <path class="chalk-stroke" pathLength={1} d="M56 70c14 10 22 20 29 31 15-31 38-58 70-74" />
            <path class="chalk-stroke late" pathLength={1} d="M28 126c48-9 101-9 146-2" />
            <path class="chalk-dust" d="M34 38v12M28 44h12M171 74v10M166 79h10M44 98v6M41 101h6" />
          </svg>
          <h2>{t(sprint ? 'exam.sprintDone' : practice ? 'review.practiceDone' : done > 0 ? 'review.clear' : 'review.nothingDue')}</h2>
          <p>
            {done > 0
              ? lapses
                ? t('review.doneLapses', { cards: tn('count.card', done), lapses: tn('count.lapse', lapses) })
                : t('review.doneClean', { cards: tn('count.card', done) })
              : t('review.resting')}
          </p>
          <div class="row">
            {!practice && !sprint && sprintOffer.length > 0 && (
              <button type="button" class="button primary sprint-start" onClick={startSprint}>
                {t('exam.sprintStart')}
              </button>
            )}
            {!practice && !sprint && offer.length > 0 && (
              <button type="button" class={`button ${sprintOffer.length > 0 ? '' : 'primary'}`} onClick={startPractice}>
                {t('review.practice')}
              </button>
            )}
            <button type="button" class={`button ${!practice && !sprint && (offer.length > 0 || sprintOffer.length > 0) ? '' : 'primary'}`} onClick={props.onExit}>
              {t('review.back')}
            </button>
            {lapses > 0 && missedCards.length > 0 && (
              <button type="button" class="button" onClick={drillMissed}>
                {tn('review.drillMissed', missedCards.length)}
              </button>
            )}
            {done > 0 && (
              <button type="button" class="button" onClick={() => setAttempt((n) => n + 1)}>
                {t('review.more')}
              </button>
            )}
          </div>
          {sprint && props.onStartLesson && props.subjectName && !props.topicId && (
            <UncoveredUnits subjectName={props.subjectName} revision={props.revision ?? 0} onStartLesson={props.onStartLesson} />
          )}
        </div>
      ) : (
        <div class="deck">
          <div class={flipped && answerToCheck ? 'card-stage has-check' : 'card-stage'}>
            <button
              type="button"
              key={card.id}
              class={`flashcard ${flipped ? 'flipped' : ''}`}
              aria-label={flipped ? t('review.answerSide') : t('review.questionSide')}
              onClick={() => setFlipped(!flipped)}
            >
              <span class="face front" aria-hidden={flipped}>
                <Markdown text={front!} />
                {hinted && card.hint && <span class="hint">{card.hint}</span>}
              </span>
              <span class="face back" aria-hidden={!flipped}>
                <Markdown text={back!} />
                {typed.trim() && <RecallCheck typed={typed} expected={card.back} />}
              </span>
            </button>
            {flipped && answerToCheck && (
              <button type="button" class="button small card-check" onClick={checkExplanation}>
                {t('review.checkMine')}
              </button>
            )}
          </div>
          <div class="deck-meta">
            <button type="button" class="link" onClick={() => props.onOpenExplainer(card.explainerId)}>
              <Icon name="link" size={13} />
              {card.explainerTitle ?? t('review.openSource')}
            </button>
            {sprint && (card as Partial<PreExamSprintItem>).pulledForward && (
              <span class="sprint-pulled">{t('exam.pulledForward')}</span>
            )}
            {cardMisses < 2 && (
              <button type="button" class="link" onClick={askTutor}>
                {t('review.askTutor', { tutor: props.tutorName })} <kbd>A</kbd>
              </button>
            )}
            <button type="button" class="link" onClick={() => speak((flipped ? back : front)!, locale)}>
              {t('review.speak')} <kbd>S</kbd>
            </button>
            {!recalling && !teachingBack && !(flipped && answerToCheck) && (
              <button type="button" class="link" onClick={checkExplanation}>
                {t('review.checkMine')}
              </button>
            )}
            {card.hint && !flipped && !hinted && (
              <button type="button" class="link" onClick={() => setHinted(true)}>
                {t('review.showHint')} <kbd>H</kbd>
              </button>
            )}
          </div>
          {cardMisses >= 2 && (
            <div class="review-rescue" role="status">
              <span class="review-rescue-note">
                {t('review.stuckNudge', { n: cardMisses })}
                {card.hint ? ` · ${card.hint}` : ''}
              </span>
              <button type="button" class="link" onClick={askTutor}>
                {t('review.askTutorHook', { tutor: props.tutorName })} <kbd>A</kbd>
              </button>
            </div>
          )}
          {activeRound && (
            <div class={`teach-back-status ${activeRound.status === 'settled' ? 'is-settled' : ''}`} role="status" aria-live="polite">
              <span>
                {activeRound.status === 'active'
                  ? t('teachBack.roundActive')
                  : [
                      typeof activeRound.masteryScore === 'number'
                        ? t('common.mastery', { value: Math.round(activeRound.masteryScore * 100) })
                        : null,
                      activeRound.clearedCount ? tn('teachBack.cleared', activeRound.clearedCount) : null,
                      activeRound.detectedCount ? tn('teachBack.logged', activeRound.detectedCount) : null,
                    ]
                      .filter(Boolean)
                      .join(' · ') || t('teachBack.roundDone')}
              </span>
            </div>
          )}
          {flipped ? (
            <div class="rating-bar" role="group" aria-label={t('review.howWell')}>
              {ratings.map(([rating, label], i) => (
                <button key={rating} type="button" class={`rate rate-${rating}`} disabled={saving} onClick={() => void rate(rating)}>
                  <kbd>{i + 1}</kbd>
                  {t(label)}
                  {!practice && <span class="rate-next">· {intervalLabel(sm2Interval(card, rating), rating)}</span>}
                </button>
              ))}
            </div>
          ) : teachingBack ? (
            <form
              class="rating-bar recall-bar teach-back-bar"
              onSubmit={(event) => {
                event.preventDefault();
                submitTeachBack();
              }}
            >
              <input
                class="input"
                autoFocus
                dir="auto"
                value={typed}
                placeholder={t('teachBack.cardPlaceholder')}
                aria-label={t('teachBack.cardPlaceholder')}
                onInput={(event) => setDraft({ id: card.id, text: (event.target as HTMLInputElement).value, mode: 'teach' })}
              />
              {voice.supported && (
                <button
                  type="button"
                  class={`button ghost ${voice.listening ? 'mic-active' : ''}`}
                  aria-pressed={voice.listening}
                  onClick={toggleMic}
                >
                  <Icon name="mic" size={15} />
                  {voice.listening ? t('chat.micStop') : t('chat.mic')}
                </button>
              )}
              <button type="submit" class="button primary teach-back-send" disabled={!typed.trim()}>
                {t('teachBack.submit')}
              </button>
              <button
                type="button"
                class="button"
                onClick={() => {
                  voice.stop();
                  setFlipped(true);
                }}
              >
                {t('review.showAnswer')}
              </button>
            </form>
          ) : recalling ? (
            <form
              class="rating-bar recall-bar has-check"
              onSubmit={(event) => {
                event.preventDefault();
                setFlipped(true);
              }}
            >
              <input
                class="input"
                // biome-ignore lint/a11y/noAutofocus: typing is the point of pressing T
                autoFocus
                value={typed}
                placeholder={t('review.recall')}
                aria-label={t('review.recall')}
                onInput={(event) => setDraft({ id: card.id, text: (event.target as HTMLInputElement).value, mode: 'type' })}
              />
              {voice.supported && (
                <button
                  type="button"
                  class={`button ghost ${voice.listening ? 'mic-active' : ''}`}
                  aria-pressed={voice.listening}
                  onClick={toggleMic}
                >
                  <Icon name="mic" size={15} />
                  {voice.listening ? t('chat.micStop') : t('chat.mic')}
                </button>
              )}
              <button type="button" class="button" disabled={!typed.trim()} onClick={checkExplanation}>
                {t('review.checkMine')}
              </button>
              <button type="submit" class="button primary" onClick={voice.stop}>
                {t('review.showAnswer')}
              </button>
            </form>
          ) : (
            <div class="rating-bar reveal-bar">
              <button type="button" class="button primary wide" onClick={() => setFlipped(true)}>
                {t('review.showAnswer')}
                <kbd>Space</kbd>
              </button>
              <button type="button" class="button" onClick={startRecall}>
                {t('review.typeAnswer')}
                <kbd>T</kbd>
              </button>
              <button type="button" class="button teach-back-open" onClick={startTeachBack}>
                <Icon name="mic" size={14} />
                {t('teachBack.action')}
                <kbd>E</kbd>
              </button>
            </div>
          )}
          <p class="next-review" aria-live="polite">
            {next}
            {lastUndo && (
              <>
                {next ? ' · ' : ''}
                <button type="button" class="link review-undo" disabled={saving} onClick={() => void undo()}>
                  {t('review.undo')} <kbd>Z</kbd>
                </button>
              </>
            )}
          </p>
        </div>
      )}
    </section>
  );
}
