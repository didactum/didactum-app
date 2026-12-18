// @vitest-environment jsdom
// "Less is more" depth: existing controls that no longer dead-end. Search routing and its
// Ask-the-tutor fallback, next-interval previews on the rating buttons, shortcuts that survive
// the lesson frame, and the chat composer's keyboard.
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const call = vi.hoisted(() => vi.fn());
const voice = vi.hoisted(() => ({ interim: '', listening: false, onError: undefined as undefined | ((m: string) => void) }));
const notifications = vi.hoisted(() => [] as string[]);

vi.mock('../src/api', () => ({
  call,
  errorText: (e: unknown) => String(e),
  recordCastTranscript: vi.fn(),
  subscribeEvents: () => () => {},
}));
vi.mock('../src/hooks/useVoiceInput', () => ({
  useVoiceInput: (options: { onError?: (m: string) => void }) => {
    voice.onError = options.onError;
    return { supported: true, listening: voice.listening, interim: voice.interim, toggle: vi.fn(), stop: vi.fn() };
  },
}));
vi.mock('../src/components/ui', async (original) => ({
  ...(await original<typeof import('../src/components/ui')>()),
  notify: (message: string) => notifications.push(message),
}));

import { ChatPane, startersFor } from '../src/components/ChatPane';
import { ConceptGraph } from '../src/components/ConceptGraph';
import { LibraryView } from '../src/components/LibraryView';
import { NavRail } from '../src/components/NavRail';
import { plainQuery, routeHit, SearchPalette } from '../src/components/SearchPalette';
import { intervalLabel, ReviewDeck, sm2Interval } from '../src/components/ReviewDeck';
import { setLocale } from '../src/i18n';
import type { ExplainerDetail, Flashcard, SearchHit } from '../src/types';
import { ExplainerStage } from '../src/components/ExplainerStage';

let root: HTMLElement;
beforeEach(() => {
  setLocale('en');
  root = document.body.appendChild(document.createElement('div'));
  call.mockReset();
  notifications.length = 0;
  Object.assign(voice, { interim: '', listening: false });
  Element.prototype.scrollIntoView = vi.fn();
  HTMLDialogElement.prototype.showModal = function () { this.setAttribute('open', ''); };
  HTMLDialogElement.prototype.close = function () { this.removeAttribute('open'); };
  Element.prototype.scrollTo = vi.fn() as never;
});
afterEach(() => {
  render(null, root);
  root.remove();
});

const flush = () => act(async () => void (await new Promise((r) => setTimeout(r, 160))));
const key = (target: EventTarget, k: string, init: KeyboardEventInit = {}) =>
  act(() => void target.dispatchEvent(new KeyboardEvent('keydown', { key: k, bubbles: true, cancelable: true, ...init })));

const hit = (over: Partial<SearchHit>): SearchHit => ({
  hitType: 'explainer',
  id: 'h1',
  explainerId: null,
  conversationId: null,
  slug: null,
  title: 'T',
  snippet: '',
  subjectName: null,
  topicName: null,
  kind: null,
  tags: [],
  masteryScore: null,
  rank: 0,
  ...over,
});

