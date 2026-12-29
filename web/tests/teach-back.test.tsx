// @vitest-environment jsdom
// Critical paths: Teach-Back in ExplainerStage (post-quiz + lesson actions menu) and ReviewDeck
// (all flashcards before flip with voice/text dictation, never leaking the answer, and syncing
// log_mastery + resolve_misconception back into deck state).
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const call = vi.hoisted(() => vi.fn());
const tutorListeners = vi.hoisted(() => new Set<(raw: unknown) => void>());

vi.mock('../src/api', async (orig) => ({
  ...(await orig<typeof import('../src/api')>()),
  call,
  getCastStatus: () => Promise.resolve(null),
  subscribeEvents: (handlers: { tutorEvent?: (raw: unknown) => void }) => {
    if (handlers.tutorEvent) tutorListeners.add(handlers.tutorEvent);
    return () => {
      if (handlers.tutorEvent) tutorListeners.delete(handlers.tutorEvent);
    };
  },
}));
vi.mock('../src/lib/telemetry', () => ({ installErrorReporting: () => () => {}, reportExplainer: () => {} }));

import { App } from '../src/app';
import { ChatPane } from '../src/components/ChatPane';
import { ExplainerStage } from '../src/components/ExplainerStage';
import { ReviewDeck } from '../src/components/ReviewDeck';
import { setLocale } from '../src/i18n';
import type { ExplainerDetail, Flashcard } from '../src/types';

