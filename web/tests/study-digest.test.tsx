// @vitest-environment jsdom
// Critical-path guards for the 7-day study rhythm in LibraryView, inline Weekly Digest drawer in
// LibraryView & ProfileSwitcher, offline HTML digest export, and flashcard session completion logging.
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const call = vi.hoisted(() => vi.fn());
const downloadText = vi.hoisted(() => vi.fn());

vi.mock('../src/api', () => ({
  call,
  errorText: (e: unknown) => (e instanceof Error ? e.message : String(e)),
  subscribeEvents: () => () => {},
}));

vi.mock('../src/lib/files', () => ({
  downloadText,
}));

import { LibraryView } from '../src/components/LibraryView';
import { ProfileSwitcher } from '../src/components/ProfileSwitcher';
import { ReviewDeck } from '../src/components/ReviewDeck';
import { setLocale } from '../src/i18n';
import type { ExplainerSummary, Flashcard, ProfilesState, StudyDigest } from '../src/types';

let root: HTMLElement;
beforeEach(() => {
  setLocale('en');
  HTMLDialogElement.prototype.showModal = function () {
    this.setAttribute('open', '');
  };
  HTMLDialogElement.prototype.close = function () {
    this.removeAttribute('open');
  };
  root = document.body.appendChild(document.createElement('div'));
  call.mockReset();
  downloadText.mockReset();
});
afterEach(() => {
  render(null, root);
  root.remove();
});

const flush = () => act(async () => void (await new Promise((r) => setTimeout(r, 120))));
const key = (target: EventTarget, k: string, init: KeyboardEventInit = {}) =>
  act(() => void target.dispatchEvent(new KeyboardEvent('keydown', { key: k, bubbles: true, cancelable: true, ...init })));

const lesson: ExplainerSummary = {
  id: 'e1',
  slug: 'waves',
  title: 'Wave Mechanics',
  kind: 'lesson',
  difficulty: 'intermediate',
  summary: 'Standing and traveling waves',
  subjectId: 's1',
  subjectName: 'Physics',
  subjectColor: '#6EE7B7',
  topicId: 't1',
  topicName: 'Oscillations',
  tags: [],
  pinned: false,
  masteryScore: 0.85,
  currentVersion: 1,
  dueCards: 1,
  createdAt: 1000,
  updatedAt: 1000,
  lastStudiedAt: 1000,
};

const sampleDigest = (sessions = 4): StudyDigest => ({
  generatedAt: 1_797_681_600,
  week: {
    sessionsCompleted: sessions,
    activeDays: sessions > 0 ? 3 : 0,
    cardsReviewed: 12,
    quizzesPassed: 2,
    misconceptionsCleared: 1,
  },
  month: {
    sessionsCompleted: sessions + 2,
    activeDays: 5,
    cardsReviewed: 24,
    quizzesPassed: 3,
    misconceptionsCleared: 2,
  },
  days: [
    { date: '2026-12-13', sessionsCompleted: 0, cardsReviewed: 0, quizzesPassed: 0, misconceptionsCleared: 0 },
    { date: '2026-12-14', sessionsCompleted: 1, cardsReviewed: 6, quizzesPassed: 0, misconceptionsCleared: 0 },
    { date: '2026-12-15', sessionsCompleted: 0, cardsReviewed: 0, quizzesPassed: 0, misconceptionsCleared: 0 },
    { date: '2026-12-16', sessionsCompleted: 2, cardsReviewed: 6, quizzesPassed: 1, misconceptionsCleared: 0 },
    { date: '2026-12-17', sessionsCompleted: 0, cardsReviewed: 0, quizzesPassed: 0, misconceptionsCleared: 0 },
    { date: '2026-12-18', sessionsCompleted: 0, cardsReviewed: 0, quizzesPassed: 0, misconceptionsCleared: 0 },
    { date: '2026-12-19', sessionsCompleted: 1, cardsReviewed: 0, quizzesPassed: 1, misconceptionsCleared: 1 },
  ],
  subjects: [
    {
      subjectId: 's1',
      subjectName: 'Physics',
      subjectColor: '#6EE7B7',
      lessonCount: 3,
      averageMastery: 0.85,
      sessionsCompleted: 4,
    },
  ],
  repairedMisconceptions: [
    {
      id: 'm1',
      explainerId: 'e1',
      explainerTitle: 'Wave Mechanics',
      subjectName: 'Physics',
      concept: 'Wave speed',
      correction: 'Speed depends on medium, not amplitude',
      resolvedAt: 1_797_681_500,
    },
  ],
  recentSessions: [
    {
      id: 'ss1',
      kind: 'quiz',
      explainerId: 'e1',
      subjectId: 's1',
      subjectName: 'Physics',
      title: 'Wave Mechanics',
      cardsReviewed: 0,
      quizzesPassed: 1,
      misconceptionsCleared: 0,
      score: 0.9,
      durationSecs: 0,
      createdAt: 1_797_681_400,
    },
  ],
});