describe('search', () => {
  it('sends a chat hit to its conversation and a file hit to the Stage, even when it names a lesson', () => {
    expect(routeHit(hit({ hitType: 'message', conversationId: 'c1', explainerId: 'e1' }))).toEqual({
      to: 'chat',
      conversationId: 'c1',
      explainerId: 'e1',
    });
    expect(routeHit(hit({ hitType: 'attachment', conversationId: 'c2', explainerId: 'e1' }))?.to).toBe('source');
    expect(routeHit(hit({ hitType: 'flashcard', explainerId: 'e1' }))).toEqual({ to: 'explainer', id: 'e1' });
    expect(routeHit(hit({ hitType: 'explainer', id: 'e9' }))).toEqual({ to: 'explainer', id: 'e9' });
  });

  it('strips facets, not words, from what the tutor is asked', () => {
    expect(plainQuery('fourier sub:"signal processing" kind:lesson is:pinned')).toBe('fourier');
    expect(plainQuery('Note: waves')).toBe('Note: waves');
  });

  it('offers one active row that teaches the words when nothing matches, and Enter takes it', async () => {
    call.mockResolvedValue([]);
    const onAsk = vi.fn();
    render(<SearchPalette subjects={[]} tutorName="Qwen" onClose={() => {}} onPick={vi.fn()} onAsk={onAsk} />, root);
    const input = root.querySelector('input')!;
    await act(async () => {
      input.value = 'photosynthesis kind:lesson';
      input.dispatchEvent(new Event('input', { bubbles: true }));
    });
    await flush();
    const row = root.querySelector('#palette-results [role="option"]')!;
    expect(row.textContent).toContain('Ask Qwen to teach “photosynthesis”');
    expect(row.getAttribute('aria-selected')).toBe('true');
    await key(input, 'Enter');
    expect(onAsk).toHaveBeenCalledWith('photosynthesis');
  });

  it('filters with plain-language chips and sends their tokens, never writing them into the box', async () => {
    call.mockResolvedValue([]);
    const subjects = [{ id: 's1', slug: 'signal processing', name: 'Signals', topics: [] }] as never;
    render(<SearchPalette subjects={subjects} tutorName="Qwen" onClose={() => {}} onPick={vi.fn()} onAsk={vi.fn()} />, root);
    await flush();
    expect(root.querySelector('#hit-ask')).toBeNull();
    const chip = (label: string) => [...root.querySelectorAll<HTMLButtonElement>('.facet')].find((b) => b.textContent === label)!;
    await act(() => void chip('Pinned').click());
    await act(() => void chip('Subject').click());
    await act(() => void chip('Signals').click());
    await flush();
    await act(() => void chip('Subject').click());
    expect(root.querySelector('input')!.value).toBe('');
    expect(chip('Pinned').getAttribute('aria-pressed')).toBe('true');
    expect(chip('Signals').getAttribute('aria-pressed')).toBe('true');
    expect(root.textContent).not.toMatch(/is:pinned|kind:|sub:/);
    const last = call.mock.calls.at(-1)![1] as { query: { q: string } };
    expect(last.query.q).toBe('is:pinned sub:"signal processing"');
  });
});

describe('chat plumbing and library links', () => {
  const tool = (name: string, over = {}) => ({ id: name, name, running: false, ok: true, summary: `did ${name}`, explainerId: null, ...over });
  it('hides settled lookups, keeps artifact pills, and opens a mentioned lesson from its link', async () => {
    const item = { id: 'e7', slug: 'fourier', title: 'Fourier series', kind: 'lesson' };
    call.mockResolvedValue([item]);
    const onOpen = vi.fn();
    const messages = [
      {
        id: 'a', role: 'assistant', attachments: [], reasoning: null, content: 'Try [Fourier series](lesson:fourier) or [Nowhere](x).',
        toolCalls: [tool('load_skill'), tool('search_library'), tool('log_mastery'), tool('inspect_attachment'), tool('create_quiz', { explainerId: 'e9' })],
      },
    ];
    const turn = {
      status: 'streaming',
      text: '',
      thinking: '',
      error: null,
      tools: [tool('load_skill', { id: 'live-skill', running: true })],
    };
    render(
      <ChatPane
        chat={{ messages, turn, queued: null, attachments: [], draft: '', conversations: [], activeId: 'c', focusRequest: 0, setDraft: vi.fn(), prefill: vi.fn(), send: vi.fn(), stop: vi.fn(), retry: vi.fn(), addFiles: vi.fn(), removeAttachment: vi.fn() } as never}
        aiReady tutorName="Qwen" activeExplainer={null} onOpenExplainer={onOpen} thinking={false} onThinking={() => {}}
      />,
      root,
    );
    await flush();
    expect([...root.querySelectorAll('.tool-pill')].map((p) => p.textContent)).toEqual(['did create_quiz']);
    await act(() => void root.querySelector<HTMLButtonElement>('button.md-link')!.click());
    expect(onOpen).toHaveBeenCalledWith('e7');
    expect(root.querySelectorAll('span.md-link').length).toBe(1);
  });
});

