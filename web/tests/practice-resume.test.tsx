// @vitest-environment jsdom
// Critical paths: a drill at zero due never pushes a schedule out, and a cold launch reopens the
// learner's chat and lesson.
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

import { App } from '../src/app';
import { BRAND } from '../src/brand.generated';
import { ReviewDeck } from '../src/components/ReviewDeck';
import { setLocale } from '../src/i18n';

let root: HTMLElement;
const stored = new Map<string, string>();
beforeEach(() => {
  setLocale('en');
  stored.clear();
  vi.stubGlobal('localStorage', {
    getItem: (k: string) => stored.get(k) ?? null,
    setItem: (k: string, v: string) => void stored.set(k, v),
    removeItem: (k: string) => void stored.delete(k),
  });
  root = document.body.appendChild(document.createElement('div'));
  call.mockReset();
});
afterEach(() => {
  render(null, root);
  root.remove();
  vi.unstubAllGlobals();
});

const flush = () => act(async () => void (await new Promise((r) => setTimeout(r, 120))));
const press = (k: string) =>
  act(() => void document.dispatchEvent(new KeyboardEvent('keydown', { key: k, bubbles: true, cancelable: true })));
const button = (text: string) => [...root.querySelectorAll('button')].find((b) => b.textContent?.includes(text))!;

const item = (id: string, front: string, missed: boolean) => ({
  id,
  explainerId: 'e1',
  explainerTitle: 'Optics',
  front,
  back: '',
  hint: null,
  easeFactor: 2.5,
  intervalDays: 6,
  repetitions: 2,
  lapses: 1,
  dueAt: 9_999_999_999,
  lastReviewedAt: 1,
  missed,
});

describe('practice with nothing due', () => {
  it('drills missed and lapsed items, recording only a forgotten real card', async () => {
    call.mockImplementation(async (cmd: string) => {
      if (cmd === 'list_due_flashcards') return [];
      if (cmd === 'list_practice_candidates') {
        return [item('missed:e1:refraction', 'refraction', true), item('c1', 'Recalled', false), item('c2', 'Forgot', false)];
      }
      return {};
    });
    await act(() =>
      void render(<ReviewDeck tutorName="Tutor" onExit={() => {}} onOpenExplainer={() => {}} onAskTutor={() => {}} onRated={() => {}} />, root),
    );
    await flush();
    await flush();
    await act(() => button('Practice fading').click());

    for (const rating of ['1', '2']) {
      await press(' ');
      await press(rating);
      await flush();
    }
    // Neither a forgotten concept without a card nor a recalled card is written.
    expect(call.mock.calls.filter(([cmd]) => cmd === 'rate_flashcard')).toEqual([]);
    await press(' ');
    await press('1');
    await flush();
    expect(call.mock.calls.filter(([cmd]) => cmd === 'rate_flashcard').map(([, args]) => args)).toEqual([
      { cardId: 'c2', rating: 'again' },
    ]);
  });
});

describe('cold launch', () => {
  it('reopens the last chat and lesson for this learner', async () => {
    const key = `${BRAND.STORAGE_KEY_PREFIX}session:p1`;
    const saved = JSON.stringify({ conversationId: 'conv-1', explainerId: 'optics', draft: 'why' });
    stored.set(key, saved);
    call.mockImplementation(async (cmd: string) => {
      if (cmd === 'profiles_list') return { activeProfileId: 'p1', profiles: [] };
      if (cmd === 'app_update_resume') return { conversationId: null };
      if (cmd === 'list_conversations') return [{ id: 'conv-1', title: 'Optics chat', messageCount: 0, createdAt: 1, updatedAt: 1 }];
      if (cmd === 'list_messages' || cmd === 'list_subjects_tree' || cmd === 'list_explainers') return [];
      if (cmd === 'get_explainer') return { id: 'e1', slug: 'optics', title: 'Optics', tags: [], versions: [], links: [], flashcards: [], recentQuizzes: [], store: {}, state: {}, currentVersion: 1 };
      throw new Error(`unmocked ${cmd}`);
    });
    await act(() => void render(<App />, root));
    await flush();
    await flush();

    expect(call).toHaveBeenCalledWith('list_messages', { conversationId: 'conv-1' });
    expect(call).toHaveBeenCalledWith('get_explainer', expect.objectContaining({ idOrSlug: 'optics' }));
    expect(JSON.parse(stored.get(key)!)).toEqual(JSON.parse(saved));
  });
});

const due = (id: string, front: string, back: string) => ({ ...item(id, front, false), back });
const lessonDetail = {
  id: 'e1', slug: 'optics', title: 'Optics', tags: [], versions: [], links: [], flashcards: [], recentQuizzes: [],
  store: {}, state: {}, currentVersion: 1, dueCards: 2, masteryScore: 0.4, pinned: false, kind: 'lesson',
};

describe('paused review', () => {
  it('survives a trip to the source lesson, with the typed answer, and resumes where it was', async () => {
    call.mockImplementation(async (cmd: string) => {
      if (cmd === 'profiles_list') return { activeProfileId: 'p1', profiles: [] };
      if (cmd === 'app_update_resume') return { conversationId: null };
      if (cmd === 'list_due_flashcards') return [due('c1', 'First', 'light bends in water'), due('c2', 'Second', 'x')];
      if (cmd === 'rate_flashcard') return {};
      if (cmd === 'open_explainer_showing') return { explainer: lessonDetail, url: 'about:blank' };
      if (cmd === 'list_open_misconceptions') return [{ id: 'm1' }];
      if (cmd === 'forge_trap_exam') {
        return [{ misconceptionId: 'm1', explainerId: 'e1', concept: 'Refraction', options: [{ text: 'No', isTrap: true }], correctIndex: 0 }];
      }
      if (cmd.startsWith('list_')) return [];
      throw new Error(`unmocked ${cmd}`);
    });
    await act(() => void render(<App />, root));
    await flush();
    await act(() => [...root.querySelectorAll<HTMLButtonElement>('.rail button')].find((b) => b.textContent?.includes('Due Today'))!.click());
    await flush();

    await act(() => button('Type answer').click());
    const input = root.querySelector<HTMLInputElement>('.recall-bar input')!;
    await act(() => {
      input.value = 'light slows in water';
      input.dispatchEvent(new Event('input', { bubbles: true }));
    });
    await act(() => root.querySelector<HTMLButtonElement>('.deck-meta .link')!.click());
    await flush();
    expect(root.querySelector('.review')).toBeNull();

    // A check started from the lesson runs beside the paused queue.
    await flush();
    await act(() => button('Trap Check · 1').click());
    await flush();
    await flush();
    expect(root.querySelector('.trap-concept')?.textContent).toBe('Refraction');
    await press('Escape');
    await flush();
    await act(() => button('Resume review (2 left)').click());
    await flush();
    expect(root.querySelector<HTMLInputElement>('.recall-bar input')!.value).toBe('light slows in water');
    await act(() => root.querySelector<HTMLButtonElement>('.recall-bar button')!.click());
    expect([...root.querySelectorAll('.recall-extra')].map((m) => m.textContent)).toEqual(['slows']);
    expect([...root.querySelectorAll('.recall-missed')].map((m) => m.textContent)).toEqual(['bends']);
    expect(call.mock.calls.filter(([cmd]) => cmd === 'list_due_flashcards')).toHaveLength(2); // the paused queue and the check, never a reload
  });
});
