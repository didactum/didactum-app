// @vitest-environment jsdom
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { EventHandlers } from '../src/api';
import { deriveWork } from '../src/components/PaneLine';
import { setLocale, t } from '../src/i18n';
import { newTurn } from '../src/lib/stream';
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

const arabicProfile: LearnerProfile = {
  configured: true,
  who: 'Student',
  location: 'Earth',
  useCase: 'Study',
  level: 'Intermediate',
  answerLength: 'Concise',
  sources: 'Textbooks',
  hates: 'Fluff',
  risk: 'Low',
  language: 'ar',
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

const openLesson: ExplainerDetail = {
  id: 'exp-open',
  slug: 'gravity',
  title: 'الجاذبية',
  kind: 'lesson',
  difficulty: 'intermediate',
  summary: 'درس مفتوح',
  subjectId: null,
  subjectName: null,
  subjectColor: null,
  topicId: null,
  topicName: null,
  tags: ['physics'],
  pinned: false,
  masteryScore: 0.5,
  currentVersion: 1,
  dueCards: 0,
  createdAt: 1,
  updatedAt: 1,
  lastStudiedAt: null,
  state: null,
  stateRevision: 0,
  store: {},
  versions: [{ version: 1, note: 'v1', createdAt: 1 }],
  links: [],
  flashcards: [],
};

const openShowing: Showing = {
  token: 'tok-open-v1',
  url: 'http://127.0.0.1:4123/s/tok-open-v1/v/1/',
  explainer: openLesson,
};

const conversation: Conversation = {
  id: 'conv-ar',
  title: 'الفيزياء',
  subjectId: null,
  activeExplainerId: null,
  messageCount: 1,
  createdAt: 1,
  updatedAt: 2,
};

const messages: ChatMessage[] = [
  {
    id: 'm-ar-1',
    conversationId: 'conv-ar',
    role: 'user',
    content: 'اشرح لي الموجات المستقرة بدرس تفاعلي',
    reasoning: null,
    toolCalls: [],
    attachments: [],
    createdAt: 1,
  },
];

const kiosk: KioskStatus = {
  active: false,
  hasPassword: true,
  autoEnter: false,
  lockedUntilMs: null,
  failedAttempts: 0,
  supported: true,
};

describe('live work progress', () => {
  let root: HTMLDivElement;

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
    setLocale('ar');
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
    call.mockImplementation(async (cmd: string) => {
      switch (cmd) {
        case 'profiles_list':
          return defaultProfiles;
        case 'get_settings':
          return defaultSettings;
        case 'omlx_status':
          return defaultOmlx;
        case 'kiosk_status':
          return kiosk;
        case 'get_learner_profile':
          return arabicProfile;
        case 'app_update_resume':
          return { conversationId: null };
        case 'list_subjects_tree':
          return [];
        case 'get_study_stats':
          return stats;
        case 'list_explainers':
          return [openLesson];
        case 'list_conversations':
          return [conversation];
        case 'list_messages':
          return messages;
        case 'get_explainer':
          return openLesson;
        case 'open_explainer_showing':
          return openShowing;
        default:
          return {};
      }
    });
  });

  afterEach(() => {
    vi.useRealTimers();
    render(null, root);
    root.remove();
    setLocale('en');
  });

  it('shows elapsed time on a single-event draft turn and resets it on a later turn', async () => {
    vi.useFakeTimers();
    vi.setSystemTime(1_000);
    setLocale('en');

    let turnDone = false;
    const base = call.getMockImplementation()!;
    call.mockImplementation(async (cmd: string, args: Record<string, unknown> = {}) => {
      if (cmd === 'list_messages' && turnDone) {
        return [
          ...messages,
          {
            id: 'm-timer-1',
            conversationId: conversation.id,
            role: 'assistant',
            content: 'Done.',
            reasoning: null,
            toolCalls: [],
            attachments: [],
            createdAt: 2,
          },
        ];
      }
      return base(cmd, args);
    });

    await act(() => void render(<App />, root));
    await settle();

    const chatBtn = [...root.querySelectorAll<HTMLButtonElement>('.rail-section.chats button')].find((b) =>
      b.textContent?.includes('الفيزياء'),
    )!;
    await act(() => void chatBtn.click());
    await settle();

    // Advance past t=0 so performance.now() > 0 before Turn 1 starts.
    await act(async () => {
      await vi.advanceTimersByTimeAsync(1_000);
    });

    // Turn 1: a single drafting event opens DraftPage with no further render events.
    await emitTutor({
      type: 'drafting',
      conversation_id: conversation.id,
      draft_id: 'd-timer-1',
      tool: 'create_explainer',
      title: 'Waves',
      outline: [],
      items: 0,
    });

    expect(root.querySelector('.draft-page')).not.toBeNull();
    expect(root.querySelector('.draft-page .pane-line-elapsed')).toBeNull();

    await act(async () => {
      await vi.advanceTimersByTimeAsync(12_000);
    });
    expect(root.querySelector('.draft-page .pane-line-elapsed')?.textContent).toBe('0:12');

    turnDone = true;
    await emitTutor({
      type: 'done',
      conversation_id: conversation.id,
      message_id: 'm-timer-1',
    });
    expect(root.querySelector('.draft-page')).toBeNull();

    await act(async () => {
      await vi.advanceTimersByTimeAsync(20_000);
    });

    // Turn 2: starts fresh at 0:00 (must not show Turn 1's 0:32) and reaches 0:12 after 12 s.
    await emitTutor({
      type: 'drafting',
      conversation_id: conversation.id,
      draft_id: 'd-timer-2',
      tool: 'create_explainer',
      title: 'Optics',
      outline: [],
      items: 0,
    });

    expect(root.querySelector('.draft-page')).not.toBeNull();
    expect(root.querySelector('.draft-page .pane-line-elapsed')).toBeNull();

    await act(async () => {
      await vi.advanceTimersByTimeAsync(12_000);
    });
    expect(root.querySelector('.draft-page .pane-line-elapsed')?.textContent).toBe('0:12');
  });

  it('deriveWork shows work while load_skill is running and after it ends until a build finishes', () => {
    setLocale('en');
    const runningSkill = {
      ...newTurn(),
      tools: [{ id: 's1', name: 'load_skill', running: true, ok: true, summary: '', explainerId: null }],
    };
    expect(deriveWork({ turn: runningSkill, chatHidden: false, since: 1000 })).toEqual({
      label: t('chat.toolRunning'),
      items: 0,
      since: 1000,
    });

    const finishedSkill = {
      ...newTurn(),
      tools: [{ id: 's1', name: 'load_skill', running: false, ok: true, summary: '', explainerId: null }],
    };
    expect(deriveWork({ turn: finishedSkill, chatHidden: false, since: 1000 })).toEqual({
      label: t('chat.toolRunning'),
      items: 0,
      since: 1000,
    });

    const builtAfterSkill = {
      ...newTurn(),
      tools: [
        { id: 's1', name: 'load_skill', running: false, ok: true, summary: '', explainerId: null },
        { id: 'b1', name: 'create_explainer', running: false, ok: true, summary: '', explainerId: 'e1' },
      ],
    };
    expect(deriveWork({ turn: builtAfterSkill, chatHidden: false, since: 1000 })).toBeNull();
  });

  it('a lesson being written shows on the pane in any language', async () => {
    await act(() => void render(<App />, root));
    await settle();

    // Select the Arabic conversation and open an existing lesson on the stage.
    const chatBtn = [...root.querySelectorAll<HTMLButtonElement>('.rail-section.chats button')].find((b) =>
      b.textContent?.includes('الفيزياء'),
    )!;
    await act(() => void chatBtn.click());
    await settle();

    await emitLibraryChanged({
      explainerId: openLesson.id,
      slug: openLesson.slug,
      version: 1,
      fresh: true,
      title: openLesson.title,
    });
    expect(root.querySelector<HTMLIFrameElement>('iframe')?.src).toBe(openShowing.url);

    // Emit a live drafting update with a title and two headings.
    await emitTutor({
      type: 'drafting',
      conversation_id: conversation.id,
      draft_id: 'd-ar-1',
      tool: 'make',
      kind: 'lesson',
      title: 'الموجات المستقرة',
      outline: ['مقدمة في التراكب', 'العقد والبطون'],
      items: 0,
    });

    const paneLine = root.querySelector('.pane-line');
    expect(paneLine).not.toBeNull();
    expect(paneLine!.textContent).toContain(t('chat.tool.make.lesson'));
    expect(paneLine!.textContent).toContain('الموجات المستقرة');
    expect(paneLine!.textContent).toContain('العقد والبطون');

    const status = root.querySelector('.pane-line-wrap [role="status"]');
    expect(status?.textContent).toContain('الموجات المستقرة');
    expect(status?.textContent).not.toContain('العقد والبطون');

    // The open lesson frame stays untouched while the new draft streams.
    expect(root.querySelector<HTMLIFrameElement>('iframe')?.src).toBe(openShowing.url);

    // Keying on `kind` works equally for RANGE R2's `make` tool, and the sign ends when the work ends.
    await emitTutor({
      type: 'drafting',
      conversation_id: conversation.id,
      draft_id: 'd-ar-2',
      tool: 'make',
      kind: 'quiz',
      title: 'اختبار الموجات',
      outline: [],
      items: 3,
    });
    expect(root.querySelector('.pane-line')?.textContent).toContain(t('chat.tool.make.quiz'));
    expect(root.querySelector('.pane-line')?.textContent).toContain(t('live.count.questions', { n: 3 }));

    // Claude's allowlisted MCP tools `express` and `record` carry localized labels without needing `kind`.
    await emitTutor({
      type: 'drafting',
      conversation_id: conversation.id,
      draft_id: 'cl-1',
      tool: 'express',
      title: 'لوحة التداخل',
      outline: [],
      items: 0,
    });
    expect(root.querySelector('.pane-line')?.textContent).toContain(t('chat.tool.express'));
    expect(root.querySelector('.pane-line')?.textContent).toContain('لوحة التداخل');

    await emitTutor({
      type: 'drafting',
      conversation_id: conversation.id,
      draft_id: 'cl-2',
      tool: 'record',
      title: 'ملخص الموجات',
      outline: [],
      items: 0,
    });
    expect(root.querySelector('.pane-line')?.textContent).toContain(t('chat.tool.record'));
    expect(root.querySelector('.pane-line')?.textContent).toContain('ملخص الموجات');

    await emitTutor({
      type: 'done',
      conversation_id: conversation.id,
      message_id: 'm-ar-2',
    });
    expect(root.querySelector('.pane-line')).toBeNull();
  });
});