const card = (over: Partial<Flashcard> = {}): Flashcard => ({
  id: 'k1',
  explainerId: 'e1',
  explainerTitle: 'Waves',
  front: 'Q?',
  back: 'A.',
  hint: null,
  easeFactor: 2.5,
  intervalDays: 6,
  repetitions: 2,
  lapses: 0,
  dueAt: 0,
  lastReviewedAt: 1,
  ...over,
});

describe('review deck', () => {
  it('previews the interval each rating would give, as the scheduler computes it', () => {
    const fresh = { easeFactor: 2.5, intervalDays: 0, repetitions: 0 };
    expect(['again', 'hard', 'good', 'easy'].map((r) => sm2Interval(fresh, r as never))).toEqual([1, 1, 1, 4]);
    const second = { ...fresh, intervalDays: 1, repetitions: 1 };
    expect(['hard', 'good', 'easy'].map((r) => sm2Interval(second, r as never))).toEqual([3, 6, 8]);
    const mature = { easeFactor: 2.5, intervalDays: 6, repetitions: 2 };
    expect(['hard', 'good', 'easy'].map((r) => sm2Interval(mature, r as never))).toEqual([7, 15, 20]);
    expect([intervalLabel(1, 'again'), intervalLabel(3, 'hard'), intervalLabel(60, 'good'), intervalLabel(800, 'easy')]).toEqual([
      '<1d',
      '3d',
      '2mo',
      '2y',
    ]);
  });

  it('flips on Enter, shows the intervals on the ratings, and hands a stuck card to the tutor on A', async () => {
    call.mockResolvedValue([card()]);
    const onAskTutor = vi.fn();
    render(
      <ReviewDeck
        explainerId="e1"
        tutorName="Qwen"
        onExit={() => {}}
        onOpenExplainer={() => {}}
        onAskTutor={onAskTutor}
        onRated={() => {}}
      />,
      root,
    );
    await flush();
    expect(call).toHaveBeenCalledWith('list_due_flashcards', expect.objectContaining({ explainerId: 'e1' }));
    expect(root.querySelector('.rating-bar .rate')).toBeNull();
    await key(document, 'Enter');
    const rates = [...root.querySelectorAll('.rate')].map((b) => b.textContent);
    expect(rates).toEqual(['1Again· <1d', '2Hard· 7d', '3Good· 15d', '4Easy· 20d']);
    await key(document, 'a');
    expect(onAskTutor).toHaveBeenCalledWith(expect.objectContaining({ id: 'k1' }));
    expect(root.querySelector('.deck-meta')!.textContent).toContain('Ask Qwen');
  });

  it("never shows another lesson's card when scoped to one lesson", async () => {
    call.mockResolvedValue([card({ id: 'a', explainerId: 'other' }), card({ id: 'b' })]);
    render(
      <ReviewDeck explainerId="e1" tutorName="Q" onExit={() => {}} onOpenExplainer={() => {}} onAskTutor={() => {}} onRated={() => {}} />,
      root,
    );
    await flush();
    expect(root.querySelector('.review-count')!.textContent).toBe('0 / 1');
  });
});

