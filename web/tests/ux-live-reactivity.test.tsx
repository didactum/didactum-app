// @vitest-environment jsdom
// Guards the three live UX reactivity guarantees:
// 1. Agent-created & patched explainers auto-open and reload on version bump without clicking in chat.
// 2. Adding a subject or topic updates NavRail immediately and auto-expands subjects with new topics.
// 3. Ctrl+R, Cmd+R, and View -> Refresh View perform a Kiosk-safe full live refresh without blanking.
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { EventHandlers } from '../src/api';
import type {
  ChatMessage,
  Conversation,
  ExplainerDetail,
  KioskStatus,
  LearnerProfile,
  LocalEngineStatus,
  ProfilesState,
  Settings,
  Showing,
  StudyStats,
  Subject,
  Topic,
} from '../src/types';

const call = vi.hoisted(() => vi.fn());
const getCastStatus = vi.hoisted(() => vi.fn());
const subscribers = vi.hoisted(() => [] as EventHandlers[]);

vi.mock('../src/api', () => ({
  call,
  errorText: (e: unknown) => (e instanceof Error ? e.message : String(e)),
  getCastStatus,
  setCastSight: vi.fn(),
  startCast: vi.fn(),
  stopCast: vi.fn(),
  getEnginesStatus: vi.fn(() => Promise.reject(new Error('not unified'))),
  getAgyStatus: vi.fn(() => Promise.reject(new Error('no agy'))),
  getClaudeStatus: vi.fn(() => Promise.reject(new Error('no claude'))),
  subscribeEvents: (handlers: EventHandlers) => {
    subscribers.push(handlers);
    return () => {
      const idx = subscribers.indexOf(handlers);
      if (idx >= 0) subscribers.splice(idx, 1);
    };
  },
}));

vi.mock('../src/hooks/useAppUpdate', () => ({
  consumeHotReloadState: async () => null,
  useHotUpdateReload: () => {},
  useAppUpdate: () => ({ update: null, applying: false, restart: () => {} }),
}));

vi.mock('../src/lib/telemetry', () => ({
  installErrorReporting: () => () => {},
  reportExplainer: () => {},
}));

import { App } from '../src/app';

const defaultSettings: Settings = {
  theme: 'dark',
  offlineMode: true,
  activeModel: 'inkling-26b',
  onboardingCompleted: true,
};

const defaultLocalEngine: LocalEngineStatus = {
  installed: true,
  installSource: 'external',
  binaryPath: null,
  localEngineVersion: '0.9.0',
  running: true,
  loading: false,
  offlineMode: true,
  baseUrl: 'http://127.0.0.1:8000',
  activeModel: 'inkling-26b',
  loadedModels: ['inkling-26b'],
  hardware: {
    arch: 'arm64',
    isAppleSilicon: true,
    macosVersion: '15.0',
    totalRamGb: 64,
    recommendedRamBudgetGb: 32,
    freeDiskGb: 200,
    tier: 'high',
  },
  lastError: null,
};

const defaultProfile: LearnerProfile = {
  configured: true,
  who: 'Student',
  location: 'Earth',
  useCase: 'Study',
  level: 'Intermediate',
  answerLength: 'Concise',
  sources: 'Textbooks',
  hates: 'Fluff',
  risk: 'Low',
  language: 'en',
};

const defaultProfiles: ProfilesState = {
  activeProfileId: 'p1',
  profiles: [{ id: 'p1', name: 'Learner 1', color: '#4f46e5', createdAt: 1, lastUsedAt: 1 }],
};

const makeStats = (subjectsCount: number): StudyStats => ({
  totalExplainers: 1,
  totalSubjects: subjectsCount,
  totalFlashcards: 0,
  dueFlashcards: 0,
  averageMastery: 0.5,
  totalQuizzesTaken: 0,
});

const makeExplainer = (id: string, slug: string, title: string, version: number): ExplainerDetail => ({
  id,
  slug,
  title,
  kind: 'lesson',
  difficulty: 'intermediate',
  summary: `Summary for ${title}`,
  subjectId: null,
  subjectName: null,
  subjectColor: null,
  topicId: null,
  topicName: null,
  tags: ['science'],
  pinned: false,
  masteryScore: 0.5,
  currentVersion: version,
  dueCards: 0,
  createdAt: 1,
  updatedAt: version,
  lastStudiedAt: null,
  state: null,
  stateRevision: 0,
  store: {},
  versions: Array.from({ length: version }, (_, i) => ({
    version: i + 1,
    note: `v${i + 1}`,
    createdAt: i + 1,
  })),
  links: [],
  flashcards: [],
});

