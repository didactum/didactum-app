// @vitest-environment jsdom
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { EventHandlers } from '../src/api';
import { decideHandover, type Arrival, type PaneFacts } from '../src/lib/handover';
import type {
  ChatMessage,
  Conversation,
  ExplainerDetail,
  KioskStatus,
  LearnerProfile,
  LibraryChanged,
  OmlxStatus,
  ProfilesState,
  Settings,
  Showing,
  StudyStats,
  Subject,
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

const basePane: PaneFacts = {
  view: 'stage',
  openId: 'exp-1',
  openSlug: 'gravity',
  inUse: false,
  casting: false,
  typing: false,
  followedInTurn: null,
};

const baseArrival: Arrival = {
  id: 'exp-2',
  slug: 'photosynthesis',
  version: 1,
  title: 'Photosynthesis',
  kind: 'lesson',
  fromTurn: true,
};

describe('decideHandover', () => {
  it('what is in use is never replaced', () => {
    const cases: Array<[string, Partial<PaneFacts>, Partial<Arrival>, 'follow' | 'hold']> = [
      ['idle Library', { view: 'library', openId: null, openSlug: null }, {}, 'follow'],
      ['draft page', { view: 'draft', openId: null, openSlug: null }, {}, 'follow'],
      ['concept graph', { view: 'graph', openId: null, openSlug: null }, {}, 'follow'],
      ['living sheet', { view: 'sheet', openId: null, openSlug: null }, {}, 'follow'],
      ['untouched lesson and own turn', { view: 'stage', inUse: false }, { fromTurn: true }, 'follow'],
      ['untouched lesson and outside agent', { view: 'stage', inUse: false }, { fromTurn: false }, 'hold'],
      ['touched lesson (mid-quiz)', { view: 'stage', inUse: true }, { fromTurn: true }, 'hold'],
      ['narration started', { view: 'stage', inUse: true }, { fromTurn: true }, 'hold'],
      ['casting', { view: 'library', openId: null, openSlug: null, casting: true }, { fromTurn: true }, 'hold'],
      ['cast view', { view: 'cast', openId: null, openSlug: null }, { fromTurn: true }, 'hold'],
      ['review', { view: 'review', openId: null, openSlug: null }, { fromTurn: true }, 'hold'],
      ['source', { view: 'source', openId: 'exp-1', openSlug: 'gravity' }, { fromTurn: true }, 'hold'],
      ['typing in pane', { view: 'library', openId: null, openSlug: null, typing: true }, { fromTurn: true }, 'hold'],
      ['second artifact of one turn', { view: 'stage', inUse: false, followedInTurn: 'exp-1' }, { fromTurn: true }, 'hold'],
      ['newer version of an untouched lesson', { view: 'stage', inUse: false }, { id: 'exp-1', slug: 'gravity', version: 2, fromTurn: false }, 'follow'],
      ['newer version of a touched lesson', { view: 'stage', inUse: true }, { id: 'exp-1', slug: 'gravity', version: 2, fromTurn: true }, 'hold'],
    ];

    for (const [label, paneDelta, arrivalDelta, expected] of cases) {
      expect(
        decideHandover({ ...basePane, ...paneDelta }, { ...baseArrival, ...arrivalDelta }),
        label,
      ).toBe(expected);
    }
  });
});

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

const makeStats = (): StudyStats => ({
  totalExplainers: 2,
  totalSubjects: 0,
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

describe('App handover', () => {
  let root: HTMLDivElement;
  let subjectsDb: Subject[];
  let explainersDb: Map<string, ExplainerDetail>;
  let conversationsDb: Conversation[];
  let messagesDb: Map<string, ChatMessage[]>;
  let trailDb: Map<string, unknown[]>;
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

  const emitLibraryChanged = async (payload: LibraryChanged) => {
    await act(async () => {
      for (const sub of [...subscribers]) sub.libraryChanged?.(payload);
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
    // A lesson left open by the test before would come back on its own.
    globalThis.localStorage?.clear();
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
    trailDb = new Map();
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
        case 'omlx_status':
          return defaultOmlx;
        case 'kiosk_status':
          return kioskState;
        case 'get_learner_profile':
          return defaultProfile;
        case 'app_update_resume':
          return { conversationId: null };
        case 'list_subjects_tree':
          return subjectsDb;
        case 'get_study_stats':
          return makeStats();
        case 'list_explainers':
          return [...explainersDb.values()];
        case 'list_conversations':
          return [...conversationsDb];
        case 'list_conversation_trail':
          return [...(trailDb.get(String(args.conversationId)) ?? [])];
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
        default:
          return {};
      }
    });
  });

  afterEach(() => {
    render(null, root);
    root.remove();
  });

  it('filing a lesson leaves the pane alone', async () => {
    await act(() => void render(<App />, root));
    await settle();

    await emitLibraryChanged({
      explainerId: 'exp-2',
      slug: 'photosynthesis',
      version: 1,
      fresh: true,
      title: 'Photosynthesis',
    });
    expect(root.querySelector<HTMLIFrameElement>('iframe')?.src).toBe(
      'http://127.0.0.1:4123/s/tok-exp-2-v1/v/1/',
    );

    // Filing exp-1 emits libraryChanged with version but without fresh.
    await emitLibraryChanged({ explainerId: 'exp-1', slug: 'gravity', version: 1 });
    expect(root.querySelector<HTMLIFrameElement>('iframe')?.src).toBe(
      'http://127.0.0.1:4123/s/tok-exp-2-v1/v/1/',
    );
    expect(root.querySelector('.pane-line')).toBeNull();
  });

  it('a lesson in use stays and the new one is announced', async () => {
    await act(() => void render(<App />, root));
    await settle();

    // Select the conversation so tutor events drive an active turn.
    const chatBtn = [...root.querySelectorAll<HTMLButtonElement>('.rail-section.chats button')].find((b) =>
      b.textContent?.includes('Physics Study'),
    )!;
    await act(() => void chatBtn.click());
    await settle();

    // Open exp-2, then mark it in use by focusing its iframe and blurring window.
    await emitLibraryChanged({
      explainerId: 'exp-2',
      slug: 'photosynthesis',
      version: 1,
      fresh: true,
      title: 'Photosynthesis',
    });
    const frame = root.querySelector<HTMLIFrameElement>('iframe')!;
    expect(frame.src).toBe('http://127.0.0.1:4123/s/tok-exp-2-v1/v/1/');

    await act(() => {
      frame.focus();
      window.dispatchEvent(new Event('blur'));
    });

    // Start an active turn and finish exp-1 during it.
    await emitTutor({
      type: 'tool_started',
      conversation_id: 'conv-1',
      tool_id: 't-create',
      name: 'make',
      kind: 'lesson',
    });
    await emitLibraryChanged({
      explainerId: 'exp-1',
      slug: 'gravity',
      version: 1,
      fresh: true,
      title: 'Gravity & Orbits',
    });
    await emitTutor({
      type: 'tool_finished',
      conversation_id: 'conv-1',
      record: {
        id: 't-create',
        name: 'create_explainer',
        summary: 'Built Gravity & Orbits',
        explainerId: 'exp-1',
        ok: true,
      },
    });

    // The page in use stays; the new one is announced in .pane-line and the status region.
    expect(root.querySelector<HTMLIFrameElement>('iframe')?.src).toBe(
      'http://127.0.0.1:4123/s/tok-exp-2-v1/v/1/',
    );
    const paneLine = root.querySelector('.pane-line');
    expect(paneLine).not.toBeNull();
    expect(root.querySelector('.pane-line-wrap')?.classList.contains('inline')).toBe(false);
    expect(paneLine!.textContent).toContain('Ready: Gravity & Orbits');
    const status = root.querySelector('.pane-line-wrap [role="status"]');
    expect(status?.textContent).toBe('Ready: Gravity & Orbits');

    // Clicking Open hands over to exp-1 and clears .pane-line.
    const openBtn = [...paneLine!.querySelectorAll<HTMLButtonElement>('button')].find(
      (b) => b.textContent === 'Open',
    )!;
    await act(() => void openBtn.click());
    await settle();

    expect(root.querySelector<HTMLIFrameElement>('iframe')?.src).toBe(
      'http://127.0.0.1:4123/s/tok-exp-1-v1/v/1/',
    );
    expect(root.querySelector('.pane-line')).toBeNull();
  });

  it('a held new version is reachable from the timeline', async () => {
    await act(() => void render(<App />, root));
    await settle();
    const card = [...root.querySelectorAll<HTMLButtonElement>('.card .card-open')].find((c) =>
      c.textContent?.includes('Gravity'),
    )!;
    await act(() => void card.click());
    await settle();
    const frame = root.querySelector<HTMLIFrameElement>('iframe')!;
    await act(() => {
      frame.focus();
      window.dispatchEvent(new Event('blur'));
    });

    explainersDb.set('exp-1', makeExplainer('exp-1', 'gravity', 'Gravity & Orbits', 2));
    await emitLibraryChanged({
      explainerId: 'exp-1',
      slug: 'gravity',
      version: 2,
      fresh: true,
      title: 'Gravity & Orbits',
    });
    await act(async () => {
      await new Promise((r) => setTimeout(r, 200));
    });
    await settle();

    expect(root.querySelector('.pane-line')?.textContent).toContain('New version of Gravity & Orbits');
    await act(() => void root.querySelector<HTMLButtonElement>('.pane-line .icon-button')!.click());
    await settle();
    expect(root.querySelector('.pane-line')).toBeNull();

    const slider = root.querySelector<HTMLInputElement>('.timeline input[type="range"]')!;
    expect(slider).not.toBeNull();
    expect(slider.value).toBe('0');
    expect(slider.max).toBe('1');
    expect(root.querySelector('.timeline-when')?.textContent).toMatch(/^As it was /);

    await act(() => {
      slider.value = '1';
      slider.dispatchEvent(new Event('input', { bubbles: true }));
    });
    await act(async () => {
      await new Promise((r) => setTimeout(r, 100));
    });
    await settle();
    expect(root.querySelector<HTMLIFrameElement>('iframe')?.src).toBe(
      'http://127.0.0.1:4123/s/tok-exp-1-v2/v/2/',
    );
  });

  it('places arrivals and live work inline in the trail bar row when the trail bar is visible', async () => {
    const nowSec = Math.floor(Date.now() / 1000);
    trailDb.set('conv-1', [
      {
        id: 't1',
        conversationId: 'conv-1',
        seq: 1,
        explainerId: 'exp-2',
        slug: 'photosynthesis',
        title: 'Photosynthesis',
        kind: 'lesson',
        version: 1,
        currentVersion: 1,
        origin: 'made',
        messageId: 'm1',
        deleted: false,
        createdAt: nowSec,
      },
      {
        id: 't2',
        conversationId: 'conv-1',
        seq: 2,
        explainerId: 'exp-1',
        slug: 'gravity',
        title: 'Gravity & Orbits',
        kind: 'quiz',
        version: 1,
        currentVersion: 1,
        origin: 'made',
        messageId: 'm1',
        deleted: false,
        createdAt: nowSec + 1,
      },
    ]);

    await act(() => void render(<App />, root));
    await settle();

    const chatBtn = [...root.querySelectorAll<HTMLButtonElement>('.rail-section.chats button')].find((b) =>
      b.textContent?.includes('Physics Study'),
    )!;
    await act(() => void chatBtn.click());
    await settle();

    await emitLibraryChanged({
      explainerId: 'exp-2',
      slug: 'photosynthesis',
      version: 1,
      fresh: true,
      title: 'Photosynthesis',
    });
    const frame = root.querySelector<HTMLIFrameElement>('iframe')!;
    await act(() => {
      frame.focus();
      window.dispatchEvent(new Event('blur'));
    });

    // Live work streams inline in the same .stage-bar row as .trail-bar.
    await emitTutor({
      type: 'drafting',
      conversation_id: 'conv-1',
      draft_id: 'd-live-1',
      tool: 'create_explainer',
      title: 'Orbital Mechanics',
      outline: ['Kepler laws'],
      items: 0,
    });
    const stageBar = root.querySelector('.stage-bar');
    expect(stageBar).not.toBeNull();
    expect(stageBar!.querySelector('.trail-bar')).not.toBeNull();
    expect(stageBar!.querySelector('.pane-line-wrap.inline:not(.is-empty) .pane-line-work')).not.toBeNull();

    // A held arrival also stays inline in the same .stage-bar row.
    await emitLibraryChanged({
      explainerId: 'exp-1',
      slug: 'gravity',
      version: 1,
      fresh: true,
      title: 'Gravity & Orbits',
    });
    expect(stageBar!.querySelector('.pane-line-wrap.inline:not(.is-empty) .pane-line')).not.toBeNull();
  });

  it('clears a held arrival when the frame reaches that version and re-announces identical arrival text', async () => {
    await act(() => void render(<App />, root));
    await settle();
    const card = [...root.querySelectorAll<HTMLButtonElement>('.card .card-open')].find((c) =>
      c.textContent?.includes('Gravity'),
    )!;
    await act(() => void card.click());
    await settle();
    const frame = root.querySelector<HTMLIFrameElement>('iframe')!;
    await act(() => {
      frame.focus();
      window.dispatchEvent(new Event('blur'));
    });

    explainersDb.set('exp-1', makeExplainer('exp-1', 'gravity', 'Gravity & Orbits', 2));
    await emitLibraryChanged({
      explainerId: 'exp-1',
      slug: 'gravity',
      version: 2,
      fresh: true,
      title: 'Gravity & Orbits',
    });
    await act(async () => {
      await new Promise((r) => setTimeout(r, 150));
    });
    await settle();

    const status = root.querySelector('.pane-line-wrap [role="status"]')!;
    expect(status.textContent).toBe('New version of Gravity & Orbits');
    const firstNode = status.firstElementChild;
    expect(firstNode).not.toBeNull();

    // A second arrival with identical text (v3 of the same lesson) clears and re-announces.
    explainersDb.set('exp-1', makeExplainer('exp-1', 'gravity', 'Gravity & Orbits', 3));
    await emitLibraryChanged({
      explainerId: 'exp-1',
      slug: 'gravity',
      version: 3,
      fresh: true,
      title: 'Gravity & Orbits',
    });
    // Wait a frame for the clear -> re-insert cycle to complete.
    await act(async () => {
      await new Promise((r) => setTimeout(r, 150));
    });
    await settle();

    expect(status.textContent).toBe('New version of Gravity & Orbits');
    expect(status.firstElementChild).not.toBe(firstNode);
    expect(root.querySelector('.pane-line')?.textContent).toContain('New version of Gravity & Orbits');

    // Step the frame itself forward to v2 via the timeline (still < v3: line stays), then to v3 (line clears).
    const slider = () => root.querySelector<HTMLInputElement>('.timeline input[type="range"]')!;
    expect(slider()).not.toBeNull();
    await act(() => {
      slider().value = '1';
      slider().dispatchEvent(new Event('input', { bubbles: true }));
    });
    await settle();
    expect(root.querySelector<HTMLIFrameElement>('iframe')?.src).toBe(
      'http://127.0.0.1:4123/s/tok-exp-1-v2/v/2/',
    );
    expect(root.querySelector('.pane-line')).not.toBeNull();

    await act(() => {
      slider().value = '2';
      slider().dispatchEvent(new Event('input', { bubbles: true }));
    });
    await settle();
    expect(root.querySelector<HTMLIFrameElement>('iframe')?.src).toBe(
      'http://127.0.0.1:4123/s/tok-exp-1-v3/v/3/',
    );
    expect(root.querySelector('.pane-line')).toBeNull();
  });
});
