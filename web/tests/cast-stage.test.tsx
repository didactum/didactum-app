// @vitest-environment jsdom
// Guards simplified CastStage & zombie-free teardown invariants:
// 1. Waiting state shows `status.displayName` ("Didactum Sephira"), Apple & Chromebook instructions,
//    hides QR/PIN behind a quiet collapsed toggle, and has zero interval/Capture/Reset Paired bloat.
// 2. Live state shows full-bleed mirrored screen, quiet Teacher Sight status/feedback with Ask/Build Deck,
//    and ONE unmistakable `Stop Casting` button (zero legacy knob clutter).
// 3. Clicking `Stop Casting` OR the close (`X`) button calls `onStop`, disables with "Stopping…" to
//    prevent double-click races, and clears MJPEG `img.src` (`''`) on stop & unmount so no socket lingers.
// 4. In App, closing CastStage via `X` invokes `stopCast()` cleanly (never leaves a zombie server),
//    and a `castStatus({ running: false })` event closes the stage and removes the presence pill.
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { EventHandlers } from '../src/api';
import type {
  CastSightState,
  CastStatus,
  LearnerProfile,
  OmlxStatus,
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
  analyzeCastSightNow: vi.fn(),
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
  consumeHotReloadState: () => null,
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

const settle = () =>
  act(async () => {
    for (let i = 0; i < 8; i++) await Promise.resolve();
  });

const buttonTexts = (container: Element) =>
  [...container.querySelectorAll('button')].map((b) => (b.textContent ?? '').trim());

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
  getCastStatus.mockResolvedValue({ ...waitingStatus, running: false });
  getCastSightStatus.mockReset();
  getCastSightStatus.mockResolvedValue(watchingSight);
  listCastSnapshots.mockReset();
  listCastSnapshots.mockResolvedValue([]);
  startCast.mockReset();
  startCast.mockResolvedValue(waitingStatus);
  stopCast.mockReset();
  stopCast.mockResolvedValue({ ...waitingStatus, running: false, connectedDevice: null, frameSeq: 0 });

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
      default:
        return {};
    }
  });
});

afterEach(() => {
  render(null, root);
  root.remove();
});

