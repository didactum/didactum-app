// @vitest-environment jsdom
// Guards SensoryPresence UI invariants:
// 1. Incoming castFrame never hijacks an open ExplainerStage; shows a calm presence pill with
//    unread coach note count that jumps to CastStage on click.
// 2. ChatPane renders crisp localized tool labels for create_slideshow, load_skill, and
//    save_learner_profile.
// 3. CastStage Moment Replay jumps to the exact snapshot and offers 1-tap "Ask Tutor about this moment".
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { EventHandlers } from '../src/api';
import type {
  CastSightState,
  CastSnapshot,
  CastStatus,
  ExplainerDetail,
  LearnerProfile,
  LocalEngineStatus,
  ProfilesState,
  Settings,
  Showing,
  StudyStats,
} from '../src/types';

const call = vi.hoisted(() => vi.fn());
const getCastStatus = vi.hoisted(() => vi.fn());
const getCastSightStatus = vi.hoisted(() => vi.fn());
const listCastSnapshots = vi.hoisted(() => vi.fn());
const subscribers = vi.hoisted(() => [] as EventHandlers[]);

vi.mock('../src/api', () => ({
  call,
  errorText: (e: unknown) => (e instanceof Error ? e.message : String(e)),
  getCastStatus,
  getCastSightStatus,
  listCastSnapshots,
  setCastSight: vi.fn(),
  startCast: vi.fn(),
  stopCast: vi.fn(),
  captureCastNow: vi.fn(),
  clearCastSnapshots: vi.fn(),
  setCastSightPaused: vi.fn(),
  analyzeCastSightNow: vi.fn(),
  dismissCastSight: vi.fn(),
  recordCastTranscript: vi.fn(() => Promise.resolve({})),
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
import { CastStage } from '../src/components/CastStage';
import { ChatPane } from '../src/components/ChatPane';
import type { Chat } from '../src/hooks/useChat';
import { setLocale } from '../src/i18n';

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

const sampleExplainer: ExplainerDetail = {
  id: 'exp-1',
  slug: 'calculus',
  title: 'Chain Rule',
  kind: 'lesson',
  difficulty: 'intermediate',
  summary: 'Derivatives of composite functions',
  subjectId: null,
  subjectName: null,
  subjectColor: null,
  topicId: null,
  topicName: null,
  tags: ['math'],
  pinned: false,
  masteryScore: 0.6,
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

const sampleShowing: Showing = {
  token: 'tok-exp-1-v1',
  url: 'http://127.0.0.1:4123/s/tok-exp-1-v1/v/1/',
  explainer: sampleExplainer,
};

const sampleStats: StudyStats = {
  totalExplainers: 1,
  totalSubjects: 0,
  totalFlashcards: 0,
  dueFlashcards: 0,
  averageMastery: 0.6,
  totalQuizzesTaken: 0,
};

const runningCastStatus: CastStatus = {
  running: true,
  port: 49200,
  lanIp: '127.0.0.1',
  url: 'http://127.0.0.1:49200/cast?pin=123456',
  httpsUrl: null,
  loopbackBaseUrl: 'http://127.0.0.1:49201',
  streamToken: 'streamtok',
  pin: '123456',
  sessionToken: 'sess',
  qrSvg: null,
  connectedDevice: 'Student iPad',
  lastFrameAt: 1700000000,
  frameSeq: 3,
  width: 1280,
  height: 720,
  sightEnabled: true,
  captureIntervalSecs: 15,
  snapshotCount: 2,
  airplayReady: false,
  dialReady: false,
};

let root: HTMLDivElement;

const settle = () =>
  act(async () => {
    for (let i = 0; i < 8; i++) await Promise.resolve();
  });

beforeEach(() => {
  setLocale('en');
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
  getCastStatus.mockResolvedValue({ ...runningCastStatus, running: false, connectedDevice: null, frameSeq: 0 });
  getCastSightStatus.mockReset();
  getCastSightStatus.mockResolvedValue({
    status: 'watching',
    enabled: true,
    lastAnalyzedSeq: 0,
    latestSettledSeq: 0,
    lagFrames: 0,
    lastAnalyzedAt: null,
    lastLatencyMs: null,
    currentFeedback: null,
    timeline: [],
    recentUtterances: [],
    error: null,
  } satisfies CastSightState);
  listCastSnapshots.mockReset();
  listCastSnapshots.mockResolvedValue([]);

  call.mockReset();
  call.mockImplementation(async (cmd: string) => {
    switch (cmd) {
      case 'profiles_list':
        return defaultProfiles;
      case 'get_settings':
        return defaultSettings;
      case 'local_engine_status':
        return defaultLocalEngine;
      case 'kiosk_status':
        return {
          active: false,
          hasPassword: false,
          autoEnter: false,
          lockedUntilMs: null,
          failedAttempts: 0,
          supported: true,
        };
      case 'get_learner_profile':
        return defaultProfile;
      case 'app_update_resume':
        return { conversationId: null };
      case 'list_subjects_tree':
        return [];
      case 'get_study_stats':
        return sampleStats;
      case 'list_explainers':
        return [sampleExplainer];
      case 'list_conversations':
        return [];
      case 'list_messages':
        return [];
      case 'get_explainer':
        return sampleExplainer;
      case 'open_explainer_showing':
        return sampleShowing;
      default:
        return {};
    }
  });
});

afterEach(() => {
  render(null, root);
  root.remove();
});

describe('SensoryPresence UI', () => {
  it('does not hijack an active ExplainerStage when castFrame arrives and offers a presence pill to jump to CastStage', async () => {
    await act(() => void render(<App />, root));
    await settle();

    // Open an explainer on stage first.
    await act(async () => {
      for (const sub of [...subscribers]) {
        sub.libraryChanged?.({
          explainerId: 'exp-1',
          slug: 'calculus',
          version: 1,
          fresh: true,
          title: 'Calculus',
        });
      }
    });
    await settle();
    expect(root.querySelector('iframe')).not.toBeNull();
    expect(root.querySelector('.cast-stage')).toBeNull();

    // Cast starts and incoming frames + proactive coach note arrive while studying the explainer.
    await act(async () => {
      for (const sub of [...subscribers]) {
        sub.castStatus?.(runningCastStatus);
        sub.castFrame?.({
          deviceName: 'Student iPad',
          width: 1280,
          height: 720,
          frameSeq: 1,
          capturedCount: 1,
          capturedNewSnapshot: true,
          capturedAt: 1700000010,
        });
        sub.castSightUpdate?.({
          status: 'caught_up',
          enabled: true,
          lastAnalyzedSeq: 1,
          latestSettledSeq: 1,
          lagFrames: 0,
          lastAnalyzedAt: 1700000011,
          lastLatencyMs: 320,
          currentFeedback: {
            snapshotId: 'snap-1',
            seq: 1,
            capturedAt: 1700000010,
            analyzedAt: 1700000011,
            deviceName: 'Student iPad',
            verdict: 'nudge',
            headline: 'Check the inner derivative',
            feedback: 'Remember to multiply by the derivative of the inside function.',
            observation: 'Applied power rule without inner derivative.',
            suggestedPrompt: 'Walk me through the inner derivative',
            topic: 'Chain Rule',
          },
          timeline: [
            {
              seq: 1,
              snapshotId: 'snap-1',
              capturedAt: 1700000010,
              observation: 'Applied power rule without inner derivative.',
              verdict: 'nudge',
            },
          ],
          error: null,
        });
      }
    });
    await settle();

    // Stage MUST still show the Explainer iframe (never hijacked!).
    expect(root.querySelector('iframe')).not.toBeNull();
    expect(root.querySelector('.cast-stage')).toBeNull();

    // Calm presence pill shows Casting + 1 new coach note, and opens CastStage when clicked.
    const pill = root.querySelector<HTMLButtonElement>('.cast-presence-pill');
    expect(pill).not.toBeNull();
    expect(pill!.textContent).toContain('Casting · 1 new coach note');

    await act(() => void pill!.click());
    await settle();
    expect(root.querySelector('.cast-stage')).not.toBeNull();
    expect(root.querySelector('.cast-presence-pill')).toBeNull();
  });

  it('renders localized ChatPane labels for make(slideshow) and save_learner_profile while suppressing load_skill and plan', async () => {
    const stubChat: Chat = {
      conversations: [],
      activeId: 'conv-1',
      messages: [],
      turn: {
        turnId: 't', status: 'streaming',
        text: '',
        thinking: '',
        tools: [
          { id: 't1', name: 'make', kind: 'slideshow', summary: '', running: true, ok: true, explainerId: null },
          { id: 't2', name: 'load_skill', summary: '', running: true, ok: true, explainerId: null },
          { id: 't2b', name: 'plan', summary: '', running: true, ok: true, explainerId: null },
          { id: 't3', name: 'save_learner_profile', summary: '', running: true, ok: true, explainerId: null },
          { id: 't4', name: 'inspect_attachment', summary: '', running: true, ok: true, explainerId: null },
        ],
        error: null,
      },
      draft: '',
      attachments: [],
      focusRequest: 0,
      setDraft: () => {},
      prefill: () => {},
      select: async () => {},
      remove: async () => {},
      addFiles: async () => {},
      removeAttachment: () => {},
      ingestAirDrop: async () => ({
        id: 'a1',
        conversationId: null,
        messageId: null,
        filename: 'a.png',
        mimeType: 'image/png',
        byteSize: 1,
        pageCount: null,
        createdAt: 1,
      }),
      send: async () => {},
      retry: async () => {},
      stop: async () => {},
      handleEvent: () => null,
      refresh: async () => {},
      resync: async () => {},
      refreshConversations: async () => {},
    };

    await act(
      () =>
        void render(
          <ChatPane
            chat={stubChat}
            aiReady
            tutorName="Tutor"
            activeExplainer={null}
            onOpenExplainer={() => {}}
            thinking={false}
            onThinking={() => {}}
          />,
          root,
        ),
    );

    const pills = [...root.querySelectorAll('.tool-pill')].map((el) => el.textContent ?? '');
    expect(pills).toContain('Building a slide deck…');
    expect(pills).not.toContain('Loading a teaching skill…');
    expect(pills).toContain('Saving your learning profile…');
    expect(pills).toContain('Reading your file…');
    expect(pills).toHaveLength(3);
    expect(pills.join(' ')).not.toContain('_');
  });

  it('replays a clicked moment screenshot in CastStage and fires 1-tap Ask Tutor about this moment', async () => {
    const snaps: CastSnapshot[] = [
      {
        id: 'snap-1',
        seq: 1,
        capturedAt: 1700000001,
        deviceName: 'Student iPad',
        mimeType: 'image/jpeg',
        sizeBytes: 1000,
        changeScore: 64,
        path: '/tmp/s1.jpg',
      },
      {
        id: 'snap-2',
        seq: 2,
        capturedAt: 1700000015,
        deviceName: 'Student iPad',
        mimeType: 'image/jpeg',
        sizeBytes: 1200,
        changeScore: 22,
        path: '/tmp/s2.jpg',
      },
    ];
    listCastSnapshots.mockResolvedValue(snaps);
    getCastSightStatus.mockResolvedValue({
      status: 'caught_up',
      enabled: true,
      lastAnalyzedSeq: 2,
      latestSettledSeq: 2,
      lagFrames: 0,
      lastAnalyzedAt: Math.floor(Date.now() / 1000) - 2,
      lastLatencyMs: 280,
      currentFeedback: {
        snapshotId: 'snap-2',
        seq: 2,
        capturedAt: 1700000015,
        analyzedAt: Math.floor(Date.now() / 1000) - 2,
        deviceName: 'Student iPad',
        verdict: 'misconception',
        headline: 'Check sign distribution',
        feedback: 'Multiplying -2 by -3 gives +6.',
        observation: 'Wrote -2x - 6 instead of -2x + 6.',
        suggestedPrompt: 'Explain distributing negatives',
        topic: 'Algebra',
      },
      timeline: [
        {
          seq: 1,
          snapshotId: 'snap-1',
          capturedAt: 1700000001,
          observation: 'Started factoring quadratic equation',
          verdict: 'on_track',
        },
        {
          seq: 2,
          snapshotId: 'snap-2',
          capturedAt: 1700000015,
          observation: 'Wrote -2x - 6 instead of -2x + 6.',
          verdict: 'misconception',
        },
      ],
      recentUtterances: [
        {
          seq: 1,
          source: 'cast_sender',
          startedAtMs: 1000,
          endedAtMs: 2500,
          isFinal: true,
          text: 'wait, why did that sign flip?',
          linkedSnapshotId: 'snap-2',
        },
      ],
      error: null,
    } satisfies CastSightState);

    const onAsk = vi.fn();
    await act(
      () =>
        void render(
          <CastStage
            status={runningCastStatus}
            frameTick={2}
            tutorName="Tutor"
            onClose={() => {}}
            onStop={() => {}}
            onToggleSight={() => {}}
            onAskAboutScreen={onAsk}
            onBuildDeck={() => {}}
          />,
          root,
        ),
    );
    await settle();

    await act(() => void root.querySelector<HTMLButtonElement>('.cast-sight-toggle')!.click());

    // Session arc brief & voice transcript are visible.
    expect(root.textContent).toContain('Watched 2 steps · Caught up');
    expect(root.textContent).toContain('wait, why did that sign flip?');

    // Click earlier moment #1 chip -> jumps preview to snap-1 & shows 1-tap Ask Tutor about this moment!
    const moment1 = [...root.querySelectorAll<HTMLButtonElement>('.cast-moment-chip')].find((b) =>
      b.textContent?.includes('#1'),
    )!;
    await act(() => void moment1.click());
    await settle();

    const previewImg = root.querySelector<HTMLImageElement>('.cast-frame-img');
    expect(previewImg?.src).toContain('/snap/snap-1');

    const askMomentBtn = [...root.querySelectorAll<HTMLButtonElement>('.cast-overlay-bar button')].find((b) =>
      b.textContent?.includes('Ask Tutor about this moment'),
    )!;
    expect(askMomentBtn).toBeDefined();
    await act(() => void askMomentBtn.click());
    expect(onAsk).toHaveBeenCalledWith(expect.stringContaining('#1'));
    expect(onAsk).toHaveBeenCalledWith(expect.stringContaining('Started factoring quadratic equation'));
  });
});