describe('chat composer', () => {
  const chatWith = (over: Record<string, unknown> = {}) =>
    ({
      messages: [],
      turn: null,
      draft: '',
      attachments: [],
      conversations: [],
      activeId: null,
      focusRequest: 0,
      setDraft: vi.fn(),
      prefill: vi.fn(),
      send: vi.fn(),
      stop: vi.fn(),
      retry: vi.fn(),
      addFiles: vi.fn(),
      removeAttachment: vi.fn(),
      ...over,
    }) as never;
  const pane = (chat: unknown, extra: Record<string, unknown> = {}) =>
    render(
      <ChatPane
        chat={chat as never}
        aiReady
        tutorName="Qwen"
        activeExplainer={null}
        onOpenExplainer={() => {}}
        thinking={false}
        onThinking={() => {}}
        {...extra}
      />,
      root,
    );

  it('offers starters that fit what the learner is looking at', () => {
    const keys = (c: Parameters<typeof startersFor>[0]) => startersFor(c).map((s) => s.key);
    expect(keys({ explainer: true, cast: true, library: true })).toEqual(['chat.starterQuiz', 'chat.starterCards', 'chat.starterSimplify']);
    expect(keys({ explainer: false, cast: true, library: true })).toEqual(['chat.starterScreen', 'chat.starterSlides']);
    expect(keys({ explainer: false, cast: false, library: false })).not.toContain('chat.starterWeak');
    expect(
      keys({
        explainer: false,
        cast: false,
        library: true,
        offline: true,
        due: 4,
        lessons: [
          'balancing-chemical-equations',
          'binary-and-logic-arcade',
          'printing-press-revolution',
          'slope-and-derivatives',
        ],
      }),
    ).toEqual([
      'chat.starterLab',
      'chat.starterGame',
      'chat.starterDeck',
      'chat.starterSolve',
      'chat.starterDue',
      'syllabus.import',
    ]);
    expect(keys({ explainer: false, cast: false, library: true, offline: true, lessons: ['binary-and-logic-arcade'] })).toEqual([
      'chat.starterGame',
      'syllabus.import',
    ]);
    expect(keys({ explainer: false, cast: true, library: true, mode: 'review' })).toEqual([
      'chat.starterReviewHook',
      'chat.starterWeak',
      'chat.starterReviewRepair',
    ]);
    expect(keys({ explainer: false, cast: true, library: true, mode: 'graph' })).toEqual([
      'chat.starterGraphNext',
      'chat.starterGraphGaps',
      'chat.starterGraphPath',
    ]);
    expect(keys({ explainer: false, cast: false, library: false, mode: 'graph' })).toEqual([
      'chat.starterAttach',
      'chat.starterLearn',
    ]);
    expect(keys({ explainer: false, cast: false, library: true, mode: 'review', offline: true, due: 4 })).toEqual([]);
  });

  it('strips emptyBody explainer prose and redundant offline setup clutter from empty ChatPane', () => {
    pane(chatWith(), { mode: 'review' });
    expect(root.querySelector('.chat-empty p')).toBeNull();
    expect([...root.querySelectorAll('.chat-empty button')].map((b) => b.textContent)).toEqual([
      'Give me a memory hook for tricky cards',
      'Quiz me on my weakest topics',
      'Build a short lesson on what I keep missing',
    ]);

    render(null, root);
    pane(chatWith(), { mode: 'graph' });
    expect(root.querySelector('.chat-empty p')).toBeNull();
    expect([...root.querySelectorAll('.chat-empty button')].map((b) => b.textContent)).toEqual([
      'What should I learn next on my map?',
      'Find missing links between my topics',
      'Suggest a study path across these concepts',
    ]);

    render(null, root);
    pane(chatWith(), { aiReady: false, onSetupAi: () => {} });
    expect(root.querySelector('.notice')).toBeNull();
    expect(root.querySelector('.notice.setup')).toBeNull();
  });

  it('offers live starters from the library and a `/` menu only at the start of the draft', async () => {
    const keys = (c: Parameters<typeof startersFor>[0]) => startersFor(c).map((s) => s.key);
    expect(keys({ explainer: false, cast: false, library: true, due: 4 })).toEqual(['chat.starterAttach', 'chat.starterDue', 'chat.starterWeak']);
    expect(keys({ explainer: false, cast: false, library: false })).toEqual(['chat.starterAttach', 'chat.starterLearn']);

    const chat = chatWith({ draft: '/si' });
    pane(chat);
    const items = [...root.querySelectorAll<HTMLButtonElement>('.slash-menu [role=option]')];
    expect(items.map((i) => i.textContent)).toEqual(['/simplerExplain this more simply']);
    await act(() => void items[0]!.click());
    expect((chat as { setDraft: unknown }).setDraft).toHaveBeenCalledWith('Explain this more simply');

    render(null, root);
    pane(chatWith({ draft: 'what is /si' }));
    expect(root.querySelector('.slash-menu')).toBeNull();
  });

  it('sends a starter at once when the tutor is ready, against the lesson on stage', async () => {
    const chat = chatWith();
    pane(chat, { activeExplainer: { id: 'e1', title: 'Waves' } });
    await act(() => void root.querySelector<HTMLButtonElement>('.chat-empty li button')!.click());
    expect((chat as any).send).toHaveBeenCalledWith('Quiz me on this', expect.objectContaining({ activeExplainerId: 'e1' }));
  });

  it('shows live dictation, reports a denied microphone, and unlinks the lesson for one question', async () => {
    Object.assign(voice, { listening: true, interim: 'what is a eigen' });
    const chat = chatWith({ draft: 'hi', messages: [{ id: 'm', role: 'user', content: 'x', attachments: [], toolCalls: [] }] });
    pane(chat, { activeExplainer: { id: 'e1', title: 'Waves' } });
    expect(root.querySelector('.composer-context.interim')!.textContent).toContain('what is a eigen');
    voice.onError!('not-allowed');
    expect(notifications.length).toBe(1);
    expect(root.querySelector('.composer-context')!.textContent).toContain('Waves');
    await act(() => void root.querySelector<HTMLButtonElement>('.context-clear')!.click());
    expect(root.querySelector('.composer-context:not(.interim)')).toBeNull();
    await act(() => void root.querySelector('form')!.dispatchEvent(new Event('submit', { bubbles: true, cancelable: true })));
    expect((chat as any).send).toHaveBeenCalledWith('hi', expect.objectContaining({ activeExplainerId: undefined }));
  });

  it('Escape stops a streaming answer; ArrowUp on an empty composer recalls the last question', async () => {
    const turn = { status: 'streaming', text: 'x', thinking: '', tools: [] };
    const streaming = chatWith({ turn });
    pane(streaming);
    const area = root.querySelector('textarea')!;
    await key(area, 'Escape');
    expect((streaming as any).stop).toHaveBeenCalled();

    const idle = chatWith({
      messages: [
        { id: 'a', role: 'user', content: 'first', attachments: [], toolCalls: [] },
        { id: 'b', role: 'assistant', content: 'ok', attachments: [], toolCalls: [] },
        { id: 'c', role: 'user', content: 'second', attachments: [], toolCalls: [] },
      ],
    });
    pane(idle);
    await key(root.querySelector('textarea')!, 'ArrowUp');
    expect((idle as any).setDraft).toHaveBeenCalledWith('second');
  });

  it('shows the cast screen it is watching when no lesson is open', () => {
    pane(chatWith(), { castActive: true, castDevice: 'Maya’s iPad' });
    expect(root.querySelector('.composer-context')!.textContent).toContain('Watching “Maya’s iPad”');
  });

  it('queues follow-up on Enter while streaming and renders a quiet inline chip with cancel', async () => {
    const turn = { status: 'streaming', text: 'Working…', thinking: '', tools: [] };
    const cancelQueued = vi.fn();
    const chat = chatWith({
      turn,
      draft: 'Give me an example',
      queued: { conversationId: 'c1', text: 'Next question' },
      cancelQueued,
    });
    pane(chat);
    const chip = root.querySelector('.queued-chip');
    expect(chip).not.toBeNull();
    expect(chip!.textContent).toContain('Queued: “Next question”');
    await key(root.querySelector('textarea')!, 'Enter');
    expect((chat as any).send).toHaveBeenCalledWith(
      'Give me an example',
      expect.objectContaining({ fromComposer: true }),
    );
    await act(() => void chip!.querySelector<HTMLButtonElement>('.context-clear')!.click());
    expect(cancelQueued).toHaveBeenCalledTimes(1);
  });
});