let root: HTMLElement;
beforeEach(() => {
  setLocale('en');
  tutorListeners.clear();
  Element.prototype.scrollTo = vi.fn() as never;
  (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__ = {};
  root = document.body.appendChild(document.createElement('div'));
  call.mockReset();
});

afterEach(() => {
  render(null, root);
  root.remove();
  delete (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__;
  vi.useRealTimers();
});

const flush = (ms = 60) => act(async () => void (await new Promise((r) => setTimeout(r, ms))));

const makeDetail = (over: Partial<ExplainerDetail> = {}): ExplainerDetail =>
  ({
    id: 'e1',
    slug: 'optics',
    title: 'Refraction',
    kind: 'lesson',
    difficulty: 'intermediate',
    summary: '',
    subjectId: null,
    subjectName: null,
    subjectColor: null,
    topicId: null,
    topicName: null,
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
    ...over,
  }) as unknown as ExplainerDetail;

const makeCard = (over: Partial<Flashcard> = {}): Flashcard => ({
  id: 'c1',
  explainerId: 'e1',
  explainerTitle: 'Refraction',
  front: 'Why does light bend in water?',
  back: 'Because its speed drops in a denser medium.',
  hint: null,
  easeFactor: 2.5,
  intervalDays: 1,
  repetitions: 1,
  lapses: 0,
  dueAt: 0,
  lastReviewedAt: null,
  ...over,
});

describe('ExplainerStage Teach-Back', () => {
  it('exposes Teach it back in buildPostQuizAction and lesson actions menu to launch voice-or-text round', async () => {
    vi.useFakeTimers();
    const snaps = [
      { seq: 1, text: 'light slows down', final: false, state: 'listening', error: '' },
      { seq: 2, text: 'light slows down when entering water', final: true, state: 'ended', error: '' },
    ];
    const detail = makeDetail({ dueCards: 0, links: [] });
    call.mockImplementation(async (cmd: string) => {
      if (cmd === 'open_explainer_showing') return { token: 't', explainer: detail, url: 'about:blank' };
      if (cmd === 'list_open_misconceptions') return [];
      if (cmd === 'cast_speech_status') return { available: true };
      if (cmd === 'voice_dictation_start') return { started: true };
      if (cmd === 'voice_dictation_poll') return snaps.shift() ?? snaps[0];
      if (cmd === 'explainer_action') return { recorded: true };
      return {};
    });

    const onRepair = vi.fn();
    render(
      <ExplainerStage
        target={{ idOrSlug: 'e1' }}
        theme="light"
        skin="classic"
        subjects={[]}
        libraryRevision={0}
        focus={false}
        tutorName="Qwen"
        onToggleFocus={() => {}}
        onClose={() => {}}
        onLoaded={() => {}}
        onFilter={() => {}}
        onLibraryChanged={() => {}}
        onAskTutor={() => {}}
        onRepair={onRepair}
        onOpenLink={() => {}}
        onReview={() => {}}
        onShortcut={() => {}}
      />,
      root,
    );
    await act(async () => void (await vi.advanceTimersByTimeAsync(60)));

    // Connect frame and submit quiz >=70% with no traps/cards/nextLink -> Teach it back primary CTA.
    const iframe = root.querySelector('iframe')!;
    let port: MessagePort | null = null;
    const frameWin = {
      postMessage: (_d: unknown, _t: string, ports?: MessagePort[]) => {
        if (ports?.[0]) port = ports[0];
      },
    };
    Object.defineProperty(iframe, 'contentWindow', { value: frameWin, configurable: true });
    window.dispatchEvent(
      new MessageEvent('message', { source: frameWin as unknown as Window, data: { type: 'didactum:hello', explainerId: 'e1' } }),
    );
    await act(async () => {
      port!.postMessage({
        type: 'didactum:action',
        requestId: 'q-1',
        envelope: { name: 'quiz_submit', payload: { kind: 'quiz_submit', score: 0.9, correctCount: 9, totalCount: 10, missedConcepts: ['Snell law'] } },
      });
      await vi.advanceTimersByTimeAsync(60);
    });

    const postQuizBtn = root.querySelector<HTMLButtonElement>('.stage-quiz-cta')!;
    expect(postQuizBtn.textContent).toBe('Teach it back');
    await act(async () => void postQuizBtn.click());
    await act(async () => void (await vi.advanceTimersByTimeAsync(60)));

    // Inline Teach-Back bar opens with Mic dictation support.
    const micBtn = root.querySelector<HTMLButtonElement>('.stage-teach-back-mic')!;
    expect(micBtn).not.toBeNull();
    await act(async () => void micBtn.click());
    await act(async () => void (await vi.advanceTimersByTimeAsync(500)));
    expect(root.querySelector<HTMLInputElement>('.stage-teach-back input')!.value).toBe('light slows down when entering water');

    await act(async () => void root.querySelector<HTMLButtonElement>('.stage-teach-back-submit')!.click());
    expect(onRepair).toHaveBeenCalledTimes(1);
    const [prompt, sentDetail] = onRepair.mock.calls[0]!;
    expect(prompt).toMatch(/^\/teach-back /);
    expect(prompt).toContain('Snell law');
    expect(prompt).toContain('light slows down when entering water');
    expect(sentDetail).toMatchObject({ id: 'e1' });

    // Lesson actions menu also exposes Teach it back for a written round anytime.
    onRepair.mockClear();
    await act(async () => void root.querySelector<HTMLButtonElement>('.organize-toggle')!.click());
    const menuBtn = root.querySelector<HTMLButtonElement>('.lesson-menu .lesson-teach-back')!;
    expect(menuBtn.textContent).toContain('Teach it back');
    await act(async () => void menuBtn.click());
    const input = root.querySelector<HTMLInputElement>('.stage-teach-back input')!;
    await act(async () => {
      input.value = 'wavefront pivots at the boundary';
      input.dispatchEvent(new Event('input', { bubbles: true }));
    });
    await act(async () => void root.querySelector<HTMLButtonElement>('.stage-teach-back-submit')!.click());
    expect(onRepair).toHaveBeenCalledWith(
      expect.stringContaining('/teach-back '),
      expect.objectContaining({ id: 'e1' }),
      '',
    );
    expect(onRepair.mock.calls[0]![0]).toContain('wavefront pivots at the boundary');
  });
});

describe('ReviewDeck Teach-Back and misconception wiring', () => {
  it('enables Teach it back on all flashcards before flip with voice/text dictation without leaking the answer', async () => {
    vi.useFakeTimers();
    const snaps = [
      { seq: 1, text: 'the wave slows', final: false, state: 'listening', error: '' },
      { seq: 2, text: 'the wave slows in water', final: true, state: 'ended', error: '' },
    ];
    const card = makeCard();
    call.mockImplementation(async (cmd: string) => {
      if (cmd === 'list_due_flashcards') return [card];
      if (cmd === 'cast_speech_status') return { available: true };
      if (cmd === 'voice_dictation_start') return { started: true };
      if (cmd === 'voice_dictation_poll') return snaps.shift() ?? snaps[0];
      return [];
    });

    const onAskTutor = vi.fn();
    render(
      <ReviewDeck explainerId="e1" tutorName="Qwen" onExit={() => {}} onOpenExplainer={() => {}} onAskTutor={onAskTutor} onRated={() => {}} />,
      root,
    );
    await act(async () => void (await vi.advanceTimersByTimeAsync(80)));

    // Before flip, both Type answer and Teach it back sit in .reveal-bar on a regular SM-2 card.
    expect(root.querySelector('.reveal-bar')!.textContent).toContain('Type answer');
    const tbBtn = root.querySelector<HTMLButtonElement>('.reveal-bar .teach-back-open')!;
    expect(tbBtn.textContent).toContain('Teach it back');

    await act(async () => void tbBtn.click());
    await act(async () => void (await vi.advanceTimersByTimeAsync(40)));
    expect(root.querySelector('.flashcard.flipped')).toBeNull();

    const micBtn = root.querySelector<HTMLButtonElement>('.teach-back-bar button[aria-pressed]')!;
    await act(async () => void micBtn.click());
    await act(async () => void (await vi.advanceTimersByTimeAsync(500)));

    expect(root.querySelector<HTMLInputElement>('.teach-back-bar input')!.value).toBe('the wave slows in water');
    await act(async () => void root.querySelector<HTMLButtonElement>('.teach-back-send')!.click());

    expect(onAskTutor).toHaveBeenCalledTimes(1);
    const [sentCard, prompt] = onAskTutor.mock.calls[0]!;
    expect(sentCard.id).toBe('c1');
    expect(prompt).toMatch(/^\/teach-back /);
    expect(prompt).toContain('Why does light bend in water?');
    expect(prompt).toContain('the wave slows in water');
    expect(prompt).not.toContain('denser medium');
    expect(root.querySelector('.teach-back-status')!.textContent).toContain('Teach-Back round in progress');
  });

  it('syncs log_mastery and resolve_misconception back into deck state and settles post-round summary', async () => {
    const card = makeCard({ front: 'Refraction', back: 'Light slows down' });
    let traps = [
      {
        misconceptionId: 'm-1',
        explainerId: 'e1',
        concept: 'Refraction',
        options: [
          { text: 'Light speeds up', isTrap: true },
          { text: 'Light slows down', isTrap: false },
        ],
        correctIndex: 1,
      },
    ];
    call.mockImplementation(async (cmd: string, args: Record<string, unknown>) => {
      if (cmd === 'get_app_info') return null;
      if (cmd === 'profiles_list') return { activeProfileId: 'p1', profiles: [] };
      if (cmd === 'app_update_resume') return { conversationId: null };
      if (cmd === 'get_settings') return { onboardingCompleted: true, theme: 'light', skin: 'classic', thinkingEnabled: false };
      if (cmd === 'get_learner_profile') return { configured: true, language: 'en' };
      if (cmd === 'local_engine_status') {
        return { installed: true, running: true, ready: true, loading: false, offlineMode: false, activeModel: 'Qwen4', loadedModels: ['Qwen4'] };
      }
      if (cmd === 'local_engine_models') return [];
      if (cmd === 'list_conversations') return [];
      if (cmd === 'list_subjects_tree') return [];
      if (cmd === 'list_explainers') return [];
      if (cmd === 'get_study_stats') {
        return { totalExplainers: 1, totalSubjects: 1, totalFlashcards: 1, dueFlashcards: 1, averageMastery: 0.85, totalQuizzesTaken: 0 };
      }
      if (cmd === 'list_due_flashcards') return [card];
      if (cmd === 'list_practice_candidates') return [];
      if (cmd === 'forge_trap_exam') return traps;
      if (cmd === 'create_conversation') {
        return { id: 'conv-1', title: 'Study', activeExplainerId: 'e1', messageCount: 0, createdAt: 1, updatedAt: 1 };
      }
      if (cmd === 'send_chat_message') {
        return { userMessage: { id: 'u1', conversationId: 'conv-1', role: 'user', content: args.content, attachments: [], toolCalls: [], createdAt: 1 } };
      }
      if (cmd === 'resolve_misconception') {
        traps = traps.filter((t) => t.misconceptionId !== args.id);
        return {};
      }
      if (cmd === 'rate_flashcard') {
        return {
          card: { ...card, intervalDays: 6, repetitions: 2 },
          prior: {
            cardId: card.id,
            explainerId: 'e1',
            easeFactor: 2.5,
            intervalDays: 1,
            repetitions: 1,
            lapses: 0,
            dueAt: 0,
            lastReviewedAt: null,
            explainerMasteryScore: 0.5,
            explainerLastStudiedAt: null,
          },
        };
      }
      return {};
    });

    render(<App />, root);
    await flush(150);
    await act(() => [...root.querySelectorAll<HTMLButtonElement>('.rail button')].find((b) => b.textContent?.includes('Due Today'))!.click());
    await flush(150);

    expect(root.querySelector('.trap-open')!.textContent).toContain('Trap Check · 1');

    // Launch Teach-Back from the flashcard before flip.
    await act(() => void root.querySelector<HTMLButtonElement>('.teach-back-open')!.click());
    const input = root.querySelector<HTMLInputElement>('.teach-back-bar input')!;
    await act(() => {
      input.value = 'light slows down in denser glass';
      input.dispatchEvent(new Event('input', { bubbles: true }));
    });
    await act(() => void root.querySelector<HTMLButtonElement>('.teach-back-send')!.click());
    await flush();

    // Simulate tutor clearing the misconception and calling log_mastery.
    traps = [];
    await act(async () => {
      for (const fn of tutorListeners) {
        fn({
          conversationId: 'conv-1',
          type: 'tool_finished',
          record: { id: 't1', name: 'log_mastery', ok: true, summary: 'Logged mastery 90%', explainerId: 'e1' },
        });
      }
    });
    await flush(160);

    // Post-round status updates mastery + cleared count, and Trap Check pill updates to reflect cleared state.
    const status = root.querySelector('.teach-back-status.is-settled')!;
    expect(status.textContent).toContain('Mastery 90%');
    expect(status.textContent).toContain('1 misconception cleared');
    expect(root.querySelector('.trap-open')).toBeNull();

    // Restore an open trap for the card's concept and verify rating Good clears it via resolve_misconception.
    traps = [
      {
        misconceptionId: 'm-2',
        explainerId: 'e1',
        concept: 'Refraction',
        options: [
          { text: 'Light speeds up', isTrap: true },
          { text: 'Light slows down', isTrap: false },
        ],
        correctIndex: 1,
      },
    ];
    await act(async () => {
      for (const fn of tutorListeners) {
        fn({ conversationId: 'conv-1', type: 'library_changed' });
      }
    });
    await flush(160);
    expect(root.querySelector('.trap-open')!.textContent).toContain('Trap Check · 1');

    await act(() => void root.querySelector<HTMLButtonElement>('.reveal-bar .button.primary')!.click());
    await act(() => void root.querySelector<HTMLButtonElement>('.rate-good')!.click());
    await flush();
    expect(call).toHaveBeenCalledWith('resolve_misconception', { id: 'm-2' });
  });

  it('passes fallbackExplainerId in ChatPane without showing an unrequested stage chip', async () => {
    const send = vi.fn();
    render(
      <ChatPane
        chat={{
          messages: [],
          turn: undefined,
          queued: null,
          attachments: [],
          draft: '/teach-back light slows in water',
          conversations: [],
          activeId: 'c1',
          focusRequest: 0,
          setDraft: vi.fn(),
          prefill: vi.fn(),
          send,
          stop: vi.fn(),
          retry: vi.fn(),
          addFiles: vi.fn(),
          removeAttachment: vi.fn(),
        } as never}
        aiReady
        tutorName="Qwen"
        mode="review"
        activeExplainer={null}
        fallbackExplainerId="e1"
        onOpenExplainer={() => {}}
        thinking={false}
        onThinking={() => {}}
      />,
      root,
    );
    expect(root.querySelector('.composer-context')).toBeNull();
    await act(() => void root.querySelector('form')!.dispatchEvent(new Event('submit', { bubbles: true, cancelable: true })));
    expect(send).toHaveBeenCalledWith('/teach-back light slows in water', expect.objectContaining({ activeExplainerId: 'e1' }));
  });
});
