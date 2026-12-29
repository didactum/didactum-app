// @vitest-environment jsdom
// Guards unified Receive + Send CastStage, crisp frame.jpg canvas refresh, sender-disconnect reset,
// compact inline Teacher Sight controls, full-frame grid anti-crop CSS, and zombie-free teardown.
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { EventHandlers } from '../src/api';
import type {
  CastDiscoveryResult,
  CastPeer,
  CastSendStatus,
  CastSightState,
  CastStatus,
  LearnerProfile,
  LocalEngineStatus,
  ProfilesState,
  Settings,
  StudyStats,
} from '../src/types';

const call = vi.hoisted(() => vi.fn());
const getCastStatus = vi.hoisted(() => vi.fn());
const getCastSightStatus = vi.hoisted(() => vi.fn());
const listCastSnapshots = vi.hoisted(() => vi.fn());
const startCast = vi.hoisted(() => vi.fn());
const stopCast = vi.hoisted(() => vi.fn());
const setCastSightPaused = vi.hoisted(() => vi.fn());
const analyzeCastSightNow = vi.hoisted(() => vi.fn());
const discoverCastPeers = vi.hoisted(() => vi.fn());
const getCastSendStatus = vi.hoisted(() => vi.fn());
const startCastSend = vi.hoisted(() => vi.fn());
const stopCastSend = vi.hoisted(() => vi.fn());
const subscribers = vi.hoisted(() => [] as EventHandlers[]);