describe('nav rail & concept graph quiet craft', () => {
  it('exposes truncation tooltips and RTL-aware Arrow expand/collapse on NavRail subjects', async () => {
    const subjects = [
      {
        id: 's1',
        name: 'Linear Algebra and Spectral Theory',
        slug: 'linear-algebra',
        color: '#6EE7B7',
        explainerCount: 2,
        topics: [{ id: 't1', subjectId: 's1', name: 'Singular Value Decomposition', explainerCount: 1, masteryPct: 80 }],
      },
    ] as never;
    const conversations = [{ id: 'c1', title: 'Deriving the SVD step by step', updatedAt: 1 }] as never;
    render(
      <NavRail
        collapsed={false}
        filter={{ view: 'all' }}
        libraryActive
        dueCount={0}
        subjects={subjects}
        conversations={conversations}
        activeConversationId={null}
        onFilter={() => {}}
        onSearch={() => {}}
        onNewChat={() => {}}
        onSelectChat={() => {}}
        onDeleteChat={() => {}}
        onLibraryChanged={() => {}}
      />,
      root,
    );
    const subjBtn = [...root.querySelectorAll<HTMLButtonElement>('.rail-item')].find((b) =>
      b.textContent?.includes('Linear Algebra'),
    )!;
    expect(subjBtn.getAttribute('title')).toBe('Linear Algebra and Spectral Theory');
    expect(root.querySelector('.rail-topics')).toBeNull();
    await key(subjBtn, 'ArrowRight');
    expect(root.querySelector('.rail-topics')).not.toBeNull();
    const topicBtn = root.querySelector<HTMLButtonElement>('.rail-topics .rail-item')!;
    expect(topicBtn.getAttribute('title')).toBe('Singular Value Decomposition');
    await key(subjBtn, 'ArrowLeft');
    expect(root.querySelector('.rail-topics')).toBeNull();

    const chatBtn = root.querySelector<HTMLButtonElement>('.chats .rail-item')!;
    expect(chatBtn.getAttribute('title')).toBe('Deriving the SVD step by step');
  });

  it('supports keyboard +/-/0 zoom and fit in ConceptGraph', async () => {
    call.mockResolvedValue({
      nodes: [{ id: 'n1', title: 'Waves', subjectName: 'Physics', subjectColor: '#6EE7B7', masteryScore: 0.5 }],
      edges: [],
    });
    render(<ConceptGraph revision={1} onOpen={() => {}} tutorName="Qwen" />, root);
    await flush();
    const section = root.querySelector('.graph')!;
    const layer = () => root.querySelector('.graph-canvas > g')!.getAttribute('transform')!;
    expect(layer()).toContain('scale(1)');
    await key(section, '+');
    expect(layer()).toContain('scale(1.25)');
    await key(section, '0');
    expect(layer()).toContain('scale(1)');
  });
});