const makeShowing = (detail: ExplainerDetail, version: number): Showing => ({
  token: `tok-${detail.id}-v${version}`,
  url: `http://127.0.0.1:4123/s/tok-${detail.id}-v${version}/v/${version}/`,
  explainer: detail,
});

let root: HTMLDivElement;
let subjectsDb: Subject[];
let explainersDb: Map<string, ExplainerDetail>;
let conversationsDb: Conversation[];
let messagesDb: Map<string, ChatMessage[]>;
let kioskState: KioskStatus;

const settle = () =>
  act(async () => {
    for (let i = 0; i < 8; i++) await Promise.resolve();
  });

const emitTutor = async (event: unknown) => {
  await act(async () => {
    for (const sub of [...subscribers]) sub.tutorEvent?.(event);
  });
  await settle();
};

const emitLibraryChanged = async (payload: {
  explainerId?: string;
  slug?: string;
  version?: number;
  fresh?: boolean;
  title?: string;
  kind?: string;
}) => {
  await act(async () => {
    for (const sub of [...subscribers]) sub.libraryChanged?.(payload);
  });
  await settle();
};

const emitMenu = async (action: string) => {
  await act(async () => {
    for (const sub of [...subscribers]) sub.menu?.({ action });
  });
  await settle();
};

beforeEach(() => {
  HTMLDialogElement.prototype.showModal = function () {
    this.setAttribute('open', '');
  };
  HTMLDialogElement.prototype.close = function () {
    this.removeAttribute('open');
  };
  Element.prototype.scrollIntoView = () => {};
  root = document.createElement('div');
  document.body.append(root);
  subscribers.length = 0;
  subjectsDb = [];
  explainersDb = new Map([
    ['exp-1', makeExplainer('exp-1', 'gravity', 'Gravity & Orbits', 1)],
    ['exp-2', makeExplainer('exp-2', 'photosynthesis', 'Photosynthesis', 1)],
  ]);
  conversationsDb = [
    {
      id: 'conv-1',
      title: 'Physics Study',
      subjectId: null,
      activeExplainerId: null,
      messageCount: 1,
      createdAt: 1,
      updatedAt: 2,
    },
  ];
  messagesDb = new Map([
    [
      'conv-1',
      [
        {
          id: 'm1',
          conversationId: 'conv-1',
          role: 'user',
          content: 'Explain gravity',
          reasoning: null,
          toolCalls: [],
          attachments: [],
          createdAt: 1,
        },
      ],
    ],
  ]);
  kioskState = {
    active: false,
    hasPassword: true,
    autoEnter: false,
    lockedUntilMs: null,
    failedAttempts: 0,
    supported: true,
  };

  getCastStatus.mockReset();
  getCastStatus.mockResolvedValue({
    running: false,
    port: null,
    lanIp: null,
    url: null,
    pin: null,
    sessionToken: null,
    qrSvg: null,
    connectedDevice: null,
    lastFrameAt: null,
    frameSeq: 0,
    width: null,
    height: null,
    sightEnabled: false,
    captureIntervalSecs: 10,
    snapshotCount: 0,
    airplayReady: false,
    dialReady: false,
  });

  call.mockReset();
  call.mockImplementation(async (cmd: string, args: Record<string, unknown> = {}) => {
    switch (cmd) {
      case 'profiles_list':
        return defaultProfiles;
      case 'get_settings':
        return defaultSettings;
      case 'local_engine_status':
        return defaultLocalEngine;
      case 'kiosk_status':
        return kioskState;
      case 'get_learner_profile':
        return defaultProfile;
      case 'app_update_resume':
        return { conversationId: null };
      case 'list_subjects_tree':
        return subjectsDb.map((s) => ({ ...s, topics: [...s.topics] }));
      case 'get_study_stats':
        return makeStats(subjectsDb.length);
      case 'list_explainers':
        return [...explainersDb.values()];
      case 'list_conversations':
        return [...conversationsDb];
      case 'list_messages':
        return [...(messagesDb.get(String(args.conversationId)) ?? [])];
      case 'get_explainer': {
        const key = String(args.idOrSlug);
        const found = explainersDb.get(key) ?? [...explainersDb.values()].find((e) => e.slug === key);
        if (!found) throw Object.assign(new Error('not found'), { code: 'not_found' });
        return found;
      }
      case 'open_explainer_showing': {
        const key = String(args.idOrSlug);
        const found = explainersDb.get(key) ?? [...explainersDb.values()].find((e) => e.slug === key);
        if (!found) throw new Error(`unknown explainer ${key}`);
        const version = typeof args.version === 'number' ? args.version : found.currentVersion;
        return makeShowing(found, version);
      }
      case 'upsert_subject': {
        const name = String(args.name);
        const created: Subject = {
          id: `sub-${subjectsDb.length + 1}`,
          slug: name.toLowerCase().replace(/\s+/g, '-'),
          name,
          color: String(args.color ?? '#F7D16C'),
          icon: 'book',
          sortOrder: 0,
          explainerCount: 0,
          topics: [],
        };
        subjectsDb = [...subjectsDb, created];
        return created;
      }
      case 'upsert_topic': {
        const subjectId = String(args.subjectId);
        const name = String(args.name);
        const topic: Topic = {
          id: `top-${Date.now()}-${Math.random()}`,
          subjectId,
          slug: name.toLowerCase().replace(/\s+/g, '-'),
          name,
          sortOrder: 0,
          explainerCount: 0,
          masteryPct: 0,
        };
        subjectsDb = subjectsDb.map((s) => (s.id === subjectId ? { ...s, topics: [...s.topics, topic] } : s));
        return topic;
      }
      default:
        return {};
    }
  });
});

