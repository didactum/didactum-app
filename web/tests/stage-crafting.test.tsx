// @vitest-environment jsdom
// Guards the alive viewing-pane crafting indicator, iframe fullscreen/sandbox/reveal polish,
// and live hot-update boot toast.
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { EventHandlers } from '../src/api';
import { deriveStageCrafting, hasCreationIntent } from '../src/components/StageCraftingOverlay';
import type { HotReloadSessionState } from '../src/hooks/useAppUpdate';
import type {
  ChatMessage,
  Conversation,
  ExplainerDetail,
  KioskStatus,
  LearnerProfile,
  OmlxStatus,
  ProfilesState,
  Settings,
  Showing,
  StudyStats,
} from '../src/types';

const call = vi.hoisted(() => vi.fn());
const getCastStatus = vi.hoisted(() => vi.fn());
const subscribers = vi.hoisted(() => [] as EventHandlers[]);
const hotReloadSeed = vi.hoisted(() => ({ current: null as HotReloadSessionState | null }));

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
  consumeHotReloadState: async () => {
    const next = hotReloadSeed.current;
    hotReloadSeed.current = null;
    return next;
  },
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

const defaultOmlx: OmlxStatus = {
  installed: true,
  installSource: 'external',
  binaryPath: null,
  omlxVersion: '0.9.0',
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

const stats: StudyStats = {
  totalExplainers: 1,
  totalSubjects: 0,
  totalFlashcards: 0,
  dueFlashcards: 0,
  averageMastery: 0.5,
  totalQuizzesTaken: 0,
};

const makeExplainer = (id: string, slug: string, title: string, version = 1): ExplainerDetail => ({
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
  tags: ['physics'],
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
  versions: [{ version, note: `v${version}`, createdAt: 1 }],
  links: [],
  flashcards: [],
});

const makeShowing = (detail: ExplainerDetail): Showing => ({
  token: `tok-${detail.id}`,
  url: `http://127.0.0.1:4123/s/tok-${detail.id}/v/${detail.currentVersion}/`,
  explainer: detail,
});

const kioskState: KioskStatus = {
  active: false,
  hasPassword: true,
  autoEnter: false,
  lockedUntilMs: null,
  failedAttempts: 0,
  supported: true,
};

let root: HTMLDivElement;
let explainersDb: Map<string, ExplainerDetail>;
let conversationsDb: Conversation[];
let messagesDb: Map<string, ChatMessage[]>;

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
}) => {
  await act(async () => {
    for (const sub of [...subscribers]) sub.libraryChanged?.(payload);
  });
  await settle();
};

