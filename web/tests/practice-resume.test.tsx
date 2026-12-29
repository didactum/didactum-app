// @vitest-environment jsdom
// Critical paths: a drill at zero due never pushes a schedule out, and a cold launch reopens the
// learner's chat and lesson.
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
  subscribers.length = 0;
  Element.prototype.scrollIntoView = vi.fn();
  Element.prototype.scrollTo = vi.fn() as never;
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
      if (cmd === 'explainer_action') return { recorded: true };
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

    // With a queue paused the header offers only that; a check started from the lesson's quiz runs beside it.
    await flush();
    expect(button('Trap Check · 1')).toBeUndefined();
    let port: MessagePort | undefined;
    const page = { postMessage: (_data: unknown, _target: string, ports?: MessagePort[]) => void (port ??= ports?.[0]) };
    Object.defineProperty(root.querySelector('iframe')!, 'contentWindow', { value: page, configurable: true });
    window.dispatchEvent(
      new MessageEvent('message', { source: page as unknown as Window, data: { type: 'didactum:hello', explainerId: 'e1' } }),
    );
    const payload = { kind: 'quiz_submit', score: 1, correctCount: 1, totalCount: 1, missedConcepts: [] };
    await act(async () => {
      port!.postMessage({ type: 'didactum:action', requestId: 'q', envelope: { name: 'quiz_submit', payload } });
      await new Promise((r) => setTimeout(r, 50));
    });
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
    await act(() => button('Show answer').click());
    expect([...root.querySelectorAll('.recall-extra')].map((m) => m.textContent)).toEqual(['slows']);
    expect([...root.querySelectorAll('.recall-missed')].map((m) => m.textContent)).toEqual(['bends']);
    expect(call.mock.calls.filter(([cmd]) => cmd === 'list_due_flashcards')).toHaveLength(2); // the paused queue and the check, never a reload
  });
});

describe('flashcard answer privacy and recall check', () => {
  it('withholds card.back on unflipped Ask Tutor and enables Check my explanation on typed and spoken recall for regular cards', async () => {
    let lastRec: { onresult: ((e: unknown) => void) | null } | null = null;
    vi.stubGlobal(
      'SpeechRecognition',
      class {
        continuous = false; interimResults = false; lang = ''; onresult = null; onerror = null; onend = null;
        start() { lastRec = this; }
        stop() {}
      },
    );
    const regularCard = due('c-reg', 'Why is the sky blue?', 'Rayleigh scattering of shorter wavelengths');
    call.mockImplementation(async (cmd: string) => (cmd === 'list_due_flashcards' ? [regularCard] : []));
    const onAskTutor = vi.fn();
    await act(() => void render(<ReviewDeck explainerId="e1" tutorName="Tutor" onExit={() => {}} onOpenExplainer={() => {}} onAskTutor={onAskTutor} onRated={() => {}} />, root));
    await flush();

    // Unflipped Ask Tutor must pass front without leaking card.back.
    await act(() => button('Ask Tutor').click());
    expect(onAskTutor.mock.calls[0]![1]).toContain('Why is the sky blue?');
    expect(onAskTutor.mock.calls[0]![1]).not.toContain('Rayleigh scattering');

    // Spoken recall on a regular flashcard populates the field and enables Check my explanation.
    await act(() => button('Type answer').click());
    await act(() => button('Mic').click());
    await flush();
    await act(() => lastRec?.onresult?.({ resultIndex: 0, results: { length: 1, 0: { isFinal: true, length: 1, 0: { transcript: 'blue light scatters more' } } } }));
    expect(root.querySelector<HTMLInputElement>('.recall-bar input')!.value).toBe('blue light scatters more');

    await act(() => button('Ask Tutor').click());
    expect(onAskTutor.mock.calls[1]![1]).toContain('blue light scatters more');
    expect(onAskTutor.mock.calls[1]![1]).not.toContain('Rayleigh scattering');

    await act(() => button('Check my explanation').click());
    expect(onAskTutor.mock.calls[2]![1]).toContain('Why is the sky blue?');
    expect(onAskTutor.mock.calls[2]![1]).toContain('blue light scatters more');
    expect(onAskTutor.mock.calls[2]![1]).not.toContain('Rayleigh scattering');

    // Answer side keeps Check my explanation available for regular flashcards too.
    await act(() => button('Show answer').click());
    await act(() => root.querySelector<HTMLButtonElement>('.card-check')!.click());
    expect(onAskTutor.mock.calls[3]![1]).toContain('blue light scatters more');
  });

  it('withholds card.back on unflipped >=2-miss memory hook rescue and reveals it only after flipping', async () => {
    const regularCard = due('c-miss', 'Why is the sky blue?', 'Rayleigh scattering of shorter wavelengths');
    call.mockImplementation(async (cmd: string) => {
      if (cmd === 'list_due_flashcards') return [regularCard];
      if (cmd === 'rate_flashcard') return { card: { ...regularCard, lapses: regularCard.lapses + 1 } };
      return [];
    });
    const onAskTutor = vi.fn();
    await act(() =>
      void render(
        <ReviewDeck explainerId="e1" tutorName="Tutor" onExit={() => {}} onOpenExplainer={() => {}} onAskTutor={onAskTutor} onRated={() => {}} />,
        root,
      ),
    );
    await flush();

    for (let i = 0; i < 2; i++) {
      await press(' ');
      await press('1');
      await flush();
    }

    // Before flipping on >=2 misses, memory hook prompt must withhold card.back.
    await act(() => root.querySelector<HTMLButtonElement>('.review-rescue button')!.click());
    expect(onAskTutor).toHaveBeenCalledWith(
      expect.objectContaining({ id: 'c-miss' }),
      expect.stringContaining('Why is the sky blue?'),
    );
    expect(onAskTutor.mock.calls[0]![1]).toContain('memory hook');
    expect(onAskTutor.mock.calls[0]![1]).not.toContain('Rayleigh scattering');

    // After flipping, the hook prompt may include card.back.
    await press(' ');
    await act(() => root.querySelector<HTMLButtonElement>('.review-rescue button')!.click());
    expect(onAskTutor.mock.calls[1]![1]).toContain('Rayleigh scattering');
  });
});