afterEach(() => {
  render(null, root);
  root.remove();
});

describe('UX live reactivity', () => {
  it('auto-renders explainers on fresh libraryChanged without clicking in chat and reloads on v1 -> v2', async () => {
    await act(() => void render(<App />, root));
    await settle();
    expect(root.querySelector('iframe')).toBeNull();

    // Non-arrival tutorEvent(explainer_updated) refreshes library without opening.
    await emitTutor({
      type: 'explainer_updated',
      conversation_id: 'conv-1',
      explainer_id: 'exp-1',
      slug: 'gravity',
      version: 1,
    });
    expect(root.querySelector('iframe')).toBeNull();

    await emitLibraryChanged({
      explainerId: 'exp-1',
      slug: 'gravity',
      version: 1,
      fresh: true,
      title: 'Gravity & Orbits',
    });

    const frameV1 = root.querySelector<HTMLIFrameElement>('iframe');
    expect(frameV1).not.toBeNull();
    expect(frameV1!.src).toBe('http://127.0.0.1:4123/s/tok-exp-1-v1/v/1/');
    expect(call).toHaveBeenCalledWith('open_explainer_showing', expect.objectContaining({ idOrSlug: 'exp-1', version: 1 }));

    // Patching the same explainer from v1 -> v2 reloads the stage smoothly in-place.
    explainersDb.set('exp-1', makeExplainer('exp-1', 'gravity', 'Gravity & Orbits (Updated)', 2));
    await emitLibraryChanged({
      explainerId: 'exp-1',
      slug: 'gravity',
      version: 2,
      fresh: true,
      title: 'Gravity & Orbits (Updated)',
    });

    const frameV2 = root.querySelector<HTMLIFrameElement>('iframe');
    expect(frameV2).not.toBeNull();
    expect(frameV2!.src).toBe('http://127.0.0.1:4123/s/tok-exp-1-v2/v/2/');
    expect(call).toHaveBeenCalledWith('open_explainer_showing', expect.objectContaining({ idOrSlug: 'exp-1', version: 2 }));
  });

  it('auto-renders on libraryChanged({ explainerId, slug, version, fresh: true }), reloads on v2, and ignores versionless deletes', async () => {
    await act(() => void render(<App />, root));
    await settle();
    expect(root.querySelector('iframe')).toBeNull();

    await emitLibraryChanged({ explainerId: 'exp-2', slug: 'photosynthesis', version: 1, fresh: true, title: 'Photosynthesis' });
    expect(root.querySelector<HTMLIFrameElement>('iframe')?.src).toBe('http://127.0.0.1:4123/s/tok-exp-2-v1/v/1/');

    explainersDb.set('exp-2', makeExplainer('exp-2', 'photosynthesis', 'Photosynthesis v2', 2));
    await emitLibraryChanged({ explainerId: 'exp-2', slug: 'photosynthesis', version: 2, fresh: true, title: 'Photosynthesis v2' });
    expect(root.querySelector<HTMLIFrameElement>('iframe')?.src).toBe('http://127.0.0.1:4123/s/tok-exp-2-v2/v/2/');

    // Deletion emits libraryChanged without a version and must never open the deleted item.
    call.mockClear();
    await emitLibraryChanged({ explainerId: 'exp-deleted', slug: 'gone' });
    expect(call).not.toHaveBeenCalledWith('open_explainer_showing', expect.objectContaining({ idOrSlug: 'exp-deleted' }));
  });

  it('immediately renders newly added subjects in NavRail and auto-expands subjects when a topic is added', async () => {
    await act(() => void render(<App />, root));
    await settle();

    // Add a subject via the + button in NavRail.
    const addSubjectBtn = root.querySelector<HTMLButtonElement>('button[aria-label="Add subject"]')!;
    await act(() => void addSubjectBtn.click());
    const subjectInput = root.querySelector<HTMLInputElement>('input[aria-label="New subject name"]')!;
    subjectInput.value = 'Astronomy';
    await act(() => void subjectInput.dispatchEvent(new Event('input', { bubbles: true })));
    await act(async () => {
      subjectInput.form!.dispatchEvent(new Event('submit', { bubbles: true, cancelable: true }));
    });
    await settle();

    expect(call).toHaveBeenCalledWith('upsert_subject', expect.objectContaining({ name: 'Astronomy' }));
    expect(root.querySelector('.rail')?.textContent).toContain('Astronomy');

    // Subject starts collapsed; adding a topic externally (e.g. tutor filing a lesson) auto-expands it.
    const subId = subjectsDb[0]!.id;
    expect(root.querySelector('.rail .twisty')?.getAttribute('aria-expanded')).toBe('false');
    subjectsDb = [
      {
        ...subjectsDb[0]!,
        topics: [
          {
            id: 'top-exo',
            subjectId: subId,
            slug: 'exoplanets',
            name: 'Exoplanets',
            sortOrder: 0,
            explainerCount: 1,
            masteryPct: 0,
          },
        ],
      },
    ];
    await emitLibraryChanged({});

    expect(root.querySelector('.rail .twisty')?.getAttribute('aria-expanded')).toBe('true');
    expect(root.querySelector('.rail')?.textContent).toContain('Exoplanets');

    // Adding a second topic via the inline + Topic button also keeps the subject expanded and shows it immediately.
    const addTopicBtn = [...root.querySelectorAll<HTMLButtonElement>('.rail-topics button')].find((b) =>
      b.textContent?.includes('Topic'),
    )!;
    await act(() => void addTopicBtn.click());
    const topicInput = root.querySelector<HTMLInputElement>('input[aria-label="New topic name"]')!;
    topicInput.value = 'Black Holes';
    await act(() => void topicInput.dispatchEvent(new Event('input', { bubbles: true })));
    await act(async () => {
      topicInput.form!.dispatchEvent(new Event('submit', { bubbles: true, cancelable: true }));
    });
    await settle();

    expect(call).toHaveBeenCalledWith('upsert_topic', { subjectId: subId, name: 'Black Holes' });
    expect(root.querySelector('.rail')?.textContent).toContain('Black Holes');
  });

  it('Ctrl+R, Cmd+R, and Refresh View menu run a full Kiosk-safe live refresh without unlocking Kiosk', async () => {
    kioskState = { ...kioskState, active: true };
    await act(() => void render(<App />, root));
    await settle();

    // Select a conversation and auto-open an explainer so every surface is live.
    const chatBtn = [...root.querySelectorAll<HTMLButtonElement>('.rail-section.chats button')].find((b) =>
      b.textContent?.includes('Physics Study'),
    )!;
    await act(() => void chatBtn.click());
    await settle();
    await emitLibraryChanged({
      explainerId: 'exp-1',
      slug: 'gravity',
      version: 1,
      fresh: true,
      title: 'Gravity & Orbits',
    });
    expect(root.querySelector('.kiosk-pill')).not.toBeNull();
    expect(root.querySelector('iframe')).not.toBeNull();

    // 1. Ctrl+R
    call.mockClear();
    const ctrlR = new KeyboardEvent('keydown', { key: 'r', ctrlKey: true, cancelable: true, bubbles: true });
    await act(() => {
      document.dispatchEvent(ctrlR);
    });
    await settle();

    expect(ctrlR.defaultPrevented).toBe(true);
    const ctrlCmds = call.mock.calls.map(([cmd]) => cmd);
    expect(ctrlCmds).toContain('list_subjects_tree');
    expect(ctrlCmds).toContain('get_study_stats');
    expect(ctrlCmds).toContain('list_conversations');
    expect(ctrlCmds).toContain('list_messages');
    expect(ctrlCmds).toContain('local_engine_status');
    expect(ctrlCmds).toContain('open_explainer_showing');
    expect(ctrlCmds).not.toContain('kiosk_disable');
    expect(root.querySelector('.kiosk-pill')).not.toBeNull();

    // 2. Cmd+R
    call.mockClear();
    const cmdR = new KeyboardEvent('keydown', { key: 'r', metaKey: true, cancelable: true, bubbles: true });
    await act(() => {
      document.dispatchEvent(cmdR);
    });
    await settle();

    expect(cmdR.defaultPrevented).toBe(true);
    const cmdCmds = call.mock.calls.map(([cmd]) => cmd);
    expect(cmdCmds).toContain('list_subjects_tree');
    expect(cmdCmds).toContain('get_study_stats');
    expect(cmdCmds).toContain('list_conversations');
    expect(cmdCmds).toContain('local_engine_status');
    expect(cmdCmds).toContain('open_explainer_showing');
    expect(cmdCmds).not.toContain('kiosk_disable');

    // 3. Native menu Refresh View event
    call.mockClear();
    await emitMenu('refresh_view');
    const menuCmds = call.mock.calls.map(([cmd]) => cmd);
    expect(menuCmds).toContain('list_subjects_tree');
    expect(menuCmds).toContain('get_study_stats');
    expect(menuCmds).toContain('list_conversations');
    expect(menuCmds).toContain('local_engine_status');
    expect(menuCmds).toContain('open_explainer_showing');
  });

  it('keeps the chat docked and the review queue intact while asking the tutor from a card or the graph', async () => {
    const card = (id: string) => ({
      id,
      explainerId: 'exp-1',
      explainerTitle: 'Gravity & Orbits',
      front: `front ${id}`,
      back: 'back',
      hint: null,
      easeFactor: 2.5,
      intervalDays: 0,
      repetitions: 0,
      lapses: 0,
      dueAt: 0,
      lastReviewedAt: null,
    });
    const base = call.getMockImplementation()!;
    call.mockImplementation(async (cmd: string, args: Record<string, unknown> = {}) => {
      if (cmd === 'list_due_flashcards') return [card('c1'), card('c2'), card('c3')];
      if (cmd === 'list_concept_graph') return { nodes: [], edges: [] };
      if (cmd === 'rate_flashcard') return { card: card(String(args.cardId)), prior: undefined };
      if (cmd === 'send_chat_message') return { userMessage: messagesDb.get('conv-1')![0] };
      return base(cmd, args);
    });
    await act(() => void render(<App />, root));
    await settle();

    const railLabels = [...root.querySelectorAll('.rail-list')[0]!.querySelectorAll('.rail-item')].map((b) => b.textContent);
    expect(railLabels.length).toBe(4);

    const railItem = (name: string) =>
      [...root.querySelectorAll<HTMLButtonElement>('.rail-item')].find((b) => b.textContent?.includes(name))!;
    await act(() => void railItem('Due Today').click());
    await settle();
    expect(root.querySelector('.studio .chat')).not.toBeNull();
    expect(root.querySelector('.studio .review')).not.toBeNull();
    const count = () => root.querySelector('.review-count')?.textContent;
    expect(count()).toBe('0 / 3');

    // Rate one card, then ask the tutor: the place is kept and the deck never unmounts.
    const deck = root.querySelector('.review');
    await act(() => void root.querySelector<HTMLButtonElement>('.flashcard')!.click());
    await act(() => void root.querySelector<HTMLButtonElement>('.rate-good')!.click());
    await settle();
    expect(count()).toBe('1 / 3');
    await act(() => void [...root.querySelectorAll<HTMLButtonElement>('.deck-meta .link')].find((b) => b.textContent?.includes('Ask'))!.click());
    await settle();
    expect(root.querySelector('.review')).toBe(deck);
    expect(count()).toBe('1 / 3');

    // Opening the source lesson and coming back resumes the same session.
    await act(() => void root.querySelector<HTMLButtonElement>('.deck-meta .link')!.click());
    await settle();
    expect(root.querySelector('.review')).toBeNull();
    await act(() => void railItem('Due Today').click());
    await settle();
    expect(count()).toBe('1 / 3');

    await act(() => void railItem('Concept Graph').click());
    await settle();
    expect(root.querySelector('.studio .chat')).not.toBeNull();
    expect(root.querySelector('.studio .graph')).not.toBeNull();
  });

  it('an older library answer never replaces a newer one', async () => {
    await act(() => void render(<App />, root));
    await settle();

    const base = call.getMockImplementation()!;
    let listCalls = 0;
    call.mockImplementation(async (cmd: string, args: Record<string, unknown> = {}) => {
      if (cmd === 'list_subjects_tree') {
        const snap = subjectsDb.map((s) => ({ ...s, topics: [...s.topics] }));
        if (++listCalls === 1) {
          await new Promise((r) => setTimeout(r, 300));
        }
        return snap;
      }
      return base(cmd, args);
    });

    await emitLibraryChanged({});
    await new Promise((r) => setTimeout(r, 150));

    subjectsDb = [
      {
        id: 'sub-astro',
        slug: 'astronomy',
        name: 'Astronomy',
        color: '#F7D16C',
        icon: 'book',
        sortOrder: 0,
        explainerCount: 0,
        topics: [],
      },
    ];
    await emitLibraryChanged({});

    await act(async () => {
      await new Promise((r) => setTimeout(r, 600));
    });
    await settle();

    expect(root.querySelector('.rail')?.textContent).toContain('Astronomy');
  });

  it('clears hidden background explainer context from ChatPane when switching to Review or Concept Graph', async () => {
    const base = call.getMockImplementation()!;
    call.mockImplementation(async (cmd: string, args: Record<string, unknown> = {}) => {
      if (cmd === 'list_due_flashcards') return [];
      if (cmd === 'list_concept_graph') return { nodes: [], edges: [] };
      if (cmd === 'send_chat_message') {
        return {
          userMessage: {
            id: `u-${Date.now()}`,
            conversationId: String(args.conversationId ?? 'conv-1'),
            role: 'user',
            content: String(args.content ?? ''),
            reasoning: null,
            toolCalls: [],
            attachments: [],
            createdAt: Date.now(),
          },
        };
      }
      return base(cmd, args);
    });

    const sendInComposer = async (text: string) => {
      const textarea = root.querySelector<HTMLTextAreaElement>('.composer textarea')!;
      textarea.value = text;
      await act(() => void textarea.dispatchEvent(new Event('input', { bubbles: true })));
      await act(async () => {
        textarea.form!.dispatchEvent(new Event('submit', { bubbles: true, cancelable: true }));
      });
      await settle();
    };

    await act(() => void render(<App />, root));
    await settle();

    // Open an explainer in Studio first.
    await sendInComposer('Show gravity');
    await emitLibraryChanged({
      explainerId: 'exp-1',
      slug: 'gravity',
      version: 1,
      fresh: true,
      title: 'Gravity & Orbits',
    });
    await emitTutor({ type: 'done', conversation_id: 'conv-1', message_id: 'a1' });
    expect(root.querySelector('.composer-context')?.textContent).toContain('Gravity & Orbits');

    // Switch to Review while the lesson remains in Studio background.
    const dueBtn = [...root.querySelectorAll<HTMLButtonElement>('.rail-item')].find((b) =>
      b.textContent?.includes('Due Today'),
    )!;
    await act(() => void dueBtn.click());
    await settle();

    expect(root.querySelector('.composer-context')).toBeNull();
    await sendInComposer('Help me review');
    const reviewSend = call.mock.calls.filter(([cmd]) => cmd === 'send_chat_message').at(-1)![1] as {
      activeExplainerId?: string;
    };
    expect(reviewSend.activeExplainerId).toBeUndefined();

    // Returning to Studio from Review restores the active explainer binding.
    const backBtn = [...root.querySelectorAll<HTMLButtonElement>('button')].find((b) =>
      b.textContent?.includes('Back to the studio'),
    )!;
    await act(() => void backBtn.click());
    await settle();
    expect(root.querySelector('.composer-context')?.textContent).toContain('Gravity & Orbits');

    // Switch to Concept Graph: still no stale Studio explainer bleed.
    const graphBtn = [...root.querySelectorAll<HTMLButtonElement>('.rail-item')].find((b) =>
      b.textContent?.includes('Concept Graph'),
    )!;
    await act(() => void graphBtn.click());
    await settle();

    expect(root.querySelector('.composer-context')).toBeNull();
    await sendInComposer('What should I study next?');
    const graphSend = call.mock.calls.filter(([cmd]) => cmd === 'send_chat_message').at(-1)![1] as {
      activeExplainerId?: string;
    };
    expect(graphSend.activeExplainerId).toBeUndefined();
  });
});
