// @vitest-environment jsdom
// Critical-path guards for SyllabusModal targetDate, LibraryView study-pulse readiness + sprint launch,
// and ReviewDeck Pre-Exam Sprint mode with pulled-forward post-exam SM-2 cards.
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const call = vi.hoisted(() => vi.fn());
vi.mock('../src/api', () => ({
  call,
  errorText: (e: unknown) => (e instanceof Error ? e.message : String(e)),
  subscribeEvents: () => () => {},
}));

import { LibraryView } from '../src/components/LibraryView';
import { ReviewDeck } from '../src/components/ReviewDeck';
import { SyllabusModal } from '../src/components/SyllabusModal';
import { setLocale } from '../src/i18n';
import type {
  ExplainerSummary,
  PreExamSprintItem,
  Subject,
  Syllabus,
  SyllabusCoverage,
  SyllabusList,
} from '../src/types';

let root: HTMLElement;
beforeEach(() => {
  HTMLDialogElement.prototype.showModal = function () {
    this.setAttribute('open', '');
  };
  HTMLDialogElement.prototype.close = function () {
    this.removeAttribute('open');
  };
  setLocale('en');
  root = document.body.appendChild(document.createElement('div'));
  call.mockReset();
});
afterEach(() => {
  render(null, root);
  root.remove();
});

const flush = () => act(async () => void (await new Promise((r) => setTimeout(r, 120))));
const key = (target: EventTarget, k: string) =>
  act(() => void target.dispatchEvent(new KeyboardEvent('keydown', { key: k, bubbles: true, cancelable: true })));

const TARGET_TS = 1798329599; // 2026-12-26T23:59:59Z

const coverage: SyllabusCoverage = {
  syllabusId: 'std',
  syllabusName: 'Standard Syllabus',
  unitCount: 4,
  coveredCount: 2,
  targetDate: TARGET_TS,
  readiness: {
    targetDate: TARGET_TS,
    daysRemaining: 5,
    readinessPct: 72,
    coveragePct: 50,
    recallPct: 87,
    dueBeforeExam: 1,
    pulledForward: 1,
    sprintCount: 2,
    openTraps: 0,
    uncoveredUnits: 2,
    dailyTarget: 1,
  },
  subjects: [
    {
      name: 'Physics',
      lessonCount: 1,
      avgMastery: 0.8,
      dueCards: 1,
      units: [
        { name: 'Optics & Waves', lessonCount: 1, avgMastery: 0.8, dueCards: 1 },
        { name: 'Mechanics & Motion', lessonCount: 0, avgMastery: 0, dueCards: 0 },
      ],
      uncovered: ['Mechanics & Motion'],
    },
  ],
};

const lesson: ExplainerSummary = {
  id: 'e1',
  slug: 'optics',
  title: 'Optics',
  kind: 'lesson',
  difficulty: 'intermediate',
  summary: 'Refraction and Snell law',
  subjectId: 's1',
  subjectName: 'Physics',
  subjectColor: '#6EE7B7',
  topicId: 't1',
  topicName: 'Optics & Waves',
  tags: [],
  pinned: false,
  masteryScore: 0.8,
  currentVersion: 1,
  dueCards: 1,
  createdAt: 1000,
  updatedAt: 1000,
  lastStudiedAt: null,
};

const sprintCards: PreExamSprintItem[] = [
  {
    id: 'c1',
    explainerId: 'e1',
    explainerTitle: 'Optics',
    front: 'n1 sin(theta1) = ?',
    back: 'n2 sin(theta2)',
    hint: null,
    easeFactor: 2.5,
    intervalDays: 14,
    repetitions: 3,
    lapses: 0,
    dueAt: TARGET_TS + 86400 * 7,
    lastReviewedAt: 1797600000,
    pulledForward: true,
    retrievability: 0.81,
    openTraps: 1,
  },
  {
    id: 'c2',
    explainerId: 'e1',
    explainerTitle: 'Optics',
    front: 'Speed of light in vacuum?',
    back: '3e8 m/s',
    hint: null,
    easeFactor: 2.5,
    intervalDays: 1,
    repetitions: 1,
    lapses: 0,
    dueAt: TARGET_TS - 86400,
    lastReviewedAt: 1797600000,
    pulledForward: false,
    retrievability: 0.89,
    openTraps: 0,
  },
];