describe('CastStage simplified UI', () => {
  it('renders Waiting state with target displayName, 2-door instructions, collapsed QR/PIN, and zero bloat knobs', async () => {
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

    // Target displayName shown prominently and in Apple instructions.
    expect(root.querySelector('.cast-target-badge')?.textContent).toContain('Didactum Sephira');
    expect(root.textContent).toContain('iPhone / iPad / Mac');
    expect(root.textContent).toContain('Open Screen Mirroring and tap Didactum Sephira.');
    expect(root.textContent).toContain('Chromebook / Browser');
    expect(root.textContent).toContain('127.0.0.1:49200/cast');

    // QR code & PIN are tucked out of sight until expanded.
    expect(root.querySelector('.cast-qr-large')).toBeNull();
    expect(root.querySelector('.cast-pin-box')).toBeNull();
    expect(root.textContent).not.toContain('482910');

    const toggle = root.querySelector<HTMLButtonElement>('.cast-qr-toggle');
    expect(toggle).not.toBeNull();
    expect(toggle!.getAttribute('aria-expanded')).toBe('false');
    expect(toggle!.textContent).toContain('Show QR code / PIN');

    await act(() => void toggle!.click());
    expect(toggle!.getAttribute('aria-expanded')).toBe('true');
    expect(toggle!.textContent).toContain('Hide QR code / PIN');
    expect(root.querySelector('.cast-qr-large')).not.toBeNull();
    expect(root.querySelector('.cast-pin-box')?.textContent).toContain('482910');

    // Zero legacy knob bloat.
    const labels = buttonTexts(root);
    for (const forbidden of ['10s', '15s', '30s', 'Capture Now', 'Reset Paired Devices', 'Coach Voice', 'Mic']) {
      expect(labels.some((l) => l.includes(forbidden))).toBe(false);
    }
    expect(root.querySelectorAll('[data-action="stop-casting"]').length).toBe(1);
  });

  it('renders Live state with mirrored MJPEG screen, quiet Teacher Sight feedback, ONE Stop Casting button, and zero clutter controls', async () => {
    const onAsk = vi.fn();
    const onBuildDeck = vi.fn();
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
            onAskAboutScreen={onAsk}
            onBuildDeck={onBuildDeck}
          />,
          root,
        ),
    );
    await settle();

    // 1. Full-bleed mirrored MJPEG stream.
    const img = root.querySelector<HTMLImageElement>('.cast-frame-img');
    expect(img).not.toBeNull();
    expect(img!.getAttribute('src')).toBe('http://127.0.0.1:49201/loopback/streamtok/stream.mjpeg');

    // 2. Quiet Teacher Sight status + coaching feedback with Ask/Build Deck actions.
    expect(root.querySelector('.cast-sight-badge')?.textContent).toContain('Caught up');
    expect(root.querySelector('.cast-sight-headline')?.textContent).toBe('Double-check the denominator');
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

    // 3. ONE unmistakable Stop Casting button and zero legacy clutter controls.
    expect(root.querySelectorAll('[data-action="stop-casting"]').length).toBe(1);
    const labels = buttonTexts(root);
    for (const forbidden of [
      '10s',
      '15s',
      '30s',
      'Capture Now',
      'Reset Paired',
      'Coach Voice',
      'Mic',
      'Pause',
      'Clear',
    ]) {
      expect(labels.some((l) => l.includes(forbidden))).toBe(false);
    }
    expect(root.querySelector('.cast-strip-wrap')).toBeNull();
  });

  it('calls onStop with double-click protection and clears MJPEG img.src on Stop Casting, close X, and unmount', async () => {
    let resolveStop!: () => void;
    const onStop = vi.fn(
      () =>
        new Promise<void>((resolve) => {
          resolveStop = resolve;
        }),
    );

    await act(
      () =>
        void render(
          <CastStage
            status={liveStatus}
            frameTick={1}
            tutorName="Tutor"
            onStop={onStop}
            onClose={vi.fn()}
            onAskAboutScreen={() => {}}
            onBuildDeck={() => {}}
          />,
          root,
        ),
    );
    await settle();

    const img = root.querySelector<HTMLImageElement>('.cast-frame-img')!;
    expect(img.getAttribute('src')).toContain('/stream.mjpeg');

    const stopBtn = root.querySelector<HTMLButtonElement>('[data-action="stop-casting"]')!;
    await act(() => {
      stopBtn.click();
      stopBtn.click();
    });

    // Disabled with "Stopping…" immediately, single call only, and MJPEG socket cleared immediately.
    expect(onStop).toHaveBeenCalledTimes(1);
    expect(stopBtn.disabled).toBe(true);
    expect(stopBtn.textContent).toContain('Stopping…');
    expect(img.getAttribute('src')).toBe('');

    await act(async () => {
      resolveStop();
      await Promise.resolve();
    });

    // Re-render fresh instance to verify close (`X`) button ALSO calls onStop and unmount clears img.src.
    const onStopViaClose = vi.fn();
    const onCloseIgnored = vi.fn();
    await act(
      () =>
        void render(
          <CastStage
            key="close-check"
            status={liveStatus}
            frameTick={1}
            tutorName="Tutor"
            onStop={onStopViaClose}
            onClose={onCloseIgnored}
            onAskAboutScreen={() => {}}
            onBuildDeck={() => {}}
          />,
          root,
        ),
    );
    await settle();

    const img2 = root.querySelector<HTMLImageElement>('.cast-frame-img')!;
    expect(img2.getAttribute('src')).toContain('/stream.mjpeg');

    const closeBtn = root.querySelector<HTMLButtonElement>('button[aria-label="Close Cast Stage"]')!;
    expect(closeBtn).not.toBeNull();
    await act(() => void closeBtn.click());

    expect(onStopViaClose).toHaveBeenCalledTimes(1);
    expect(onCloseIgnored).not.toHaveBeenCalled();
    expect(img2.getAttribute('src')).toBe('');

    // Separate instance: unmounting clears img.src ('') via effect cleanup.
    await act(
      () =>
        void render(
          <CastStage
            key="unmount-check"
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
    await settle();

    const img3 = root.querySelector<HTMLImageElement>('.cast-frame-img')!;
    expect(img3.getAttribute('src')).toContain('/stream.mjpeg');
    await act(() => void render(null, root));
    expect(img3.getAttribute('src')).toBe('');
  });

  it('in App, clicking X on CastStage stops the cast server cleanly and remote running:false clears stage and presence pill', async () => {
    await act(() => void render(<App />, root));
    await settle();

    // Open CastStage via incoming castStatus + castFrame while idle in Studio.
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

    // Clicking the X button MUST invoke stopCast() (fixing the zombie-server bug) and close the stage.
    const closeBtn = root.querySelector<HTMLButtonElement>('button[aria-label="Close Cast Stage"]')!;
    await act(() => void closeBtn.click());
    await settle();

    expect(stopCast).toHaveBeenCalledTimes(1);
    expect(root.querySelector('.cast-stage')).toBeNull();
    expect(root.querySelector('.cast-presence-pill')).toBeNull();

    // If a remote castStatus event sets running:false while presence pill is visible, pill disappears immediately.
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

    const toggle = card!.querySelector<HTMLButtonElement>('.cast-qr-toggle');
    expect(toggle).not.toBeNull();
    await act(() => void toggle!.click());
    expect(card!.querySelector('.cast-qr-large')).not.toBeNull();
    expect(card!.querySelector('.cast-pin-box')?.textContent).toContain('482910');
    expect(root.querySelector('[data-action="stop-casting"]')).not.toBeNull();
  });
});