describe('review continuity during tutor turns and Concept Graph round-trip', () => {
  const emitExplainer = (id: string) =>
    act(async () => {
      for (const sub of [...subscribers]) sub.libraryChanged?.({ explainerId: id, slug: id, version: 1, fresh: true, title: id });
    });
  const fullAppMock = () =>
    call.mockImplementation(async (cmd: string, args: Record<string, unknown> = {}) => {
      if (cmd === 'profiles_list') return { activeProfileId: 'p1', profiles: [] };
      if (cmd === 'app_update_resume') return { conversationId: null };
      if (cmd === 'get_settings') return { theme: 'dark', offlineMode: false, onboardingCompleted: true };
      if (cmd === 'local_engine_status') return { installed: true, running: true, loading: false, offlineMode: false, activeModel: 'm1', loadedModels: ['m1'], lastError: null };
      if (cmd === 'list_conversations') return [{ id: 'conv-1', title: 'Study', messageCount: 0, createdAt: 1, updatedAt: 1 }];
      if (cmd === 'list_due_flashcards') return [due('c1', 'Why is the sky blue?', 'Rayleigh scattering')];
      if (cmd === 'forge_subject_exam') return [{ id: 'q1', explainerId: 'e1', explainerTitle: 'Optics', concept: 'Scattering', prompt: 'Why?', options: ['A', 'B'] }];
      if (cmd === 'open_explainer_showing') return { explainer: lessonDetail, url: 'about:blank' };
      if (cmd === 'get_explainer') return lessonDetail;
      if (cmd === 'list_explainers') return [lessonDetail];
      if (cmd === 'send_chat_message') return { userMessage: { id: 'u1', role: 'user', content: String(args.content ?? ''), attachments: [], toolCalls: [] } };
      if (cmd === 'list_subjects_tree') return [{ id: 's1', slug: 'physics', name: 'Physics', color: '#6EE7B7', sortOrder: 0, explainerCount: 1, topics: [] }];
      if (cmd === 'get_study_stats') return { totalExplainers: 1, totalSubjects: 1, totalFlashcards: 1, dueFlashcards: 1, averageMastery: 0.4, totalQuizzesTaken: 0 };
      if (cmd === 'list_concept_graph') {
        return {
          nodes: [
            { ...lessonDetail, id: 'e1', title: 'Optics', subjectId: 's1', subjectName: 'Physics', masteryScore: 0.4, createdAt: 1, updatedAt: 1 },
            { ...lessonDetail, id: 'e2', slug: 'waves', title: 'Waves', subjectId: 's1', subjectName: 'Physics', masteryScore: 0.9, createdAt: 2, updatedAt: 2 },
          ],
          edges: [{ sourceId: 'e2', targetId: 'e1', targetSlug: 'optics', targetTitle: 'Optics', targetKind: 'lesson', targetMastery: 0.4, relation: 'prerequisite' }],
        };
      }
      return cmd.startsWith('list_') ? [] : {};
    });

  it('keeps active Review and Practice Exam mounted during tutor explainer_updated turns and surfaces inline Open lesson', async () => {
    fullAppMock();
    await act(() => void render(<App />, root));
    await flush();
    await act(() => button('Due Today').click());
    await flush();

    // Ask tutor before flipping: prompt sent to chat must not contain card.back.
    await act(() => button('Ask').click());
    await flush();
    const sent = call.mock.calls.find(([cmd]) => cmd === 'send_chat_message')?.[1] as { content: string };
    expect(sent.content).toContain('Why is the sky blue?');
    expect(sent.content).not.toContain('Rayleigh scattering');

    // Tutor builds a repair lesson during the turn: must NOT yank out of review!
    await emitExplainer('e-repair');
    await flush();
    expect(root.querySelector('.review')).not.toBeNull();
    expect(root.querySelector('iframe')).toBeNull();
    await act(() => root.querySelector<HTMLButtonElement>('.pane-line .button')!.click());
    await flush();
    expect(root.querySelector('iframe')).not.toBeNull();
    expect(button('Resume review (1 left)')).toBeTruthy();

    // Same guarantee holds inside Practice Exam.
    await act(() => root.querySelector<HTMLButtonElement>('[aria-label="Close and browse the library"]')!.click());
    await flush();
    await act(() => button('Practice exam').click());
    await flush();
    await emitExplainer('e-repair-2');
    await flush();
    expect(root.querySelector('.review')).not.toBeNull();
    expect(root.querySelector('.pane-line .button')).not.toBeNull();
  });

  it('contextualizes Concept Graph navigation, frontier focus, and round-trip lesson continuity', async () => {
    fullAppMock();
    await act(() => void render(<App />, root));
    await flush();

    // From a subject shelf in Library, opening Concept Graph preserves subject context.
    await act(() => button('Physics').click());
    await flush();
    await act(() => button('Concept Graph').click());
    await flush();
    expect(root.querySelector('.graph h1')?.textContent).toContain('Physics');
    expect(button('All subjects')).toBeTruthy();

    // Frontier focus button selects and focuses the frontier node (Optics).
    await act(() => button('Next: Optics').click());
    expect(root.querySelector('.graph-selection')?.textContent).toContain('Optics');

    // Open lesson -> Back to graph; Graph -> Review -> Open source also keeps Back to graph.
    await act(() => [...root.querySelectorAll<HTMLButtonElement>('.graph-selection button')].find((b) => b.textContent?.includes('Open source'))!.click());
    await flush();
    expect(button('Back to graph')).toBeTruthy();
    await act(() => button('Back to graph').click());
    await flush();
    expect(root.querySelector('.graph')).not.toBeNull();

    await act(() => [...root.querySelectorAll<HTMLButtonElement>('.graph-selection button')].find((b) => b.textContent?.includes('Review'))!.click());
    await flush();
    await act(() => root.querySelector<HTMLButtonElement>('.deck-meta .link')!.click());
    await flush();
    expect(button('Back to graph')).toBeTruthy();

    // Library breadcrumb from subject-filtered Concept Graph returns to Library (leaving graph).
    await act(() => button('Back to graph').click());
    await flush();
    await act(() => root.querySelector<HTMLButtonElement>('.graph .crumbs button')!.click());
    await flush();
    expect(root.querySelector('.graph')).toBeNull();
    expect(root.querySelector('.library h1')?.textContent).toBe('Physics');
  });
});
