// @vitest-environment jsdom
// Critical paths: every completed study session (review_round, quiz, practice_exam, teach_back)
// reports telemetry_record_study once with a stable sessionId, while empty/aborted views do not.
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const call = vi.hoisted(() => vi.fn());

vi.mock('../src/api', async (orig) => ({
  ...(await orig<typeof import('../src/api')>()),
  call,
  getCastStatus: () => Promise.resolve(null),
  subscribeEvents: () => () => {},
}));
vi.mock('../src/lib/telemetry', () => ({ installErrorReporting: () => () => {}, reportExplainer: () => {} }));

import { ExplainerStage } from '../src/components/ExplainerStage';
import { ReviewDeck } from '../src/components/ReviewDeck';
import { setLocale } from '../src/i18n';
import type { ExplainerDetail, Flashcard } from '../src/types';

let root: HTMLElement;
beforeEach(() => {
  setLocale('en');
  root = document.body.appendChild(document.createElement('div'));
  call.mockReset();
});
afterEach(() => {
  render(null, root);
  root.remove();
});

const flush = () => act(async () => void (await new Promise((r) => setTimeout(r, 50))));
const studyCalls = () => call.mock.calls.filter(([cmd]) => cmd === 'telemetry_record_study').map(([, args]) => args);

const card: Flashcard = {
  id: 'c1',
  explainerId: 'e1',
  explainerTitle: 'Optics',
  front: 'What is Snell law?',
  back: 'n1 sin theta1 = n2 sin theta2',
  hint: null,
  easeFactor: 2.5,
  intervalDays: 1,
  repetitions: 1,
  lapses: 0,
  dueAt: 0,
  lastReviewedAt: null,
};

const detail = {
  id: 'e1',
  slug: 'optics',
  title: 'Optics',
  kind: 'lesson',
  difficulty: 'intermediate',
  summary: '',
  tags: [],
  pinned: false,
  masteryScore: 0.5,
  currentVersion: 1,
  dueCards: 0,
  createdAt: 0,
  updatedAt: 0,
  lastStudiedAt: null,
  state: {},
  stateRevision: 0,
  store: {},
  versions: [{ version: 1, note: '', createdAt: 0 }],
  flashcards: [],
  links: [],
} as unknown as ExplainerDetail;