describe('LibraryView 7-day rhythm & Weekly Digest drawer', () => {
  it('renders 7-day study rhythm in .study-pulse, opens inline Weekly Digest drawer, and exports HTML', async () => {
    const digest = sampleDigest(4);
    call.mockImplementation(async (cmd: string) => {
      if (cmd === 'list_explainers') return [lesson];
      if (cmd === 'get_study_digest') return digest;
      if (cmd === 'export_study_digest_html') return { filename: 'maya-weekly-digest.html', html: '<html>digest</html>' };
      return [];
    });

    render(
      <LibraryView
        filter={{ view: 'all' }}
        subjects={[]}
        revision={0}
        onFilter={() => {}}
        onOpen={() => {}}
        onReview={() => {}}
        onStartLesson={() => {}}
        tutorName="Qwen"
      />,
      root,
    );
    await flush();

    const rhythmBtn = root.querySelector<HTMLButtonElement>('.study-pulse .pulse-rhythm')!;
    expect(rhythmBtn).not.toBeNull();
    expect(rhythmBtn.querySelectorAll('.rhythm-bar').length).toBe(7);
    expect(rhythmBtn.querySelectorAll('.rhythm-bar.is-active').length).toBe(3);
    expect(rhythmBtn.textContent).toContain('3/7d · 4 sessions');
    expect(root.querySelector('#library-weekly-digest')).toBeNull();

    await act(() => void rhythmBtn.click());
    const drawer = root.querySelector('#library-weekly-digest')!;
    expect(drawer).not.toBeNull();
    expect(drawer.textContent).toContain('Weekly Digest');
    expect(drawer.textContent).toContain('Physics');
    expect(drawer.textContent).toContain('Wave speed');
    expect(drawer.textContent).toContain('Speed depends on medium, not amplitude');

    await act(() => void drawer.querySelector<HTMLButtonElement>('.digest-export')!.click());
    await flush();
    expect(call).toHaveBeenCalledWith('export_study_digest_html', { tzOffsetSecs: expect.any(Number) });
    expect(downloadText).toHaveBeenCalledWith('maya-weekly-digest.html', '<html>digest</html>');
  });
});

describe('ProfileSwitcher per-learner Weekly Digest', () => {
  it('opens an inline Weekly Digest drawer for any learner and exports their HTML digest', async () => {
    const profiles: ProfilesState = {
      activeProfileId: 'default',
      profiles: [
        { id: 'default', name: 'Maya', color: '#4f46e5', createdAt: 1, lastUsedAt: 1 },
        { id: 'leo', name: 'Leo', color: '#16a34a', createdAt: 1, lastUsedAt: 1 },
      ],
    };
    const leoDigest = sampleDigest(2);
    call.mockImplementation(async (cmd: string) => {
      if (cmd === 'get_study_digest') return leoDigest;
      if (cmd === 'export_study_digest_html') return { filename: 'leo-weekly-digest.html', html: '<html>leo</html>' };
      return {};
    });

    render(<ProfileSwitcher state={profiles} locked={false} onChange={() => {}} onClose={() => {}} />, root);
    expect(call).not.toHaveBeenCalled();

    const leoDigestBtn = root.querySelector<HTMLButtonElement>('button[aria-label="Open Weekly Digest for Leo"]')!;
    await act(() => void leoDigestBtn.click());
    await flush();

    expect(call).toHaveBeenCalledWith('get_study_digest', { profileId: 'leo', tzOffsetSecs: expect.any(Number) });
    const drawer = root.querySelector('#profile-weekly-digest')!;
    expect(drawer).not.toBeNull();
    expect(drawer.textContent).toContain('Leo · Weekly Digest');

    await act(() => void drawer.querySelector<HTMLButtonElement>('.digest-export')!.click());
    await flush();
    expect(call).toHaveBeenCalledWith('export_study_digest_html', {
      profileId: 'leo',
      tzOffsetSecs: expect.any(Number),
    });
    expect(downloadText).toHaveBeenCalledWith('leo-weekly-digest.html', '<html>leo</html>');
  });
});

describe('ReviewDeck flashcard completion logging', () => {
  it('logs a completed flashcard study session when the final card is rated', async () => {
    const c1: Flashcard = {
      id: 'c1',
      explainerId: 'e1',
      explainerTitle: 'Wave Mechanics',
      front: 'v = ?',
      back: 'fλ',
      hint: null,
      easeFactor: 2.5,
      intervalDays: 0,
      repetitions: 0,
      lapses: 0,
      dueAt: 0,
      lastReviewedAt: null,
    };
    call.mockImplementation(async (cmd: string) => {
      if (cmd === 'list_due_flashcards') return [c1];
      if (cmd === 'rate_flashcard') return { card: { ...c1, repetitions: 1, intervalDays: 1 } };
      return {};
    });

    render(
      <ReviewDeck
        explainerId="e1"
        tutorName="Qwen"
        onExit={() => {}}
        onOpenExplainer={() => {}}
        onAskTutor={() => {}}
        onRated={() => {}}
      />,
      root,
    );
    await flush();

    await key(document, 'Enter');
    await key(document, '3');
    await flush();

    expect(call).toHaveBeenCalledWith(
      'record_study_session',
      expect.objectContaining({
        kind: 'flashcards',
        explainerId: 'e1',
        cardsReviewed: 1,
      }),
    );
  });
});