const sendInComposer = async (text: string) => {
  const textarea = root.querySelector<HTMLTextAreaElement>('.composer textarea')!;
  textarea.value = text;
  await act(() => void textarea.dispatchEvent(new Event('input', { bubbles: true })));
  await act(async () => {
    textarea.form!.dispatchEvent(new Event('submit', { bubbles: true, cancelable: true }));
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
  hotReloadSeed.current = null;
  explainersDb = new Map([['exp-1', makeExplainer('exp-1', 'gravity', 'Gravity & Orbits', 1)]]);
  conversationsDb = [];
  messagesDb = new Map();

  getCastStatus.mockReset();
  getCastStatus.mockResolvedValue({
    running: false,
    port: null,
    lanIp: null,
    url: null,
    httpsUrl: null,
    loopbackBaseUrl: null,
    streamToken: null,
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
      case 'omlx_status':
        return defaultOmlx;
      case 'kiosk_status':
        return kioskState;
      case 'get_learner_profile':
        return defaultProfile;
      case 'app_update_resume':
        return { conversationId: null };
      case 'list_subjects_tree':
        return [];
      case 'get_study_stats':
        return stats;
      case 'list_explainers':
        return [...explainersDb.values()];
      case 'list_conversations':
        return [...conversationsDb];
      case 'list_messages':
        return [...(messagesDb.get(String(args.conversationId)) ?? [])];
      case 'list_due_flashcards':
      case 'list_missed_concepts':
      case 'list_open_misconceptions':
        return [];
      case 'syllabus_get_active':
        return null;
      case 'list_concept_graph':
        return { nodes: [], edges: [] };
      case 'create_conversation': {
        const created: Conversation = {
          id: 'conv-1',
          title: 'New Chat',
          subjectId: null,
          activeExplainerId: null,
          messageCount: 0,
          createdAt: 1,
          updatedAt: 1,
        };
        conversationsDb = [created, ...conversationsDb];
        messagesDb.set(created.id, []);
        return created;
      }
      case 'send_chat_message': {
        const convId = String(args.conversationId);
        const msg: ChatMessage = {
          id: `msg-${Date.now()}`,
          conversationId: convId,
          role: 'user',
          content: String(args.content ?? ''),
          reasoning: null,
          toolCalls: [],
          attachments: [],
          createdAt: 1,
        };
        messagesDb.set(convId, [...(messagesDb.get(convId) ?? []), msg]);
        return { userMessage: msg };
      }
      case 'get_explainer': {
        const key = String(args.idOrSlug);
        const found = explainersDb.get(key) ?? [...explainersDb.values()].find((e) => e.slug === key);
        if (!found) throw new Error(`unknown explainer ${key}`);
        return found;
      }
      case 'open_explainer_showing': {
        const key = String(args.idOrSlug);
        const found = explainersDb.get(key) ?? [...explainersDb.values()].find((e) => e.slug === key);
        if (!found) throw new Error(`unknown explainer ${key}`);
        return makeShowing(found);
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

describe('deriveStageCrafting & intent detection', () => {
  it('matches explicit creation prompts and rejects plain chat questions', () => {
    expect(hasCreationIntent('Build an interactive lesson on Fourier transforms')).toBe(true);
    expect(hasCreationIntent('Create a slide deck about cell division')).toBe(true);
    expect(hasCreationIntent('Generate a quiz on optics')).toBe(true);
    expect(hasCreationIntent('Make an animation showing planetary orbits')).toBe(true);
    expect(hasCreationIntent('What is photosynthesis?')).toBe(false);
    expect(hasCreationIntent('Can you explain gravity simply?')).toBe(false);
    expect(hasCreationIntent('Make sure you explain the quiz answer')).toBe(false);
  });

  it('keeps crafting alive after load_skill finishes until a creation tool finishes', () => {
    const afterSkill = deriveStageCrafting({
      turn: {
        thinking: '',
        text: '',
        status: 'streaming',
        error: null,
        tools: [{ id: 't1', name: 'load_skill', running: false, ok: true, summary: 'loaded', explainerId: null }],
      },
      hasOpenTarget: false,
    });
    expect(afterSkill).toEqual({ phase: 'building', toolName: 'load_skill' });

    const afterBuilt = deriveStageCrafting({
      turn: {
        thinking: '',
        text: 'All set!',
        status: 'streaming',
        error: null,
        tools: [
          { id: 't1', name: 'load_skill', running: false, ok: true, summary: 'loaded', explainerId: null },
          { id: 't2', name: 'make', kind: 'lesson', running: false, ok: true, summary: 'created', explainerId: 'exp-1' },
        ],
      },
      hasOpenTarget: true,
      targetTitle: 'Gravity & Orbits',
    });
    expect(afterBuilt).toBeNull();
  });
});

describe('StageCraftingOverlay & ExplainerStage polish in App', () => {
  it('never hijacks plain chat turns, activates immediately for creation prompts, and lets the learner return to Library', async () => {
    await act(() => void render(<App />, root));
    await settle();

    // Plain chat turn keeps LibraryView visible.
    await sendInComposer('What is photosynthesis?');
    expect(root.querySelector('[data-testid="stage-crafting-stage"]')).toBeNull();
    expect(root.querySelector('.library')).not.toBeNull();
    await emitTutor({ type: 'done', conversation_id: 'conv-1', message_id: 'a1' });

    // Creation intent activates the crafting canvas immediately before any tool starts.
    await sendInComposer('Build an interactive lesson on gravity');
    const stage = root.querySelector('[data-testid="stage-crafting-stage"]');
    expect(stage).not.toBeNull();
    expect(stage!.getAttribute('data-phase')).toBe('thinking');
    expect(stage!.querySelector('[data-step="thinking"]')?.getAttribute('data-status')).toBe('active');
    expect(stage!.querySelector('[data-step="skill"]')).toBeNull();
    expect(stage!.querySelector('.crafting-sub')).toBeNull();
    expect(stage!.querySelector('.crafting-orb')).toBeNull();

    // Internal load_skill stays hidden from both StageCrafting steps and ChatPane tool pills.
    await emitTutor({ type: 'tool_started', conversation_id: 'conv-1', tool_id: 't-skill', name: 'load_skill' });
    expect(root.querySelector('[data-step="skill"]')).toBeNull();
    expect(root.querySelector('.crafting-sub')).toBeNull();
    expect(root.querySelector('[data-step="thinking"]')?.getAttribute('data-status')).toBe('active');
    expect(root.querySelector('[data-testid="stage-crafting-stage"]')!.textContent).not.toContain('blueprint');
    expect(root.querySelectorAll('.chat .tool-pill')).toHaveLength(0);

    // Tool progression upgrades phase to building.
    await emitTutor({ type: 'tool_started', conversation_id: 'conv-1', tool_id: 't-create', name: 'make', kind: 'lesson' });
    expect(root.querySelector('[data-testid="stage-crafting-stage"]')?.getAttribute('data-phase')).toBe('building');
    expect(root.querySelector('[data-step="thinking"]')?.getAttribute('data-status')).toBe('done');
    expect(root.querySelector('[data-step="building"]')?.getAttribute('data-status')).toBe('active');

    // Quiet "Back to Library" action lets the learner browse while the tutor keeps building.
    const backBtn = root.querySelector<HTMLButtonElement>('button[data-action="back-to-library"]')!;
    await act(() => void backBtn.click());
    expect(root.querySelector('[data-testid="stage-crafting-stage"]')).toBeNull();
    expect(root.querySelector('.library')).not.toBeNull();

    // Once the lesson lands, the stage auto-opens with fullscreen + safe sandbox + fade-in reveal.
    await emitLibraryChanged({
      explainerId: 'exp-1',
      slug: 'gravity',
      version: 1,
      fresh: true,
      title: 'Gravity & Orbits',
    });
    const iframe = root.querySelector<HTMLIFrameElement>('.board iframe');
    expect(iframe).not.toBeNull();
    expect(iframe!.getAttribute('allow')).toBe('fullscreen');
    expect(iframe!.hasAttribute('allowfullscreen')).toBe(true);
    expect(iframe!.getAttribute('sandbox')).not.toContain('allow-same-origin');
    expect(iframe!.classList.contains('is-ready')).toBe(false);

    await act(() => void iframe!.dispatchEvent(new Event('load')));
    expect(iframe!.classList.contains('is-ready')).toBe(true);
    // The stage header alone names the lesson.
    expect(root.querySelector('.stage-head h1')!.textContent).toBe('Gravity & Orbits');
    expect(root.querySelector('.titlebar-title')!.textContent).toBe('');
  });

  it('floats a non-blocking crafting pill over an already-open ExplainerStage during make', async () => {
    await act(() => void render(<App />, root));
    await settle();

    // Open an existing explainer first.
    await emitLibraryChanged({
      explainerId: 'exp-1',
      slug: 'gravity',
      version: 1,
      fresh: true,
      title: 'Gravity & Orbits',
    });
    expect(root.querySelector('.board iframe')).not.toBeNull();

    // Start a turn that runs make while an explainer is open.
    await sendInComposer('Add an orbital velocity slider');
    await emitTutor({ type: 'tool_started', conversation_id: 'conv-1', tool_id: 't-make', name: 'make', kind: 'lesson' });

    const iframe = root.querySelector('.board iframe');
    const pill = root.querySelector('[data-testid="stage-crafting-pill"]');
    expect(iframe).not.toBeNull();
    expect(pill).not.toBeNull();
    expect(pill!.getAttribute('data-phase')).toBe('building');
    expect(pill!.textContent).toContain('Crafting new lesson');

    // Finishing the turn clears the pill while keeping the iframe live.
    await emitTutor({ type: 'done', conversation_id: 'conv-1', message_id: 'a2' });
    expect(root.querySelector('[data-testid="stage-crafting-pill"]')).toBeNull();
    expect(root.querySelector('.board iframe')).not.toBeNull();
  });

  it('shows a celebratory toast on boot after a live hot update restores session state', async () => {
    hotReloadSeed.current = {
      conversationId: null,
      activeExplainerId: null,
      mode: 'studio',
      filter: { view: 'all' },
      castStageOpen: false,
      focus: false,
      draft: 'keep my draft',
      reloaded: true,
      updatedVersion: '0.3.1',
    };

    await act(() => void render(<App />, root));
    await settle();

    const toast = root.querySelector('.toasts .toast');
    expect(toast).not.toBeNull();
    expect(toast!.textContent).toContain('0.3.1');
  });

  it('clears hidden background explainer context from ChatPane when switching to Review or Concept Graph', async () => {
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