describe('Exam-target readiness and Pre-Exam Sprint', () => {
  it('sets and clears targetDate inside SyllabusModal', async () => {
    let targetDate: number | null = null;
    const makeSyllabus = (): Syllabus => ({
      id: 'std',
      name: 'Standard Syllabus',
      isActive: true,
      isBuiltin: true,
      createdAt: 0,
      targetDate,
      subjects: [{ name: 'Physics', code: '', aliases: [], topics: [{ name: 'Optics & Waves', code: '', aliases: [] }] }],
    });
    call.mockImplementation(async (cmd: string, args: Record<string, unknown>) => {
      if (cmd === 'syllabus_list') {
        const list: SyllabusList = {
          syllabi: [{ id: 'std', name: 'Standard Syllabus', isActive: true, isBuiltin: true, createdAt: 0, targetDate, subjectCount: 1, topicCount: 1 }],
          pendingUndoBatchId: null,
        };
        return list;
      }
      if (cmd === 'syllabus_get_active') return makeSyllabus();
      if (cmd === 'syllabus_set_target_date') {
        targetDate = args.targetDate ? TARGET_TS : null;
        return makeSyllabus();
      }
      return {};
    });

    const onLibraryChanged = vi.fn();
    render(<SyllabusModal onClose={() => {}} onLibraryChanged={onLibraryChanged} />, root);
    await flush();

    const input = root.querySelector<HTMLInputElement>('.syllabus-target-date input[type="date"]')!;
    expect(input.value).toBe('');
    input.value = '2026-12-26';
    await act(() => void input.dispatchEvent(new Event('change', { bubbles: true })));
    await flush();

    expect(call).toHaveBeenCalledWith('syllabus_set_target_date', { id: 'std', targetDate: '2026-12-26' });
    expect(root.querySelector<HTMLInputElement>('.syllabus-target-date input[type="date"]')!.value).toBe('2026-12-26');
    expect(root.querySelector('.syllabus-choice')?.textContent).toContain('2026-12-26');
    expect(onLibraryChanged).toHaveBeenCalled();

    const clearBtn = root.querySelector<HTMLButtonElement>('.syllabus-target-date button')!;
    await act(() => void clearBtn.click());
    await flush();
    expect(call).toHaveBeenCalledWith('syllabus_set_target_date', { id: 'std', targetDate: null });
    expect(root.querySelector<HTMLInputElement>('.syllabus-target-date input[type="date"]')!.value).toBe('');
  });

  it('surfaces exam countdown, readiness percentage, and one-click Pre-Exam Sprint launch in LibraryView study-pulse', async () => {
    call.mockImplementation(async (cmd: string) => {
      if (cmd === 'get_syllabus_coverage') return coverage;
      if (cmd === 'list_explainers') return [lesson];
      if (cmd === 'pre_exam_sprint') return sprintCards;
      if (cmd === 'list_open_misconceptions' || cmd === 'list_practice_candidates') return [];
      return {};
    });
    const onReview = vi.fn();
    const onSyllabus = vi.fn();
    const subjects = [{ id: 's1', slug: 'physics', name: 'Physics', color: '#6EE7B7', icon: 'book', sortOrder: 0, explainerCount: 1, topics: [] }] as unknown as Subject[];

    render(
      <LibraryView
        filter={{ view: 'all', subjectId: 's1' }}
        subjects={subjects}
        revision={0}
        onFilter={() => {}}
        onOpen={() => {}}
        onReview={onReview}
        onSyllabus={onSyllabus}
        onStartLesson={() => {}}
        tutorName="Qwen"
      />,
      root,
    );
    await flush();

    const pulse = root.querySelector('.study-pulse')!;
    expect(pulse.textContent).toContain('Exam in 5 days · 72% ready');
    expect(pulse.textContent).toContain('Pre-Exam Sprint · 2');

    await act(() => void pulse.querySelector<HTMLButtonElement>('.pulse-exam')!.click());
    expect(onSyllabus).toHaveBeenCalledTimes(1);

    await act(() => void pulse.querySelector<HTMLButtonElement>('.pulse-sprint')!.click());
    expect(onReview).toHaveBeenCalledWith({
      subjectSlug: 'physics',
      topicId: undefined,
      sprint: expect.any(Number),
    });
  });

  it('runs Pre-Exam Sprint in ReviewDeck, marks pulled-forward cards, and persists SM-2 ratings', async () => {
    call.mockImplementation(async (cmd: string, args: Record<string, unknown>) => {
      if (cmd === 'get_syllabus_coverage') return coverage;
      if (cmd === 'list_due_flashcards') return [sprintCards[1]];
      if (cmd === 'pre_exam_sprint') return sprintCards;
      if (cmd === 'rate_flashcard') {
        const cur = args.cardId === 'c1' ? sprintCards[0] : sprintCards[1];
        return { card: { ...cur, intervalDays: 20, repetitions: cur.repetitions + 1 } };
      }
      return [];
    });
    const onRated = vi.fn();

    render(
      <ReviewDeck
        subjectSlug="physics"
        subjectName="Physics"
        sprint={1}
        tutorName="Qwen"
        onExit={() => {}}
        onOpenExplainer={() => {}}
        onAskTutor={() => {}}
        onRated={onRated}
      />,
      root,
    );
    await flush();

    expect(root.querySelector('.review-head h1')?.textContent).toBe('Pre-Exam Sprint');
    expect(root.querySelector('.review-head .review-scope')?.textContent).toContain('Exam in 5 days · 72% ready');
    expect(root.querySelector('.review-count')?.textContent).toBe('0 / 2');
    expect(root.querySelector('.flashcard .front')?.textContent).toContain('n1 sin(theta1) = ?');
    expect(root.querySelector('.sprint-pulled')?.textContent).toBe('Pulled ahead for exam');

    await key(document, 'Enter');
    await key(document, '3'); // Rate Good -> persists SM-2 review
    await flush();

    expect(call).toHaveBeenCalledWith('rate_flashcard', { cardId: 'c1', rating: 'good' });
    expect(onRated).toHaveBeenCalledWith('c1');
    expect(root.querySelector('.review-count')?.textContent).toBe('1 / 2');
    expect(root.querySelector('.sprint-pulled')).toBeNull();
  });
});
