// Shared by the tests that boot <App />. Each vi.mock factory loads this with `await import`,
// so it must never import src/app.
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { vi } from 'vitest';
import type { EventHandlers } from '../src/api';
import type {
  ExplainerDetail,
  KioskStatus,
  LearnerProfile,
  LessonBuild,
  LibraryChanged,
  LocalEngineStatus,
  ProfilesState,
  Settings,
  StudyStats,
} from '../src/types';

export const call = vi.fn();
const getCastStatus = vi.fn();
const subscribers: EventHandlers[] = [];
const offline = (why: string) => vi.fn(() => Promise.reject(new Error(why)));

export const apiMock = {
  call,
  errorText: (e: unknown) => (e instanceof Error ? e.message : String(e)),
  getCastStatus,
  setCastSight: vi.fn(),
  startCast: vi.fn(),
  stopCast: vi.fn(),
  getEnginesStatus: offline('not unified'),
  getAgyStatus: offline('no agy'),
  getClaudeStatus: offline('no claude'),
  subscribeEvents: (handlers: EventHandlers) => {
    subscribers.push(handlers);
    return () => {
      const idx = subscribers.indexOf(handlers);
      if (idx >= 0) subscribers.splice(idx, 1);
    };
  },
};

export const updateMock = {
  consumeHotReloadState: async () => null,
  useHotUpdateReload: () => {},
  useAppUpdate: () => ({ update: null, applying: false, restart: () => {} }),
};

export const telemetryMock = {
  installErrorReporting: () => () => {},
  reportExplainer: () => {},
};

const settings: Settings = { theme: 'dark', offlineMode: true, activeModel: 'inkling-26b', onboardingCompleted: true };

const localEngine: LocalEngineStatus = {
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

export const profile: LearnerProfile = {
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

const profiles: ProfilesState = {
  activeProfileId: 'p1',
  profiles: [{ id: 'p1', name: 'Learner 1', color: '#4f46e5', createdAt: 1, lastUsedAt: 1 }],
};

const kiosk: KioskStatus = {
  active: false,
  hasPassword: true,
  autoEnter: false,
  lockedUntilMs: null,
  failedAttempts: 0,
  supported: true,
};

const stats: StudyStats = {
  totalExplainers: 2,
  totalSubjects: 0,
  totalFlashcards: 0,
  dueFlashcards: 0,
  averageMastery: 0.5,
  totalQuizzesTaken: 0,
};

const castOff = {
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
};

type Answers = Record<string, (args: Record<string, unknown>) => unknown>;

/** What a booted app asks for, plus `own`: a test's library and conversations, or a replacement. */
export function answerCalls(own: Answers): void {
  const answers: Answers = {
    profiles_list: () => profiles,
    get_settings: () => settings,
    local_engine_status: () => localEngine,
    kiosk_status: () => kiosk,
    get_learner_profile: () => profile,
    app_update_resume: () => ({ conversationId: null }),
    list_subjects_tree: () => [],
    get_study_stats: () => stats,
    ...own,
  };
  call.mockImplementation(async (cmd: string, args: Record<string, unknown> = {}) =>
    answers[cmd] ? answers[cmd](args) : {},
  );
}

export const makeExplainer = (id: string, slug: string, title: string, version = 1): ExplainerDetail => ({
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
  versions: Array.from({ length: version }, (_, i) => ({ version: i + 1, note: `v${i + 1}`, createdAt: i + 1 })),
  links: [],
  flashcards: [],
});

/** jsdom has neither modal dialogs nor scrolling. */
export function stubDom(): void {
  HTMLDialogElement.prototype.showModal = function () {
    this.setAttribute('open', '');
  };
  HTMLDialogElement.prototype.close = function () {
    this.removeAttribute('open');
  };
  Element.prototype.scrollIntoView = () => {};
  Element.prototype.scrollTo = () => {};
}

/** A clean window with an empty root to render the app into. */
export function setupApp(): HTMLDivElement {
  stubDom();
  // A lesson left open by the test before would come back on its own.
  globalThis.localStorage?.clear();
  subscribers.length = 0;
  getCastStatus.mockReset();
  getCastStatus.mockResolvedValue(castOff);
  call.mockReset();
  return document.body.appendChild(document.createElement('div'));
}

export function teardownApp(root: HTMLElement): void {
  render(null, root);
  root.remove();
}

export const settle = () =>
  act(async () => {
    for (let i = 0; i < 8; i++) await Promise.resolve();
  });

/** Any one backend event, to everything that listens. */
export function emit<K extends keyof EventHandlers>(name: K, payload: Parameters<NonNullable<EventHandlers[K]>>[0]): void {
  for (const sub of [...subscribers]) (sub[name] as ((p: typeof payload) => void) | undefined)?.(payload);
}

export async function emitTutor(event: unknown): Promise<void> {
  await act(async () => {
    for (const sub of [...subscribers]) sub.tutorEvent?.(event);
  });
  await settle();
}

export async function emitStageRpcOps(event: { delta: Record<string, unknown>; betGate?: boolean }): Promise<void> {
  await act(async () => {
    for (const sub of [...subscribers]) sub.stageRpcOps?.(event);
  });
  await settle();
}

export async function emitLibraryChanged(payload: LibraryChanged): Promise<void> {
  await act(async () => {
    for (const sub of [...subscribers]) sub.libraryChanged?.(payload);
  });
  await settle();
}

export async function emitLessonBuild(build: LessonBuild): Promise<void> {
  await act(async () => {
    for (const sub of [...subscribers]) sub.lessonBuild?.(build);
  });
  await settle();
}

export async function emitReconnected(): Promise<void> {
  await act(async () => {
    for (const sub of [...subscribers]) sub.reconnected?.();
  });
  await settle();
}

export async function openChat(root: HTMLElement, title: string): Promise<void> {
  const chat = [...root.querySelectorAll<HTMLButtonElement>('.rail-section.chats button')].find((b) =>
    b.textContent?.includes(title),
  )!;
  await act(() => void chat.click());
  await settle();
}

/** The learner starts working inside the lesson frame. */
export async function touch(frame: HTMLIFrameElement): Promise<void> {
  await act(() => {
    frame.focus();
    window.dispatchEvent(new Event('blur'));
  });
}