vi.mock('../src/api', () => ({
  call,
  errorText: (e: unknown) => (e instanceof Error ? e.message : String(e)),
  getCastStatus,
  getCastSightStatus,
  listCastSnapshots,
  setCastSight: vi.fn(),
  startCast,
  stopCast,
  setCastSightPaused,
  analyzeCastSightNow,
  discoverCastPeers,
  getCastSendStatus,
  startCastSend,
  stopCastSend,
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
import { setLocale } from '../src/i18n';

const waitingStatus: CastStatus = {
  running: true,
  port: 49200,
  lanIp: '127.0.0.1',
  url: 'http://127.0.0.1:49200/cast',
  httpsUrl: null,
  loopbackBaseUrl: 'http://127.0.0.1:49201',
  streamToken: 'streamtok',
  pin: '482910',
  sessionToken: 'sess',
  qrSvg: '<svg data-testid="cast-qr-svg" viewBox="0 0 10 10"><rect width="10" height="10"/></svg>',
  connectedDevice: null,
  lastFrameAt: null,
  frameSeq: 0,
  width: null,
  height: null,
  sightEnabled: true,
  captureIntervalSecs: 15,
  snapshotCount: 0,
  airplayReady: true,
  dialReady: true,
  displayName: 'Didactum Sephira',
  trustedDeviceCount: 2,
};

const liveStatus: CastStatus = {
  ...waitingStatus,
  connectedDevice: 'Sephira iPad',
  lastFrameAt: 1700000000,
  frameSeq: 5,
  width: 1280,
  height: 720,
  snapshotCount: 1,
};

const watchingSight: CastSightState = {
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
};

const idleSendStatus: CastSendStatus = {
  sending: false,
  targetName: null,
  targetUrl: null,
  source: 'display',
  frameSeq: 0,
  error: null,
  needsPin: false,
};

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
  who: 'Sephira',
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
  profiles: [{ id: 'p1', name: 'Sephira', color: '#4f46e5', createdAt: 1, lastUsedAt: 1 }],
};

const sampleStats: StudyStats = {
  totalExplainers: 0,
  totalSubjects: 0,
  totalFlashcards: 0,
  dueFlashcards: 0,
  averageMastery: 0,
  totalQuizzesTaken: 0,
};

let root: HTMLDivElement;
const originalFetch = globalThis.fetch;

const settle = () =>
  act(async () => {
    for (let i = 0; i < 8; i++) await Promise.resolve();
  });

const buttonTexts = (container: Element) =>
  [...container.querySelectorAll('button')].map((b) => (b.textContent ?? '').trim());

function found(over: Partial<CastDiscoveryResult> = {}): CastDiscoveryResult {
  return { peers: [], airplayDisplays: [], localNetworkBlocked: false, diagnostic: null, ...over };
}

beforeEach(() => {
  setLocale('en');
  HTMLDialogElement.prototype.showModal = function () {
    this.setAttribute('open', '');
  };
  HTMLDialogElement.prototype.close = function () {
    this.removeAttribute('open');
  };
  HTMLCanvasElement.prototype.getContext = (() => ({
    clearRect: vi.fn(),
    drawImage: vi.fn(),
  })) as unknown as HTMLCanvasElement['getContext'];
  Element.prototype.scrollIntoView = () => {};
  root = document.createElement('div');
  document.body.append(root);
  subscribers.length = 0;

  globalThis.fetch = vi.fn(() =>
    Promise.resolve(
      new Response(new Blob([new Uint8Array([0xff, 0xd8, 0xff, 0xd9])], { type: 'image/jpeg' }), {
        status: 200,
      }),
    ),
  ) as unknown as typeof fetch;

  getCastStatus.mockReset();
  getCastStatus.mockResolvedValue({ ...waitingStatus, running: false });
  getCastSightStatus.mockReset();
  getCastSightStatus.mockResolvedValue(watchingSight);
  listCastSnapshots.mockReset();
  listCastSnapshots.mockResolvedValue([]);
  startCast.mockReset();
  startCast.mockResolvedValue(waitingStatus);
  stopCast.mockReset();
  stopCast.mockResolvedValue({ ...waitingStatus, running: false, connectedDevice: null, frameSeq: 0 });
  setCastSightPaused.mockReset();
  setCastSightPaused.mockResolvedValue({ ...watchingSight, status: 'paused' });
  analyzeCastSightNow.mockReset();
  analyzeCastSightNow.mockResolvedValue({ ...watchingSight, status: 'analyzing' });
  discoverCastPeers.mockReset();
  discoverCastPeers.mockResolvedValue(found());
  getCastSendStatus.mockReset();
  getCastSendStatus.mockResolvedValue(idleSendStatus);
  startCastSend.mockReset();
  startCastSend.mockResolvedValue(idleSendStatus);
  stopCastSend.mockReset();
  stopCastSend.mockResolvedValue(idleSendStatus);

  call.mockReset();
  call.mockImplementation(async (cmd: string, args?: unknown) => {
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
        return [];
      case 'list_conversations':
        return [];
      case 'list_messages':
        return [];
      case 'cast_send_status':
        return getCastSendStatus();
      case 'cast_discover_peers':
        return discoverCastPeers();
      case 'cast_send_start':
        return startCastSend(args);
      case 'cast_send_stop':
        return stopCastSend();
      default:
        return {};
    }
  });
});

afterEach(() => {
  render(null, root);
  root.remove();
  globalThis.fetch = originalFetch;
});

describe('CastStage unified Receive + Send UI', () => {
  it('renders Receive Waiting state with displayName, 2-door instructions, collapsed QR/PIN, and Receive | Send toggle', async () => {
    await act(
      () =>
        void render(
          <CastStage
            status={waitingStatus}
            frameTick={0}
            tutorName="Tutor"
            onStop={() => {}}
            onAskAboutScreen={() => {}}
            onBuildDeck={() => {}}
          />,
          root,
        ),
    );
    await settle();

    // Receive | Send segmented toggle is shown while idle.
    const modeToggle = root.querySelector('.cast-mode-toggle');
    expect(modeToggle).not.toBeNull();
    expect(modeToggle!.textContent).toContain('Receive');
    expect(modeToggle!.textContent).toContain('Send');

    // Target displayName shown prominently and in Apple instructions.
    expect(root.querySelector('.cast-target-badge')?.textContent).toContain('Didactum Sephira');
    expect(root.textContent).toContain('iPhone / iPad / Mac');
    expect(root.textContent).toContain('Open Screen Mirroring and tap Didactum Sephira.');
    expect(root.textContent).toContain('Chromebook / Browser');
    expect(root.textContent).toContain('127.0.0.1:49200/cast');

    // PIN and QR sit directly on the pairing card, no disclosure.
    expect(root.querySelector('.cast-qr-toggle')).toBeNull();
    expect(root.querySelector('.cast-qr-large')).not.toBeNull();
    expect(root.querySelector('.cast-pin-box')?.textContent).toContain('482910');

    expect(root.querySelectorAll('[data-action="stop-casting"]').length).toBe(1);
  });

  it('renders Live state via latest-frame-wins frame.jpg canvas, hides mode toggle, wires inline Teacher Sight controls, and clears on sender disconnect', async () => {
    const onAsk = vi.fn();
    const onBuildDeck = vi.fn();
    const onToggleSight = vi.fn();
    getCastSightStatus.mockResolvedValue({
      status: 'caught_up',
      enabled: true,
      lastAnalyzedSeq: 1,
      latestSettledSeq: 1,
      lagFrames: 0,
      lastAnalyzedAt: Math.floor(Date.now() / 1000) - 1,
      lastLatencyMs: 210,
      currentFeedback: {
        snapshotId: 'snap-1',
        seq: 1,
        capturedAt: 1700000000,
        analyzedAt: Math.floor(Date.now() / 1000) - 1,
        deviceName: 'Sephira iPad',
        verdict: 'nudge',
        headline: 'Double-check the denominator',
        feedback: 'Factor out x before cancelling terms.',
        observation: 'Cancelled x across a sum.',
        suggestedPrompt: 'Walk me through factoring the denominator',
        topic: 'Algebra',
      },
      timeline: [],
      recentUtterances: [],
      error: null,
    });

    await act(
      () =>
        void render(
          <CastStage
            status={liveStatus}
            frameTick={1}
            tutorName="Athena"
            onStop={() => {}}
            onToggleSight={onToggleSight}
            onAskAboutScreen={onAsk}
            onBuildDeck={onBuildDeck}
          />,
          root,
        ),
    );
    await settle();

    // 1. Live <canvas> driven by /loopback/{token}/frame.jpg?seq=N (never stuck MJPEG).
    const canvas = root.querySelector<HTMLCanvasElement>('.cast-frame-canvas');
    expect(canvas).not.toBeNull();
    expect(canvas!.getAttribute('data-live-frame-url')).toBe(
      'http://127.0.0.1:49201/loopback/streamtok/frame.jpg',
    );
    expect(globalThis.fetch).toHaveBeenCalledWith(
      expect.stringContaining('/loopback/streamtok/frame.jpg?seq='),
      expect.objectContaining({ cache: 'no-store' }),
    );

    // Mode toggle is hidden during live receive to keep stage ultra-clean.
    expect(root.querySelector('.cast-mode-toggle')).toBeNull();

    // Coach detail is folded into one strip until asked for.
    expect(root.querySelector('.cast-sight-strip')?.textContent).toContain('Double-check the denominator');
    expect(root.querySelector('.cast-sight-panel')).toBeNull();
    await act(() => void root.querySelector<HTMLButtonElement>('.cast-sight-toggle')!.click());

    // 2. Coaching actions work cleanly.
    const askBtn = [...root.querySelectorAll<HTMLButtonElement>('.cast-sight-chips button')].find((b) =>
      b.textContent?.includes('Ask Athena'),
    );
    const deckBtn = [...root.querySelectorAll<HTMLButtonElement>('.cast-sight-chips button')].find((b) =>
      b.textContent?.includes('Build Deck'),
    );
    expect(askBtn).toBeDefined();
    expect(deckBtn).toBeDefined();
    await act(() => void askBtn!.click());
    expect(onAsk).toHaveBeenCalledWith('Walk me through factoring the denominator');
    await act(() => void deckBtn!.click());
    expect(onBuildDeck).toHaveBeenCalledTimes(1);

    // 3. Compact inline Teacher Sight controls tucked inside .cast-sight-controls.
    const sightControls = root.querySelector('.cast-sight-controls');
    expect(sightControls).not.toBeNull();
    const controlButtons = [...sightControls!.querySelectorAll<HTMLButtonElement>('button')];
    const pauseBtn = controlButtons.find((b) => b.textContent?.includes('Pause'));
    const checkBtn = controlButtons.find((b) => b.textContent?.includes('Check now'));
    expect(pauseBtn).toBeDefined();
    expect(checkBtn).toBeDefined();
    expect(controlButtons.some((b) => /^\d+s$/.test(b.textContent?.trim() ?? ''))).toBe(false);

    await act(() => void pauseBtn!.click());
    expect(setCastSightPaused).toHaveBeenCalledWith(true);
    await act(() => void checkBtn!.click());
    expect(analyzeCastSightNow).toHaveBeenCalledTimes(1);

    // 4. When sender disconnects (connectedDevice becomes null), live canvas clears immediately
    //    and returns cleanly to Receive ready state even if frameTick > 0!
    await act(
      () =>
        void render(
          <CastStage
            status={{ ...liveStatus, connectedDevice: null, frameSeq: 0 }}
            frameTick={5}
            tutorName="Athena"
            onStop={() => {}}
            onToggleSight={onToggleSight}
            onAskAboutScreen={onAsk}
            onBuildDeck={onBuildDeck}
          />,
          root,
        ),
    );
    await settle();
    expect(root.querySelector('.cast-frame-canvas')).toBeNull();
    expect(root.querySelector('.cast-pair-card')).not.toBeNull();
    expect(root.querySelector('.cast-mode-toggle')).not.toBeNull();
  });

  it('supports unified Send Cast: auto-discovers nearby Macs, reveals PIN only on 401/needsPin, streams, and stops cleanly', async () => {
    const peer: CastPeer = {
      name: 'Didactum Classroom Mac',
      url: 'http://classroom-mac.local:7788',
      host: 'classroom-mac.local',
      port: 7788,
      https: false,
    };
    discoverCastPeers.mockResolvedValue(found({ peers: [peer] }));
    startCastSend
      .mockResolvedValueOnce({
        ...idleSendStatus,
        targetName: peer.name,
        targetUrl: peer.url,
        needsPin: true,
      })
      .mockResolvedValueOnce({
        ...idleSendStatus,
        sending: true,
        targetName: peer.name,
        targetUrl: peer.url,
        frameSeq: 3,
      });

    const onStop = vi.fn();
    await act(
      () =>
        void render(
          <CastStage
            status={waitingStatus}
            frameTick={0}
            tutorName="Tutor"
            onStop={onStop}
            onAskAboutScreen={() => {}}
            onBuildDeck={() => {}}
          />,
          root,
        ),
    );
    await settle();

    // Switch to Send tab.
    const sendTab = [...root.querySelectorAll<HTMLButtonElement>('.cast-mode-toggle button')].find(
      (b) => b.textContent?.trim() === 'Send',
    )!;
    await act(() => void sendTab.click());
    await settle();

    expect(discoverCastPeers).toHaveBeenCalledTimes(1);
    expect(root.querySelector('[data-testid="cast-send-pin-form"]')).toBeNull();

    // Click discovered peer -> backend replies needsPin: true -> PIN input appears.
    const peerBtn = root.querySelector<HTMLButtonElement>('.cast-peer-item');
    expect(peerBtn).not.toBeNull();
    expect(peerBtn!.textContent).toContain('Didactum Classroom Mac');
    await act(() => void peerBtn!.click());
    await settle();

    expect(startCastSend).toHaveBeenCalledWith({
      url: peer.url,
      targetName: peer.name,
      pin: undefined,
    });
    const pinForm = root.querySelector<HTMLFormElement>('[data-testid="cast-send-pin-form"]');
    expect(pinForm).not.toBeNull();

    // Enter 6-digit PIN and submit -> transitions to live "Casting to Didactum Classroom Mac" card!
    const pinInput = root.querySelector<HTMLInputElement>('#cast-send-pin')!;
    await act(() => {
      pinInput.value = '654321';
      pinInput.dispatchEvent(new Event('input', { bubbles: true }));
    });
    await act(() => {
      pinForm!.dispatchEvent(new Event('submit', { bubbles: true, cancelable: true }));
    });
    await settle();

    expect(startCastSend).toHaveBeenLastCalledWith({
      url: peer.url,
      targetName: peer.name,
      pin: '654321',
    });
    expect(root.querySelector('[data-testid="cast-send-live"]')?.textContent).toContain(
      'Casting to Didactum Classroom Mac',
    );
    expect(root.querySelector('.cast-mode-toggle')).toBeNull();

    // Clicking Stop Casting stops sender via stopCastSend().
    const stopBtn = root.querySelector<HTMLButtonElement>('[data-action="stop-casting"]')!;
    await act(() => void stopBtn.click());
    await settle();
    expect(stopCastSend).toHaveBeenCalledTimes(1);
    expect(onStop).not.toHaveBeenCalled();
  });

  it('Ask Tutor on a misconception asks to be tested on the recorded wrong belief', async () => {
    getCastSightStatus.mockResolvedValue({
      ...watchingSight,
      currentFeedback: {
        snapshotId: 's1',
        seq: 1,
        capturedAt: 1700000000,
        analyzedAt: 1700000000,
        deviceName: 'Sephira iPad',
        verdict: 'misconception',
        headline: 'Check the sign',
        feedback: 'Look at step two.',
        observation: 'Moved 3 across',
        suggestedPrompt: 'What happens next?',
        topic: 'Linear equations',
        wrongBelief: 'A term keeps its sign',
      },
    });
    const onAsk = vi.fn();
    await act(async () => {
      render(
        <CastStage
          status={liveStatus}
          frameTick={1}
          tutorName="Sage"
          onStop={() => {}}
          onAskAboutScreen={onAsk}
          onBuildDeck={() => {}}
        />,
        root,
      );
    });
    await act(async () => void (await settle()));
    await act(() => void root.querySelector<HTMLButtonElement>('.cast-sight-toggle')!.click());
    const ask = [...root.querySelectorAll('.cast-sight-chips button')][0] as HTMLButtonElement;
    await act(async () => ask.click());
    expect(onAsk).toHaveBeenCalledWith(expect.stringContaining('A term keeps its sign'));
  });

  it('calls onStop with double-click protection on Stop Casting while close X calls onClose non-destructively', async () => {
    let resolveStop!: () => void;
    const onStop = vi.fn(
      () =>
        new Promise<void>((resolve) => {
          resolveStop = resolve;
        }),
    );
    const onClose = vi.fn();

    await act(
      () =>
        void render(
          <CastStage
            status={liveStatus}
            frameTick={1}
            tutorName="Tutor"
            onStop={onStop}
            onClose={onClose}
            onAskAboutScreen={() => {}}
            onBuildDeck={() => {}}
          />,
          root,
        ),
    );
    await settle();

    const closeBtn = root.querySelector<HTMLButtonElement>('button[aria-label="Close Cast Stage"]')!;
    await act(() => void closeBtn.click());
    expect(onClose).toHaveBeenCalledTimes(1);
    expect(onStop).not.toHaveBeenCalled();

    const stopBtn = root.querySelector<HTMLButtonElement>('[data-action="stop-casting"]')!;
    await act(() => {
      stopBtn.click();
      stopBtn.click();
    });

    expect(onStop).toHaveBeenCalledTimes(1);
    expect(stopBtn.disabled).toBe(true);
    expect(stopBtn.textContent).toContain('Stopping…');

    await act(async () => {
      resolveStop();
      await Promise.resolve();
    });
  });

  it('in App, supports Focus Mode and clicking X returns to Library via presence pill while Stop Casting stops the server', async () => {
    await act(() => void render(<App />, root));
    await settle();

    await act(async () => {
      for (const sub of [...subscribers]) {
        sub.castStatus?.(liveStatus);
        sub.castFrame?.({
          deviceName: 'Sephira iPad',
          width: 1280,
          height: 720,
          frameSeq: 1,
          capturedCount: 1,
          capturedNewSnapshot: false,
          capturedAt: 1700000010,
        });
      }
    });
    await settle();
    expect(root.querySelector('.cast-stage')).not.toBeNull();

    // Focus Mode toggle works from CastStage header.
    const focusBtn = root.querySelector<HTMLButtonElement>('.cast-head-right button[aria-label="Focus Mode"]')!;
    expect(focusBtn).not.toBeNull();
    await act(() => void focusBtn.click());
    await settle();
    expect(root.querySelector('.app')?.classList.contains('focused')).toBe(true);
    expect(focusBtn.getAttribute('aria-pressed')).toBe('true');
    expect(focusBtn.getAttribute('aria-label')).toBe('Leave Focus Mode');

    // Close X returns to Library while keeping Cast running via the titlebar presence pill.
    const closeBtn = root.querySelector<HTMLButtonElement>('button[aria-label="Close Cast Stage"]')!;
    await act(() => void closeBtn.click());
    await settle();

    expect(stopCast).not.toHaveBeenCalled();
    expect(root.querySelector('.cast-stage')).toBeNull();
    expect(root.querySelector('.app')?.classList.contains('focused')).toBe(false);
    const pill = root.querySelector<HTMLButtonElement>('.cast-presence-pill');
    expect(pill).not.toBeNull();

    // Clicking the presence pill reopens CastStage; Stop Casting explicitly stops the server.
    await act(() => void pill!.click());
    await settle();
    expect(root.querySelector('.cast-stage')).not.toBeNull();
    expect(root.querySelector('.cast-presence-pill')).toBeNull();

    const stopBtn = root.querySelector<HTMLButtonElement>('[data-action="stop-casting"]')!;
    await act(() => void stopBtn.click());
    await settle();
    expect(stopCast).toHaveBeenCalledTimes(1);
    expect(root.querySelector('.cast-stage')).toBeNull();
    expect(root.querySelector('.cast-presence-pill')).toBeNull();

    await act(async () => {
      for (const sub of [...subscribers]) {
        sub.castStatus?.(waitingStatus);
      }
    });
    await settle();
    expect(root.querySelector('.cast-presence-pill')).not.toBeNull();

    await act(async () => {
      for (const sub of [...subscribers]) {
        sub.castStatus?.({ ...waitingStatus, running: false });
      }
    });
    await settle();
    expect(root.querySelector('.cast-presence-pill')).toBeNull();
    expect(root.querySelector('.cast-stage')).toBeNull();
  });

  it('in App, Share live and the Casting pill work beside the lesson without closing it', async () => {
    const lesson = {
      id: 'e1', slug: 'tides', title: 'Tides', kind: 'lesson', difficulty: 'intermediate', tags: [], versions: [],
      links: [], flashcards: [], store: {}, currentVersion: 1, masteryScore: 0, dueCards: 0,
    };
    const study = { explainerId: 'e1', title: 'Tides', url: 'http://192.0.2.2:49200/study?key=abc', qrSvg: '<svg></svg>' };
    const base = call.getMockImplementation()!;
    call.mockImplementation(async (cmd: string, args?: { refresh?: boolean }) => {
      if (cmd === 'open_explainer_showing') return { token: 't', url: 'about:blank', explainer: lesson };
      if (cmd === 'cast_share_lesson') return args?.refresh ? {} : { ...waitingStatus, study };
      if (cmd === 'cast_unshare_lesson') return { ...waitingStatus, study: null };
      return base(cmd, args);
    });
    await act(() => void render(<App />, root));
    await settle();
    // The tutor puts a lesson on the Stage.
    await act(async () => {
      for (const sub of [...subscribers]) {
        sub.libraryChanged?.({ explainerId: 'e1', slug: 'tides', title: 'Tides', version: 1, fresh: true });
      }
    });
    await settle();
    const frame = root.querySelector('.stage iframe');
    expect(frame).not.toBeNull();
    const click = async (selector: string) => {
      await act(() => void root.querySelector<HTMLButtonElement>(selector)!.click());
      await settle();
    };

    await click('[aria-label="Share live"]');
    expect(root.querySelector('.share-popover')?.textContent).toContain('192.0.2.2:49200/study');
    expect(root.querySelector('.stage iframe')).toBe(frame);
    expect(root.querySelector('.cast-stage')).toBeNull();

    await click('.cast-presence-pill');
    expect(root.querySelector('.share-popover')).toBeNull();
    await click('.cast-presence-pill');
    expect(root.querySelector('.share-popover')).not.toBeNull();
    expect(root.querySelector('.stage iframe')).toBe(frame);

    await click('.share-stop');
    expect(call).toHaveBeenCalledWith('cast_unshare_lesson', { explainerId: 'e1' });
    expect(stopCast).not.toHaveBeenCalled();
    expect(root.querySelector('.share-popover')).toBeNull();
    expect(root.querySelector('.stage iframe')).toBe(frame);
  });

  it('surfaces live follower pulse telemetry in presence pill and SharePopover, launches Address gap repair, and refreshes /study on new version', async () => {
    let version = 1;
    const makeLesson = (v: number) => ({
      id: 'e1', slug: 'tides', title: 'Tides', kind: 'lesson', difficulty: 'intermediate', tags: [], versions: [{ version: 1, note: 'v1', createdAt: 1 }],
      links: [], flashcards: [], store: {}, currentVersion: v, masteryScore: 0, dueCards: 0,
    });
    const baseStudy = {
      explainerId: 'e1',
      title: 'Tides',
      url: 'http://192.0.2.2:49200/study?key=abc',
      qrSvg: '<svg></svg>',
      followers: 0,
      pulse: { gotIt: 0, lost: 0, slides: [], missedConcepts: [] },
    };
    const sendCalls: Array<Record<string, unknown>> = [];
    const base = call.getMockImplementation()!;
    call.mockImplementation(async (cmd: string, args?: Record<string, unknown>) => {
      if (cmd === 'open_explainer_showing') return { token: `t-${version}`, url: 'about:blank', explainer: makeLesson(version) };
      if (cmd === 'get_explainer' && args?.idOrSlug === 'e1') return makeLesson(version);
      if (cmd === 'cast_share_lesson') return args?.refresh ? {} : { ...waitingStatus, study: baseStudy };
      if (cmd === 'create_conversation') return { id: 'conv-1', title: 'Tides', subjectId: null, activeExplainerId: 'e1', messageCount: 0, createdAt: 1, updatedAt: 1 };
      if (cmd === 'send_chat_message') {
        sendCalls.push(args ?? {});
        return {
          userMessage: {
            id: 'm1',
            conversationId: 'conv-1',
            role: 'user',
            content: String(args?.content ?? ''),
            reasoning: null,
            toolCalls: [],
            attachments: [],
            createdAt: 1,
          },
        };
      }
      return base(cmd, args);
    });

    await act(() => void render(<App />, root));
    await settle();
    await act(async () => {
      for (const sub of [...subscribers]) {
        sub.libraryChanged?.({ explainerId: 'e1', slug: 'tides', title: 'Tides', version: 1, fresh: true });
      }
    });
    await settle();

    await act(() => void root.querySelector<HTMLButtonElement>('[aria-label="Share live"]')!.click());
    await settle();
    expect(root.querySelector('.share-address-gap')).toBeNull();

    // Followers join -> presence pill and SharePopover show live follower count.
    await act(async () => {
      for (const sub of [...subscribers]) {
        sub.castStatus?.({ ...waitingStatus, study: { ...baseStudy, followers: 3 } });
      }
    });
    await settle();
    const pill = root.querySelector('.cast-presence-pill')!;
    expect(pill.textContent).toContain('Casting · 3 watching');
    expect(pill.classList.contains('has-gap')).toBe(false);
    expect(root.querySelector('.share-popover')?.textContent).toContain('3 connected');

    // Comprehension signals + quiz misses arrive -> SharePopover renders telemetry and Address gap button.
    await act(async () => {
      for (const sub of [...subscribers]) {
        sub.castStatus?.({
          ...waitingStatus,
          study: {
            ...baseStudy,
            followers: 3,
            pulse: {
              gotIt: 4,
              lost: 2,
              slides: [{ slideIndex: 1, gotIt: 1, lost: 2 }],
              missedConcepts: [{ concept: 'Lunar torque', count: 2 }],
            },
          },
        });
      }
    });
    await settle();
    expect(pill.textContent).toContain('Casting · 2 explain again');
    expect(pill.classList.contains('has-gap')).toBe(true);
    const popoverText = root.querySelector('.share-popover')?.textContent ?? '';
    expect(popoverText).toContain('4 got it');
    expect(popoverText).toContain('2 explain again');
    expect(popoverText).toContain('Slide 2');
    expect(popoverText).toContain('Lunar torque · 2');

    // Clicking Address gap closes the popover and sends a targeted repair prompt to the tutor.
    await act(() => void root.querySelector<HTMLButtonElement>('.share-address-gap')!.click());
    await settle();
    expect(root.querySelector('.share-popover')).toBeNull();
    expect(sendCalls).toHaveLength(1);
    expect(sendCalls[0]!.activeExplainerId).toBe('e1');
    expect(sendCalls[0]!.diagnostic).toBeUndefined();
    expect(String(sendCalls[0]!.content)).toContain('Slide 2');
    expect(String(sendCalls[0]!.content)).toContain('Lunar torque (2)');

    // When the tutor saves v2 while casting, the room's screen holds and PaneLine offers Show;
    // clicking Show loads v2 and refreshes /study so SSE pushes the update.
    version = 2;
    await act(async () => {
      for (const sub of [...subscribers]) {
        sub.libraryChanged?.({ explainerId: 'e1', slug: 'tides', title: 'Tides', version: 2, fresh: true });
      }
    });
    await settle();
    const showBtn = root.querySelector<HTMLButtonElement>('.pane-line .button');
    expect(showBtn).not.toBeNull();
    await act(() => void showBtn!.click());
    await settle();
    expect(call).toHaveBeenCalledWith('cast_share_lesson', { explainerId: 'e1', version: 2, refresh: true });
  });

  it('renders .cast-pair-card and .cast-url-button cleanly with very long profile names and URLs without losing elements', async () => {
    const longName =
      'Didactum Supercalifragilisticexpialidocious-Classroom-Display-Profile-Name-2026';
    const longUrl =
      'http://198.51.100.42:49200/cast/classroom-session/extremely-long-receiver-url-for-narrow-split-pane-testing?token=abcdef0123456789';
    const longStatus: CastStatus = {
      ...waitingStatus,
      displayName: longName,
      url: longUrl,
    };

    await act(
      () =>
        void render(
          <CastStage
            status={longStatus}
            frameTick={0}
            tutorName="Tutor"
            onStop={() => {}}
            onAskAboutScreen={() => {}}
            onBuildDeck={() => {}}
          />,
          root,
        ),
    );
    await settle();

    const card = root.querySelector('.cast-pair-card');
    expect(card).not.toBeNull();
    expect(card!.querySelector('.cast-target-badge h2')?.textContent).toBe(longName);
    expect(card!.querySelectorAll('.cast-door').length).toBe(2);

    const urlBtn = card!.querySelector<HTMLButtonElement>('.cast-url-button');
    expect(urlBtn).not.toBeNull();
    expect(urlBtn!.getAttribute('title')).toBe(longUrl);
    const urlCode = urlBtn!.querySelector('code');
    expect(urlCode).not.toBeNull();
    expect(urlCode!.classList.contains('ellipsis')).toBe(true);
    expect(urlCode!.textContent).toBe(longUrl.replace(/^https?:\/\//, ''));
    expect(urlBtn!.querySelector('.cast-url-copy-label')?.textContent).toContain('Copy');

    const labels = buttonTexts(root);
    expect(labels.some((l) => l.includes('Show QR code / PIN'))).toBe(false);
    expect(root.querySelector('[data-action="stop-casting"]')).not.toBeNull();
  });

  it('shows scanning and empty states in Send mode, and cancels PIN entry on Escape', async () => {
    let resolvePeers!: (result: CastDiscoveryResult) => void;
    discoverCastPeers.mockImplementation(
      () =>
        new Promise<CastDiscoveryResult>((resolve) => {
          resolvePeers = resolve;
        }),
    );
    startCastSend.mockResolvedValueOnce({
      ...idleSendStatus,
      targetName: 'Lab Mac',
      targetUrl: 'http://lab.local:7788',
      needsPin: true,
    });

    await act(
      () =>
        void render(
          <CastStage
            status={waitingStatus}
            frameTick={0}
            tutorName="Tutor"
            onStop={() => {}}
            onAskAboutScreen={() => {}}
            onBuildDeck={() => {}}
            initialMode="send"
          />,
          root,
        ),
    );
    await settle();

    expect(root.querySelector('.cast-peer-scanning')?.textContent).toContain('Scanning network…');

    await act(async () => {
      resolvePeers(found());
      await Promise.resolve();
    });
    await settle();
    expect(root.querySelector('.cast-peer-empty')?.textContent).toContain('No nearby Didactum Macs found yet.');

    // Enter manual URL and submit -> triggers PIN entry -> Escape cancels PIN entry cleanly.
    const addrInput = root.querySelector<HTMLInputElement>('#cast-send-address')!;
    await act(() => {
      addrInput.value = 'http://lab.local:7788';
      addrInput.dispatchEvent(new Event('input', { bubbles: true }));
    });
    await act(() => {
      addrInput.form!.dispatchEvent(new Event('submit', { bubbles: true, cancelable: true }));
    });
    await settle();

    const pinInput = root.querySelector<HTMLInputElement>('#cast-send-pin')!;
    expect(pinInput).not.toBeNull();
    await act(() => {
      pinInput.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
    });
    expect(root.querySelector('[data-testid="cast-send-pin-form"]')).toBeNull();
  });

  it('never collides with chat typing-dots .waiting class and never aborts in-flight frame fetches on rapid frameTick updates', async () => {
    // 1. Idle CastStage must use cast-idle (never bare `.waiting`), preventing the 6px typing-dot collision.
    await act(
      () =>
        void render(
          <CastStage
            status={waitingStatus}
            frameTick={0}
            tutorName="Tutor"
            onStop={() => {}}
            onAskAboutScreen={() => {}}
            onBuildDeck={() => {}}
          />,
          root,
        ),
    );
    await settle();
    expect(root.querySelector('.cast-stage')?.classList.contains('waiting')).toBe(false);
    expect(root.querySelector('.cast-viewport')?.classList.contains('waiting')).toBe(false);

    // 2. Rapid frameTick increments while a frame.jpg fetch is in-flight must NOT abort the active fetch.
    let resolveFirstFetch!: (res: unknown) => void;
    let firstSignal: AbortSignal | undefined;
    let callCount = 0;
    vi.stubGlobal(
      'fetch',
      vi.fn((_url: string, init?: RequestInit) => {
        callCount += 1;
        if (callCount === 1) {
          firstSignal = init?.signal ?? undefined;
          return new Promise((resolve) => {
            resolveFirstFetch = resolve;
          });
        }
        return Promise.resolve({
          ok: true,
          blob: async () => new Blob([new Uint8Array([0xff, 0xd8, 0xff, 0xd9])], { type: 'image/jpeg' }),
        });
      }),
    );

    await act(
      () =>
        void render(
          <CastStage
            status={liveStatus}
            frameTick={1}
            tutorName="Tutor"
            onStop={() => {}}
            onAskAboutScreen={() => {}}
            onBuildDeck={() => {}}
          />,
          root,
        ),
    );
    expect(callCount).toBe(1);
    expect(firstSignal?.aborted).toBe(false);

    // Simulate incoming frames arriving before the first fetch completes.
    await act(
      () =>
        void render(
          <CastStage
            status={{ ...liveStatus, frameSeq: 3 }}
            frameTick={2}
            tutorName="Tutor"
            onStop={() => {}}
            onAskAboutScreen={() => {}}
            onBuildDeck={() => {}}
          />,
          root,
        ),
    );
    expect(firstSignal?.aborted).toBe(false);

    // Once the first fetch finishes, the pending latest-frame fetch immediately fires.
    await act(async () => {
      resolveFirstFetch({
        ok: true,
        blob: async () => new Blob([new Uint8Array([0xff, 0xd8, 0xff, 0xd9])], { type: 'image/jpeg' }),
      });
      await Promise.resolve();
    });
    await settle();
    expect(callCount).toBe(2);
  });

  it('static CSS guard: forbids unscoped generic state classes with descendant element selectors across stylesheets', async () => {
    const [tokensCss, shellCss, viewsCss] = await Promise.all([
      import('../src/styles/tokens.css?raw').then((m) => m.default),
      import('../src/styles/shell.css?raw').then((m) => m.default),
      import('../src/styles/views.css?raw').then((m) => m.default),
    ]);
    const genericClasses = ['waiting', 'live', 'active', 'open', 'loading', 'paused', 'error'];
    const violations: string[] = [];

    for (const [file, css] of [
      ['tokens.css', tokensCss],
      ['shell.css', shellCss],
      ['views.css', viewsCss],
    ] as const) {
      const stripped = css.replace(/\/\*[\s\S]*?\*\//g, '');
      for (const cls of genericClasses) {
        const re = new RegExp(`(^|[,}\\n])\\s*\\.${cls}\\s+(span|button|div|p|h[1-6]|svg|a|input)\\b`, 'g');
        if (re.test(stripped)) {
          violations.push(`${file}: unscoped '.${cls} <element>' selector`);
        }
      }
    }
    expect(violations).toEqual([]);
  });

  it('lists Macs and AirPlay displays by name, raises the Local Network card, and keeps addresses folded', async () => {
    discoverCastPeers.mockResolvedValue(
      found({
        peers: [
          { name: 'Didactum (Room Mac)', url: 'http://room-mac.local:7788', host: 'room-mac.local', port: 7788, https: false },
        ],
        airplayDisplays: [{ name: 'Living Room', host: 'Living-Room.local' }],
      }),
    );
    await act(
      () =>
        void render(
          <CastStage
            status={waitingStatus}
            frameTick={0}
            tutorName="Tutor"
            onStop={() => {}}
            onAskAboutScreen={() => {}}
            onBuildDeck={() => {}}
            initialMode="send"
          />,
          root,
        ),
    );
    await settle();

    const panel = root.querySelector('[data-testid="cast-send-panel"]')!;
    expect(panel.textContent).toContain('Didactum (Room Mac)');
    expect(panel.textContent).not.toContain('room-mac.local');
    expect(root.querySelector('.cast-permission-card')).toBeNull();
    const manual = root.querySelector<HTMLDetailsElement>('details.cast-send-manual')!;
    expect(manual.open).toBe(false);
    expect(manual.querySelector('#cast-send-address')).not.toBeNull();

    const display = root.querySelector<HTMLButtonElement>('.cast-airplay .cast-peer-item')!;
    expect(display.textContent).toBe('Living Room');
    await act(() => void display.click());
    expect(call).toHaveBeenCalledWith('open_privacy_settings', { pane: 'displays' });

    // Back from System Settings, a blocked scan raises the card; a later focus clears it.
    discoverCastPeers.mockResolvedValue(found({ localNetworkBlocked: true }));
    const refresh = [...root.querySelectorAll<HTMLButtonElement>('.cast-send-section-head button')][0]!;
    await act(() => void refresh.click());
    await settle();
    const fix = root.querySelector<HTMLButtonElement>('.cast-permission-card button')!;
    expect(fix.textContent).toContain('Open Local Network Settings');
    await act(() => void fix.click());
    expect(call).toHaveBeenCalledWith('open_privacy_settings', { pane: 'local_network' });

    discoverCastPeers.mockResolvedValue(found());
    await act(() => void window.dispatchEvent(new Event('focus')));
    await settle();
    expect(root.querySelector('.cast-permission-card')).toBeNull();
  });

  it('offers one-click Local Network Settings recovery when Send Cast hits macOS Local Network block', async () => {
    discoverCastPeers.mockResolvedValue(found());
    startCastSend.mockRejectedValue(
      new Error('macOS blocked Local Network access for Didactum. Open System Settings → Privacy & Security → Local Network.'),
    );

    await act(
      () =>
        void render(
          <CastStage
            status={waitingStatus}
            frameTick={0}
            tutorName="Tutor"
            onStop={() => {}}
            onAskAboutScreen={() => {}}
            onBuildDeck={() => {}}
          />,
          root,
        ),
    );
    await settle();

    const sendTab = [...root.querySelectorAll<HTMLButtonElement>('.cast-mode-toggle button')].find(
      (b) => b.textContent?.trim() === 'Send',
    )!;
    await act(() => void sendTab.click());
    await settle();

    // Empty discovery view offers subtle Local Network Settings link.
    const emptyLink = root.querySelector<HTMLButtonElement>('.cast-privacy-link');
    expect(emptyLink).not.toBeNull();
    await act(() => void emptyLink!.click());
    expect(call).toHaveBeenCalledWith('open_privacy_settings', { pane: 'local_network' });

    // Entering an address and hitting a Local Network error renders the primary recovery button.
    const addrInput = root.querySelector<HTMLInputElement>('#cast-send-address')!;
    addrInput.value = 'study-mac.local:7788';
    await act(() => void addrInput.dispatchEvent(new Event('input', { bubbles: true })));
    const form = addrInput.closest('form')!;
    await act(() => void form.dispatchEvent(new Event('submit', { bubbles: true, cancelable: true })));
    await settle();

    const recoveryBtn = root.querySelector<HTMLButtonElement>('.cast-privacy-btn');
    expect(recoveryBtn).not.toBeNull();
    expect(recoveryBtn!.textContent).toContain('Open Local Network Settings');
    await act(() => void recoveryBtn!.click());
    expect(call).toHaveBeenCalledWith('open_privacy_settings', { pane: 'local_network' });
  });
});