describe('library pulse', () => {
  it('opens Weakest without leaving the subject and topic in view', async () => {
    call.mockImplementation(async (cmd: string) =>
      cmd === 'list_explainers'
        ? [{ id: 'e1', title: 'Waves', kind: 'lesson', masteryScore: 0.2, dueCards: 0, updatedAt: 0, lastStudiedAt: null, pinned: false }]
        : [],
    );
    const onFilter = vi.fn();
    const subjects = [{ id: 's1', slug: 'physics', name: 'Physics', sortOrder: 0, topics: [{ id: 't1', name: 'Waves', sortOrder: 0 }] }];
    render(
      <LibraryView filter={{ view: 'all', subjectId: 's1', topicId: 't1' }} subjects={subjects as never} revision={0}
        onFilter={onFilter} onOpen={() => {}} onReview={() => {}} onStartLesson={() => {}} tutorName="Qwen" />,
      root,
    );
    await flush();
    await act(() => void root.querySelector<HTMLButtonElement>('.pulse-weak')!.click());
    expect(onFilter).toHaveBeenCalledWith({ view: 'weak', subjectId: 's1', topicId: 't1' });
  });
});

describe('explainer stage', () => {
  it('keeps one header with due cards and one jump, and the rest in the lesson menu', async () => {
    const link = (relation: string, title: string, id: string) => ({ sourceId: 'e1', targetId: id, targetSlug: id, targetTitle: title, targetKind: 'lesson', targetMastery: 0, relation });
    const detail = {
      id: 'e1', slug: 'waves', title: 'Waves', kind: 'lesson', difficulty: "intermediate", summary: '', subjectId: null, subjectName: null,
      subjectColor: null, topicId: null, topicName: null, tags: [], pinned: false, masteryScore: 0, currentVersion: 1, dueCards: 3,
      createdAt: 0, updatedAt: 0, lastStudiedAt: null, state: {}, stateRevision: 0, store: {}, versions: [{ version: 1, note: '', createdAt: 0 }],
      flashcards: [], links: [link('prerequisite', 'Sine', 'e0'), link('next_step', 'Fourier', 'e2'), link('related', 'Sound', 'e3')],
    } as unknown as ExplainerDetail;
    call.mockResolvedValue({ token: 't', explainer: detail, url: 'about:blank' });
    const props = { onOpenLink: vi.fn(), onReview: vi.fn() };
    render(
      <ExplainerStage
        target={{ idOrSlug: 'e1' }} theme="light" subjects={[]} libraryRevision={0} focus={false} tutorName="Qwen"
        onToggleFocus={() => {}} onClose={() => {}} onLoaded={() => {}} onFilter={() => {}} onLibraryChanged={() => {}}
        onAskTutor={() => {}} onRepair={() => {}} onShortcut={() => {}} {...props}
      />,
      root,
    );
    await flush();
    expect(root.querySelector('.stage-meta')).toBeNull();
    const chips = () => [...root.querySelectorAll<HTMLButtonElement>('.stage-head .link-chip')];
    // Low mastery: the jump offered is back to the groundwork, and it is the only one.
    expect(chips().map((c) => c.textContent)).toEqual(['← Prereq: Sine']);
    await act(() => void chips()[0]!.click());
    expect(props.onOpenLink).toHaveBeenCalledWith('e0');
    await act(() => void root.querySelector<HTMLButtonElement>('.organize-toggle')!.click());
    // Viewing tools sit on the header; the menu only files and deletes.
    expect(root.querySelector('.stage-head [aria-label="Export offline lesson"]')).not.toBeNull();
    expect(root.querySelector('.organize [aria-label="Export offline lesson"]')).toBeNull();
    const more = [...root.querySelectorAll<HTMLButtonElement>('.lesson-links .link-chip')];
    expect(more.map((c) => c.textContent)).toEqual(['Next: Fourier →', 'Related: Sound']);
    await act(() => void more[0]!.click());
    expect(props.onOpenLink).toHaveBeenCalledWith('e2');
    await act(() => void root.querySelector<HTMLButtonElement>('.review-pill')!.click());
    expect(props.onReview).toHaveBeenCalledWith('e1');
    expect(root.querySelector('.review-pill')!.textContent).toBe('Review 3 cards');
  });

  it('steps through versions with compact buttons and shows the note as a tooltip', async () => {
    const detail = {
      id: 'e1', slug: 'waves', title: 'Waves', kind: 'lesson', difficulty: 'intermediate', summary: '', subjectId: null, subjectName: null,
      subjectColor: null, topicId: null, topicName: null, tags: [], pinned: false, masteryScore: 0, currentVersion: 2, dueCards: 0,
      createdAt: 0, updatedAt: 0, lastStudiedAt: null, state: {}, stateRevision: 0, store: {}, flashcards: [], links: [],
      versions: [{ version: 1, note: 'first draft', createdAt: 0 }, { version: 2, note: 'added plot', createdAt: 0 }],
    } as unknown as ExplainerDetail;
    call.mockResolvedValue({ token: 't', explainer: detail, url: 'about:blank' });
    render(
      <ExplainerStage
        target={{ idOrSlug: 'e1' }} theme="light" subjects={[]} libraryRevision={0} focus={false} tutorName="Qwen"
        onToggleFocus={() => {}} onClose={() => {}} onLoaded={() => {}} onFilter={() => {}} onLibraryChanged={() => {}}
        onAskTutor={() => {}} onRepair={() => {}} onShortcut={() => {}} onOpenLink={() => {}} onReview={() => {}}
      />,
      root,
    );
    await flush();
    const stepper = root.querySelector<HTMLElement>('.stage-head .version-stepper')!;
    expect(stepper.title).toBe('added plot');
    const [back, forward] = [...stepper.querySelectorAll<HTMLButtonElement>('button')];
    expect(forward!.disabled).toBe(true);
    await act(() => void back!.click());
    await flush();
    expect(stepper.querySelector('.version-now')!.textContent).toBe('v1');
    expect(stepper.title).toBe('first draft');
  });
});