describe('study session telemetry', () => {
  it('records review_round on completion and skips empty due decks', async () => {
    call.mockResolvedValue([]);
    await act(() => void render(<ReviewDeck explainerId="e1" tutorName="Tutor" onExit={() => {}} onOpenExplainer={() => {}} onAskTutor={() => {}} onRated={() => {}} />, root));
    await flush();
    expect(studyCalls()).toEqual([]);

    render(null, root);
    call.mockImplementation(async (cmd: string) => {
      if (cmd === 'list_due_flashcards') return [card];
      if (cmd === 'rate_flashcard') return { card: { ...card, intervalDays: 6, repetitions: 2 } };
      return [];
    });
    await act(() => void render(<ReviewDeck explainerId="e1" tutorName="Tutor" onExit={() => {}} onOpenExplainer={() => {}} onAskTutor={() => {}} onRated={() => {}} />, root));
    await flush();
    await act(() => void root.querySelector<HTMLButtonElement>('.reveal-bar .button.primary')!.click());
    await act(() => void root.querySelector<HTMLButtonElement>('.rate-good')!.click());
    await flush();
    expect(studyCalls()).toEqual([{ sessionKind: 'review_round', sessionId: expect.any(String) }]);
  });

  it('records quiz and teach_back from ExplainerStage', async () => {
    call.mockImplementation(async (cmd: string) => {
      if (cmd === 'open_explainer_showing') return { token: 't', explainer: detail, url: 'about:blank' };
      if (cmd === 'explainer_action') return { recorded: true };
      return [];
    });
    await act(() => void render(
      <ExplainerStage target={{ idOrSlug: 'e1' }} theme="light" skin="classic" subjects={[]} libraryRevision={0} focus={false} tutorName="Tutor" onToggleFocus={() => {}} onClose={() => {}} onLoaded={() => {}} onFilter={() => {}} onLibraryChanged={() => {}} onAskTutor={() => {}} onRepair={() => {}} onOpenLink={() => {}} onReview={() => {}} onShortcut={() => {}} />,
      root,
    ));
    await flush();

    const iframe = root.querySelector('iframe')!;
    let port: MessagePort | null = null;
    const frameWin = { postMessage: (_d: unknown, _t: string, ports?: MessagePort[]) => { if (ports?.[0]) port = ports[0]; } };
    Object.defineProperty(iframe, 'contentWindow', { value: frameWin, configurable: true });
    window.dispatchEvent(new MessageEvent('message', { source: frameWin as unknown as Window, data: { type: 'didactum:hello', explainerId: 'e1' } }));
    await flush();
    await act(async () => {
      port!.postMessage({ type: 'didactum:action', requestId: 'q1', envelope: { name: 'quiz_submit', payload: { kind: 'quiz_submit', score: 1, correctCount: 4, totalCount: 4, missedConcepts: [] } } });
      await new Promise((r) => setTimeout(r, 40));
    });
    await act(() => void root.querySelector<HTMLButtonElement>('.stage-quiz-cta')!.click());
    const input = root.querySelector<HTMLInputElement>('.stage-teach-back input')!;
    await act(() => { input.value = 'light bends toward normal'; input.dispatchEvent(new Event('input', { bubbles: true })); });
    await act(() => void root.querySelector<HTMLButtonElement>('.stage-teach-back-submit')!.click());
    expect(studyCalls()).toEqual([
      { sessionKind: 'quiz', sessionId: expect.any(String) },
      { sessionKind: 'teach_back', sessionId: expect.any(String) },
    ]);
  });

  it('records practice_exam, trap quiz, and card teach_back in ReviewDeck', async () => {
    call.mockImplementation(async (cmd: string) => {
      if (cmd === 'forge_subject_exam') return [{ id: 'q1', explainerId: 'e1', explainerTitle: 'Optics', concept: 'Snell', prompt: 'q1?', options: ['A', 'B'] }];
      if (cmd === 'submit_subject_exam') return { correct: 1, total: 1, topics: [], misses: [] };
      return [];
    });
    await act(() => void render(<ReviewDeck subjectSlug="physics" exam={1} tutorName="Tutor" onExit={() => {}} onOpenExplainer={() => {}} onAskTutor={() => {}} onRated={() => {}} />, root));
    await flush();
    await act(() => [...root.querySelectorAll('button')].find((b) => b.textContent?.includes('A'))!.click());
    await act(() => [...root.querySelectorAll('button')].find((b) => b.textContent?.includes('Finish exam'))!.click());
    await flush();

    render(null, root);
    call.mockImplementation(async (cmd: string) => {
      if (cmd === 'forge_trap_exam') return [{ misconceptionId: 'm1', explainerId: 'e1', concept: 'Snell', options: [{ text: 'Wrong', isTrap: true }, { text: 'Right', isTrap: false }], correctIndex: 1 }];
      if (cmd === 'list_due_flashcards') return [card];
      return {};
    });
    await act(() => void render(<ReviewDeck explainerId="e1" trap={1} tutorName="Tutor" onExit={() => {}} onOpenExplainer={() => {}} onAskTutor={() => {}} onRated={() => {}} />, root));
    await flush();
    await flush();
    await act(() => [...root.querySelectorAll('button')].find((b) => b.textContent?.includes('Right'))!.click());
    await flush();
    await act(() => [...root.querySelectorAll('button')].find((b) => b.textContent?.includes('Next'))!.click());
    await flush();

    await act(() => [...root.querySelectorAll('button')].find((b) => b.textContent?.includes('Review cards'))!.click());
    await act(() => void root.querySelector<HTMLButtonElement>('.teach-back-open')!.click());
    const input = root.querySelector<HTMLInputElement>('.teach-back-bar input')!;
    await act(() => { input.value = 'wave slows in glass'; input.dispatchEvent(new Event('input', { bubbles: true })); });
    await act(() => void root.querySelector<HTMLButtonElement>('.teach-back-send')!.click());

    expect(studyCalls()).toEqual([
      { sessionKind: 'practice_exam', sessionId: expect.any(String) },
      { sessionKind: 'quiz', sessionId: expect.any(String) },
      { sessionKind: 'teach_back', sessionId: expect.any(String) },
    ]);
  });
});
