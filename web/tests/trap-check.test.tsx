// @vitest-environment jsdom
// Critical path: a wrong pick in Trap Check neither clears the misconception nor hands over the answer.
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const call = vi.hoisted(() => vi.fn());
const subscribers = vi.hoisted(() => [] as Array<{ tutorEvent?: (e: unknown) => void; libraryChanged?: (p: unknown) => void }>);

vi.mock('../src/api', async (orig) => ({
  ...(await orig<typeof import('../src/api')>()),
  call,
  getCastStatus: () => Promise.resolve(null),
  subscribeEvents: (handlers: { tutorEvent?: (e: unknown) => void; libraryChanged?: (p: unknown) => void }) => {
    subscribers.push(handlers);
    return () => {
      const idx = subscribers.indexOf(handlers);
      if (idx >= 0) subscribers.splice(idx, 1);
    };
  },
}));
vi.mock('../src/lib/telemetry', () => ({ installErrorReporting: () => () => {}, reportExplainer: () => {} }));

import { App } from '../src/app';

import { ReviewDeck } from '../src/components/ReviewDeck';
import { setLocale } from '../src/i18n';

let root: HTMLElement;
beforeEach(() => {
  setLocale('en');
  root = document.body.appendChild(document.createElement('div'));
  call.mockReset();
  subscribers.length = 0;
  Element.prototype.scrollIntoView = vi.fn();
  Element.prototype.scrollTo = vi.fn() as never;
});
afterEach(() => {
  render(null, root);
  root.remove();
});

const flush = () => act(async () => void (await new Promise((r) => setTimeout(r, 50))));
const click = async (text: string) => {
  await act(() => [...root.querySelectorAll('button')].find((b) => b.textContent?.includes(text))!.click());
  await flush();
};

const question = (id: string, trap: string, right: string) => ({
  misconceptionId: id,
  explainerId: 'e1',
  concept: id,
  options: [
    { text: trap, isTrap: true },
    { text: right, isTrap: false },
  ],
  correctIndex: 1,
});

describe('Trap Check', () => {
  it('opens from a lesson, keeps a trap hit open and resolves only a correct pick', async () => {
    call.mockImplementation(async (cmd: string) => {
      if (cmd === 'forge_trap_exam') {
        return [question('m1', 'Heavy falls faster', 'All fall alike'), question('m2', 'Sun circles us', 'We circle it')];
      }
      return cmd === 'resolve_misconception' ? {} : [];
    });
    const onAskTutor = vi.fn();
    const onExit = vi.fn();
    await act(() =>
      void render(
        <ReviewDeck explainerId="e1" trap={1} tutorName="Tutor" onExit={onExit} onOpenExplainer={() => {}} onAskTutor={onAskTutor} onRated={() => {}} />,
        root,
      ),
    );
    await flush();
    await flush();

    await click('Heavy falls faster');
    await click('counterexample');
    expect(onAskTutor.mock.calls[0]![0]).toMatchObject({ explainerId: 'e1' });
    expect(onAskTutor.mock.calls[0]![1]).toContain('Heavy falls faster');
    expect(onAskTutor.mock.calls[0]![1]).not.toContain('All fall alike');
    expect(root.querySelector('.is-right')).toBeNull();
    expect(call.mock.calls.filter(([cmd]) => cmd === 'resolve_misconception')).toEqual([]);

    await click('Next');
    await click('We circle it');
    expect(call.mock.calls.filter(([cmd]) => cmd === 'resolve_misconception').map(([, args]) => args)).toEqual([{ id: 'm2' }]);
    await click('Next');
    expect(root.textContent).toContain('1 of 2 cleared');
    await click('Done');
    expect(onExit).toHaveBeenCalled();
  });

  it('keeps active Trap Check mounted during a tutor repair turn and surfaces inline Open lesson', async () => {
    const lessonDetail = {
      id: 'e1', slug: 'motion', title: 'Motion', tags: [], versions: [], links: [], flashcards: [], recentQuizzes: [],
      store: {}, state: {}, currentVersion: 1, dueCards: 0, masteryScore: 0.4, pinned: false, kind: 'lesson',
    };
    call.mockImplementation(async (cmd: string) => {
      if (cmd === 'profiles_list') return { activeProfileId: 'p1', profiles: [] };
      if (cmd === 'app_update_resume') return { conversationId: null };
      if (cmd === 'get_settings') return { theme: 'dark', offlineMode: false, onboardingCompleted: true };
      if (cmd === 'omlx_status') return { installed: true, running: true, loading: false, offlineMode: false, activeModel: 'm1', loadedModels: ['m1'], lastError: null };
      if (cmd === 'list_conversations') return [{ id: 'conv-1', title: 'Physics', messageCount: 0, createdAt: 1, updatedAt: 1 }];
      if (cmd === 'open_explainer_showing') return { explainer: lessonDetail, url: 'about:blank' };
      if (cmd === 'get_explainer') return lessonDetail;
      if (cmd === 'list_explainers') return [lessonDetail];
      if (cmd === 'get_study_stats') return { totalExplainers: 1, totalSubjects: 0, totalFlashcards: 0, dueFlashcards: 0, averageMastery: 0.4, totalQuizzesTaken: 0 };
      if (cmd === 'list_open_misconceptions') return [{ id: 'm1' }];
      if (cmd === 'forge_trap_exam') return [question('m1', 'Heavy falls faster', 'All fall alike')];
      if (cmd === 'send_chat_message') return { userMessage: { id: 'u1', role: 'user', content: 'trap', attachments: [], toolCalls: [] } };
      if (cmd.startsWith('list_')) return [];
      return {};
    });

    await act(() => void render(<App />, root));
    await flush();
    await act(() => root.querySelector<HTMLButtonElement>('.card .card-open')!.click());
    await flush();
    await flush();
    await click('Trap Check · 1');
    await flush();
    await click('Heavy falls faster');
    await click('counterexample');

    await act(async () => {
      for (const sub of [...subscribers]) {
        sub.tutorEvent?.({ type: 'explainer_updated', conversation_id: 'conv-1', explainer_id: 'e-repair', slug: 'repair', version: 1 });
      }
    });
    await flush();

    // Must remain inside Trap Check with an inline Open lesson action.
    expect(root.querySelector('.trap-concept')?.textContent).toBe('m1');
    expect(root.querySelector('iframe')).toBeNull();
    const openBtn = root.querySelector<HTMLButtonElement>('.review-open-lesson');
    expect(openBtn).not.toBeNull();
    await act(() => openBtn!.click());
    await flush();
    expect(root.querySelector('iframe')).not.toBeNull();
  });
});
