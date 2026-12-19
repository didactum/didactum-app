// @vitest-environment jsdom
// "More with less": the studio's canvas is for learning, and every other knob lives behind ONE
// anchor at the foot of the rail. These tests hold the shell to that, and hold the menu to doing
// everything the five titlebar widgets and five footer rows used to do, in Kiosk Mode as well.
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { App } from '../src/app';
import { StudioMenu, type StudioMenuProps } from '../src/components/StudioMenu';
import { setLocale } from '../src/i18n';
import { applySkin, storedSkin } from '../src/lib/prefs';
import {
  clampEffort,
  detectUnified,
  type Engines,
  fetchEngines,
  fromAgyStatus,
  groupModels,
  normalizeEngines,
  selectionArgs,
  tutorName,
} from '../src/lib/engines';
import type { AgyStatus, CastStatus, KioskStatus, ModelCatalogItem, OmlxStatus, ProfilesState } from '../src/types';

const call = vi.hoisted(() => vi.fn());
const subscribers = vi.hoisted(() => [] as Array<Record<string, ((payload: unknown) => void) | undefined>>);
vi.mock('../src/api', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../src/api')>()),
  call,
  subscribeEvents: (handlers: Record<string, ((payload: unknown) => void) | undefined>) => {
    subscribers.push(handlers);
    return () => {
      const idx = subscribers.indexOf(handlers);
      if (idx >= 0) subscribers.splice(idx, 1);
    };
  },
  refreshAgyModels: () => call('agy_refresh_models'),
  getCastStatus: () => call('cast_status'),
  startCast: (port?: number) => call('cast_start', port !== undefined ? { port } : {}),
  stopCast: () => call('cast_stop'),
  listCastSnapshots: () => call('cast_list_snapshots'),
  getCastSightStatus: () => call('cast_sight_status'),
}));

const emitEvent = async (name: string, payload?: unknown) => {
  await act(async () => {
    for (const sub of [...subscribers]) sub[name]?.(payload);
  });
  await flush(2);
};

/* ---- fixtures ---- */

const omlx = (overrides: Partial<OmlxStatus> = {}): OmlxStatus => ({
  installed: true,
  installSource: 'environment',
  binaryPath: null,
  omlxVersion: '0.8.5',
  running: true,
  loading: false,
  offlineMode: false,
  baseUrl: 'http://127.0.0.1:8000',
  activeModel: 'inkling-26b-oq4e',
  loadedModels: ['inkling-26b-oq4e'],
  servedModelName: 'Inkling',
  hardware: {
    arch: 'arm64',
    isAppleSilicon: true,
    macosVersion: '15.0',
    totalRamGb: 32,
    recommendedRamBudgetGb: 20,
    freeDiskGb: 100,
    tier: 'pro',
  },
  lastError: null,
  ...overrides,
});

/** What today's backend lists: one CLI id per effort. */
const agyStatus = (overrides: Partial<AgyStatus> = {}): AgyStatus => ({
  installed: true,
  binaryPath: '/opt/homebrew/bin/agy',
  models: [
    { id: 'gemini-4-neon-low', label: 'Gemini 4 Neon (Low)' },
    { id: 'gemini-4-neon-medium', label: 'Gemini 4 Neon (Medium)' },
    { id: 'gemini-4-neon-high', label: 'Gemini 4 Neon (High)' },
    { id: 'gemini-4-neon-xhigh', label: 'Gemini 4 Neon (XHigh)' },
    { id: 'gemini-4-carbon-low', label: 'Gemini 4 Carbon (Low)' },
    { id: 'gemini-4-carbon-medium', label: 'Gemini 4 Carbon (Medium)' },
    { id: 'gemini-4-carbon-high', label: 'Gemini 4 Carbon (High)' },
    { id: 'claude-sonnet-5-5-medium', label: 'Claude Sonnet 5.5 (Medium)' },
    { id: 'claude-sonnet-5-5-high', label: 'Claude Sonnet 5.5 (High)' },
    { id: 'gemini-pro-orchestrator-neon', label: 'Orchestrator (Neon)' },
  ],
  defaultModel: 'gemini-4-neon-medium',
  efforts: ['low', 'medium', 'high', 'xhigh', 'max'],
  error: null,
  engineProvider: 'agy',
  agyModel: 'gemini-4-neon-high',
  agyEffort: 'high',
  offlineMode: false,
  ...overrides,
});

const notInstalled = (): AgyStatus =>
  agyStatus({ installed: false, binaryPath: null, models: [], defaultModel: null, engineProvider: 'omlx', agyModel: null });

/** What `engines_status` returns once the Claude Code CLI is wired in. */
const unifiedStatus = (overrides: Record<string, unknown> = {}) => ({
  provider: 'claude',
  offlineMode: false,
  omlx: omlx(),
  agy: { installed: false, binaryPath: null, models: [], defaultModel: null, efforts: [], error: null },
  claude: {
    installed: true,
    binaryPath: '/usr/local/bin/claude',
    version: '2.1.336',
    models: [
      { id: 'sonnet', label: 'Claude Sonnet', efforts: ['low', 'medium', 'high', 'xhigh', 'max'] },
      { id: 'opus', label: 'Claude Opus', efforts: ['low', 'medium', 'high', 'xhigh', 'max'] },
      { id: 'haiku', label: 'Claude Haiku', efforts: ['low', 'medium', 'high'] },
    ],
    defaultModel: 'sonnet',
    efforts: ['low', 'medium', 'high', 'xhigh', 'max'],
    error: null,
  },
  agyModel: null,
  agyEffort: 'medium',
  claudeModel: 'sonnet',
  claudeEffort: 'medium',
  ...overrides,
});

const learner = (id: string, name: string, color: string) => ({ id, name, color, createdAt: 1, lastUsedAt: 1 });
const profiles: ProfilesState = {
  activeProfileId: 'default',
  profiles: [learner('default', 'Learner 1', '#16a34a'), learner('leo', 'Leo', '#d97706')],
};

const kiosk = (active: boolean): KioskStatus => ({
  active,
  hasPassword: true,
  autoEnter: false,
  lockedUntilMs: null,
  failedAttempts: 0,
  supported: true,
});

/* ---- harness ---- */

let root: HTMLDivElement;

beforeEach(() => {
  setLocale('en');
  detectUnified(null);
  HTMLDialogElement.prototype.showModal = function () {
    this.setAttribute('open', '');
  };
  HTMLDialogElement.prototype.close = function () {
    this.removeAttribute('open');
  };
  root = document.createElement('div');
  document.body.append(root);
  call.mockReset();
  subscribers.length = 0;
});

afterEach(() => {
  render(null, root);
  root.remove();
  document.documentElement.removeAttribute('data-theme');
  document.documentElement.removeAttribute('data-skin');
});

const flush = async (times = 4) => {
  for (let i = 0; i < times; i++) await act(async () => {});
};
const click = async (el: Element | null | undefined) => {
  expect(el, 'element to click').toBeTruthy();
  await act(() => void (el as HTMLElement).click());
  await flush(2);
};
const key = async (el: Element, k: string) => {
  await act(() => void el.dispatchEvent(new KeyboardEvent('keydown', { key: k, bubbles: true, cancelable: true })));
};
const buttons = (scope: ParentNode = root) => [...scope.querySelectorAll('button')];
const button = (text: RegExp, scope: ParentNode = root) =>
  buttons(scope).find((b) => text.test(b.textContent?.trim() ?? '') || text.test(b.getAttribute('aria-label') ?? ''));
const trigger = () => root.querySelector<HTMLButtonElement>('[data-testid="studio-menu-trigger"]')!;
const menu = () => root.querySelector<HTMLElement>('[data-testid="studio-menu"]');
const action = (name: string) => menu()?.querySelector<HTMLElement>(`[data-action="${name}"]`) ?? null;

/** A backend for the whole App: today's commands, with an optional `engines_status`. */
function backend(options: { agy?: AgyStatus; unified?: ReturnType<typeof unifiedStatus>; locked?: boolean } = {}) {
  call.mockImplementation(async (cmd: string) => {
    switch (cmd) {
      case 'profiles_list':
        return profiles;
      case 'get_settings':
        return {
          theme: 'dark',
          offlineMode: false,
          activeModel: null,
          onboardingCompleted: true,
          engineProvider: 'omlx',
          ...(options.unified ? { claudeModel: 'sonnet', claudeEffort: 'medium' } : {}),
        };
      case 'omlx_status':
        return omlx();
      case 'kiosk_status':
        return kiosk(options.locked ?? false);
      case 'get_learner_profile':
        return { configured: true, language: 'en' };
      case 'agy_status':
        return options.agy ?? notInstalled();
      case 'engines_status':
        if (!options.unified) throw new Error('unknown command');
        return options.unified;
      case 'get_study_stats':
        return { totalExplainers: 0, totalSubjects: 0, totalFlashcards: 0, dueFlashcards: 0, averageMastery: 0, totalQuizzesTaken: 0 };
      case 'app_update_status':
        return { state: 'up_to_date', currentVersion: '0.1.2' };
      case 'app_update_resume':
        return { conversationId: null };
      case 'list_subjects_tree':
      case 'list_conversations':
      case 'list_explainers':
      case 'syllabus_list':
        return cmd === 'syllabus_list' ? { syllabi: [], pendingUndoBatchId: null } : [];
      default:
        return null;
    }
  });
}

const commands = () => call.mock.calls.map(([cmd]) => cmd as string);

/* ---- the shell ---- */

describe('the learning-first shell', () => {
  it('keeps one studio anchor and nothing else that is not learning', async () => {
    backend();
    await act(() => void render(<App />, root));
    await flush(8);

    expect(root.querySelectorAll('[data-testid="studio-menu-trigger"]')).toHaveLength(1);
    expect(root.querySelectorAll('.studio-anchor')).toHaveLength(1);

    // Title bar: the sidebar toggle and the title, nothing more.
    const titlebar = root.querySelector('.titlebar')!;
    expect(buttons(titlebar)).toHaveLength(1);
    expect(titlebar.querySelector('[data-icon="sidebar"]')).not.toBeNull();
    for (const gone of ['.titlebar-search', '.profile-pill', '.engine-pill', '.kiosk-pill', '[data-icon="sun"]', '[data-icon="moon"]', '[data-icon="lock"]', '[data-icon="search"]']) {
      expect(titlebar.querySelector(gone), gone).toBeNull();
    }

    // The rail's foot is one anchor, not five rows; search lives once, at the top of the rail.
    const foot = root.querySelector('.rail-foot')!;
    expect(buttons(foot)).toHaveLength(1);
    expect(foot.querySelectorAll('li, select, .rail-item')).toHaveLength(0);
    expect(root.querySelectorAll('kbd')).toHaveLength(1);
    expect(root.querySelector('.rail-search kbd')!.textContent).toBe('⌘K');
    expect(root.querySelector('.update-pill, .ai-pill')).toBeNull();

    // At rest: who is studying, and which tutor answers.
    expect(trigger().querySelector('.studio-anchor-name')!.textContent).toBe('Learner 1');
    expect(trigger().querySelector('.studio-anchor-engine')!.textContent).toBe('Inkling');
    expect(trigger().querySelector('[data-ai="ready"]')).not.toBeNull();
    expect(commands()).not.toContain('engines_status');
  });

  it('switches learners from the anchor, in one progressive step', async () => {
    backend();
    await act(() => void render(<App />, root));
    await flush(8);

    await click(trigger());
    expect(trigger().getAttribute('aria-expanded')).toBe('true');
    await click(action('switch-learner'));
    expect(menu()).toBeNull();
    expect(root.querySelector('dialog[open] .profile-list')).not.toBeNull();

    call.mockImplementationOnce(async () => ({ activeProfileId: 'leo', profiles: profiles.profiles }));
    await click(buttons(root.querySelector('dialog[open]')!).find((b) => b.textContent === 'Leo'));
    expect(call).toHaveBeenCalledWith('profiles_switch', { id: 'leo' });
    expect(root.querySelector('dialog[open]')).toBeNull();
  });

  it('while locked, the title bar carries only the quiet lock and the menu still opens', async () => {
    backend({ locked: true, agy: agyStatus() });
    await act(() => void render(<App />, root));
    await flush(8);

    const titlebar = root.querySelector('.titlebar')!;
    expect(buttons(titlebar).map((b) => b.className.trim())).toEqual(['icon-button', 'kiosk-pill']);
    await click(trigger());
    expect(action('settings')!.hasAttribute('disabled')).toBe(true);
    expect(action('kiosk')!.textContent).toContain('Kiosk Locked');
  });

  it('asks the unified engines API only when the backend says it has one', async () => {
    backend({ unified: unifiedStatus() });
    await act(() => void render(<App />, root));
    await flush(8);
    expect(commands()).toContain('engines_status');
    expect(commands()).not.toContain('agy_status');
    expect(trigger().querySelector('.studio-anchor-engine')!.textContent).toBe('Claude Sonnet');
  });

  it('resets castFrameTick on sender disconnect and passes castDeckMode when building a Cast deck', async () => {
    const runningCast: CastStatus = {
      running: true,
      port: 8787,
      lanIp: '127.0.0.1',
      url: 'http://127.0.0.1:8787',
      httpsUrl: null,
      loopbackBaseUrl: 'http://127.0.0.1:8787',
      streamToken: 'tok-1',
      pin: '1234',
      sessionToken: 'sess-1',
      qrSvg: null,
      connectedDevice: 'iPad Pro',
      lastFrameAt: 100,
      frameSeq: 1,
      width: 1280,
      height: 720,
      sightEnabled: true,
      captureIntervalSecs: 15,
      snapshotCount: 1,
      airplayReady: true,
      dialReady: false,
      displayName: 'Didactum',
    };

    backend();
    const baseImpl = call.getMockImplementation()!;
    call.mockImplementation(async (cmd: string, args?: Record<string, unknown>) => {
      if (cmd === 'cast_status') return runningCast;
      if (cmd === 'cast_list_snapshots') return [];
      if (cmd === 'cast_sight_status') {
        return {
          status: 'caught_up',
          enabled: true,
          lastAnalyzedSeq: 1,
          latestSettledSeq: 1,
          lagFrames: 0,
          lastAnalyzedAt: 100,
          lastLatencyMs: 250,
          currentFeedback: {
            snapshotId: 'snap-1',
            seq: 1,
            capturedAt: 100,
            analyzedAt: 100,
            deviceName: 'iPad Pro',
            verdict: 'on_track',
            headline: 'Slide 1',
            feedback: 'Looking good',
            observation: 'Slide overview',
            suggestedPrompt: null,
            topic: 'Physics',
          },
          timeline: [],
          error: null,
        };
      }
      if (cmd === 'create_conversation') {
        return { id: 'conv-cast', title: 'Cast', subjectId: null, activeExplainerId: null, messageCount: 0, createdAt: 1, updatedAt: 1 };
      }
      if (cmd === 'send_chat_message') {
        return {
          userMessage: {
            id: 'msg-1',
            conversationId: 'conv-cast',
            role: 'user',
            content: String(args?.content ?? ''),
            reasoning: null,
            toolCalls: [],
            attachments: [],
            createdAt: 1,
          },
        };
      }
      return baseImpl(cmd, args);
    });

    await act(() => void render(<App />, root));
    await flush(8);

    // Open Cast directly from the single clean Cast row in StudioMenu (no #studio-cast-card).
    await click(trigger());
    expect(menu()!.querySelector('#studio-cast-card')).toBeNull();
    await click(action('receive-cast'));
    await flush(4);

    // Live frame arrives -> CastStage renders live view.
    await emitEvent('castFrame', { deviceName: 'iPad Pro', frameSeq: 2 });
    const stage = root.querySelector('section.cast-stage')!;
    expect(stage).not.toBeNull();
    expect(stage.classList.contains('live')).toBe(true);

    await click(stage.querySelector<HTMLButtonElement>('.cast-sight-toggle')!);
    // Build Deck explicitly passes castDeckMode: true so non-English prompts trigger deck synthesis.
    const buildDeckBtn = button(/Build Deck/i, stage);
    expect(buildDeckBtn).toBeTruthy();
    await click(buildDeckBtn);
    await flush(4);
    expect(call).toHaveBeenCalledWith(
      'send_chat_message',
      expect.objectContaining({ castDeckMode: true }),
    );

    // Sender disconnects (connectedDevice: null, frameSeq: 0) -> castFrameTick resets to 0 immediately.
    await emitEvent('castStatus', { ...runningCast, connectedDevice: null, frameSeq: 0 });
    await flush(4);
    const updatedStage = root.querySelector('section.cast-stage')!;
    expect(updatedStage.classList.contains('cast-idle')).toBe(true);
    expect(updatedStage.classList.contains('live')).toBe(false);
  });
});

/* ---- the menu ---- */

const props = (overrides: Partial<StudioMenuProps> = {}): StudioMenuProps => ({
  profiles,
  engines: fromAgyStatus(notInstalled()),
  omlx: omlx(),
  theme: 'dark',
  skin: 'classic',
  locked: false,
  kioskAvailable: true,
  collapsed: false,
  onEngines: vi.fn(),
  onTheme: vi.fn(),
  onSkin: vi.fn(),
  onLanguage: vi.fn(),
  onSwitchLearner: vi.fn(),
  onLearningProfile: vi.fn(),
  onToggleKiosk: vi.fn(),
  onShare: vi.fn(),
  onOpenSettings: vi.fn(),
  ...overrides,
});

const mountMenu = async (overrides: Partial<StudioMenuProps> = {}) => {
  const p = props(overrides);
  await act(() => void render(<StudioMenu {...p} />, root));
  await flush();
  return p;
};

const openMenu = async (overrides: Partial<StudioMenuProps> = {}) => {
  const p = await mountMenu(overrides);
  await click(trigger());
  expect(menu()).not.toBeNull();
  return p;
};

const openTutor = async () => {
  await click(action('ai-tutor'));
  expect(action('ai-tutor')!.getAttribute('aria-expanded')).toBe('true');
};

const providerButtons = () => buttons(root.querySelector('.studio-providers')!).map((b) => b.textContent);
const effortButtons = () => buttons(root.querySelector('.studio-efforts')!);

describe('the Studio menu', () => {
  it('reveals learner, AI tutor, language, theme, kiosk, AirDrop and settings in one layer', async () => {
    call.mockResolvedValue({ state: 'up_to_date', currentVersion: '0.1.2' });
    const p = await openMenu();
    const layer = menu()!;
    expect(layer.getAttribute('role')).toBe('dialog');
    expect(layer.querySelector('.studio-learner')!.textContent).toContain('Learner 1');
    expect(action('switch-learner')!.textContent).toBe('Switch / Add');
    expect(action('learning-profile')!.textContent).toBe('Learning Profile');
    expect(action('ai-tutor')!.textContent).toContain('AI Tutor');
    expect(layer.querySelector<HTMLSelectElement>('select[aria-label="Language"]')!.options).toHaveLength(12);
    expect(layer.querySelector('.studio-theme [aria-pressed="true"]')!.getAttribute('aria-label')).toBe('Switch to Chalkboard Dark');
    const skinButtons = buttons(layer.querySelector('.studio-skin')!);
    expect(skinButtons.map((b) => b.textContent?.trim())).toEqual(['Classic', 'Modern', 'Minimalist']);
    expect(skinButtons.find((b) => b.getAttribute('aria-pressed') === 'true')?.textContent?.trim()).toBe('Classic');
    expect(action('kiosk')!.textContent).toContain('Kiosk Mode');
    expect(action('kiosk')!.textContent).toContain('⌘⇧L');
    expect(action('share')!.textContent).toBe('Share Didactum (AirDrop)');
    expect(action('settings')!.textContent).toContain('Settings & Updates');

    await click(action('settings'));
    expect(p.onOpenSettings).toHaveBeenCalledTimes(1);
    expect(menu()).toBeNull();
    expect(document.activeElement).toBe(trigger());
  });

  it('every row does its job', async () => {
    call.mockResolvedValue({ state: 'up_to_date', currentVersion: '0.1.2' });
    const p = await openMenu();
    await click(action('learning-profile'));
    expect(p.onLearningProfile).toHaveBeenCalled();

    for (const [name, handler] of [
      ['switch-learner', p.onSwitchLearner],
      ['kiosk', p.onToggleKiosk],
      ['share', p.onShare],
    ] as const) {
      await click(trigger());
      await click(action(name));
      expect(handler, name).toHaveBeenCalledTimes(1);
    }

    await click(trigger());
    await click(button(/Switch to Parchment Light/, menu()!));
    expect(p.onTheme).toHaveBeenCalledWith('light');

    await click(button(/^Modern$/, menu()!.querySelector('.studio-skin')!));
    expect(p.onSkin).toHaveBeenCalledWith('modern');
    await click(button(/^Minimalist$/, menu()!.querySelector('.studio-skin')!));
    expect(p.onSkin).toHaveBeenCalledWith('minimalist');

    const language = menu()!.querySelector<HTMLSelectElement>('select[aria-label="Language"]')!;
    language.value = 'ar';
    await act(() => void language.dispatchEvent(new Event('change', { bubbles: true })));
    expect(p.onLanguage).toHaveBeenCalledWith('ar');
  });

  it('shows only the local engine on a Mac without agy or Claude', async () => {
    call.mockResolvedValue({ state: 'up_to_date', currentVersion: '0.1.2' });
    await openMenu();
    const row = action('ai-tutor')!;
    expect(row.tagName).toBe('BUTTON');
    expect(row.textContent).toContain('Inkling');
    expect(menu()!.querySelector('.studio-providers, .studio-efforts, select[aria-labelledby]')).toBeNull();
    expect(menu()!.textContent).not.toMatch(/\bagy\b|Claude/);

    // When oMLX is not installed either, the AI Tutor row stays a static indicator.
    render(null, root);
    await openMenu({ omlx: omlx({ installed: false, running: false, activeModel: null, loadedModels: [] }) });
    const staticRow = action('ai-tutor')!;
    expect(staticRow.tagName).toBe('DIV');
    expect(staticRow.textContent).toContain('Setup Local AI');
  });

  it('never locks out agy after switching to Local and allows swapping local models then returning to agy', async () => {
    const installedCatalog = [
      {
        id: 'gemma-4-12B-it-MLX-4bit',
        displayName: 'Gemma 4 12B · Compact (4-bit)',
        repoId: 'lmstudio-community/gemma-4-12B-it-MLX-4bit',
        family: 'gemma4',
        shortName: 'Gemma 4',
        familyLabel: 'Gemma 4',
        sizeGb: 6.77,
        minRamGb: 16,
        supportsVision: true,
        recommendedForHost: true,
        shortOfRam: false,
        fitLabel: 'Recommended for your Mac',
        installed: true,
        localPath: '/models/gemma-4-12B-it-MLX-4bit',
      },
      {
        id: 'Qwen3.5-9B-MLX-4bit',
        displayName: 'Qwen 3.5 9B · Compact (4-bit)',
        repoId: 'mlx-community/Qwen3.5-9B-MLX-4bit',
        family: 'qwen',
        shortName: 'Qwen 3.5',
        familyLabel: 'Qwen',
        sizeGb: 5.98,
        minRamGb: 16,
        supportsVision: true,
        recommendedForHost: false,
        shortOfRam: false,
        fitLabel: 'Fits comfortably',
        installed: true,
        localPath: '/models/Qwen3.5-9B-MLX-4bit',
      },
      {
        id: 'Inkling-2-Mini-oQ2.5e-mtp',
        displayName: 'Inkling 2 Mini · Compact (2.5-bit)',
        repoId: 'mlx-community/Inkling-2-Mini-oQ2.5e-mtp',
        family: 'inkling',
        shortName: 'Inkling',
        familyLabel: 'Inkling',
        sizeGb: 11.6,
        minRamGb: 16,
        supportsVision: true,
        recommendedForHost: false,
        shortOfRam: false,
        fitLabel: 'Fits comfortably',
        installed: true,
        localPath: '/models/Inkling-2-Mini-oQ2.5e-mtp',
      },
    ];

    let currentEngines: Engines = fromAgyStatus(agyStatus());
    let currentOmlx: OmlxStatus = omlx({
      activeModel: 'gemma-4-12B-it-MLX-4bit',
      loadedModels: ['gemma-4-12B-it-MLX-4bit'],
    });
    const onOmlx = vi.fn((next: OmlxStatus) => {
      currentOmlx = next;
    });
    const onEngines = vi.fn((next: Engines) => {
      currentEngines = next;
    });

    call.mockImplementation(async (cmd: string, args?: Record<string, unknown>) => {
      if (cmd === 'app_update_status') return { state: 'up_to_date', currentVersion: '0.4.1' };
      if (cmd === 'omlx_models') return installedCatalog;
      if (cmd === 'omlx_set_active_model') {
        const modelId = String(args?.modelId ?? '');
        return omlx({ activeModel: modelId, loadedModels: [modelId] });
      }
      if (cmd === 'set_inference_selection') {
        const nextProvider = String(args?.provider ?? 'omlx');
        return {
          ...agyStatus({ engineProvider: nextProvider as 'omlx' | 'agy' }),
          provider: nextProvider,
          agy: {
            installed: true,
            binaryPath: '/opt/homebrew/bin/agy',
            models: agyStatus().models,
            defaultModel: 'gemini-4-neon-medium',
            efforts: ['low', 'medium', 'high', 'xhigh', 'max'],
            error: null,
          },
          claude: { installed: false, binaryPath: null, models: [], defaultModel: null, efforts: [], error: null },
          claudeModel: null,
          claudeEffort: 'medium',
        };
      }
      return null;
    });

    const rerender = async () => {
      await act(() =>
        void render(
          <StudioMenu
            {...props({
              engines: currentEngines,
              omlx: currentOmlx,
              onEngines,
              onOmlx,
            })}
          />,
          root,
        ),
      );
      await flush();
    };

    await rerender();
    await click(trigger());
    await openTutor();
    expect(providerButtons()).toEqual(['Local', 'Antigravity']);

    // 1. Switch from agy -> Local.
    await click(button(/^Local$/, root.querySelector('.studio-providers')!));
    expect(currentEngines.provider).toBe('omlx');
    expect(currentEngines.agy?.installed).toBe(true);
    await rerender();

    // 2. agy button MUST remain visible & clickable, AND installed local models appear in <select>.
    expect(providerButtons()).toEqual(['Local', 'Antigravity']);
    const agyBtn = buttons(root.querySelector('.studio-providers')!).find((b) => b.textContent === 'Antigravity')!;
    expect(agyBtn.disabled).toBe(false);
    const localSelect = menu()!.querySelector<HTMLSelectElement>('.model-picker select')!;
    expect(localSelect).not.toBeNull();
    expect([...localSelect.options].map((o) => o.textContent)).toEqual([
      'Gemma 4 12B · Compact (4-bit)',
      'Qwen 3.5 9B · Compact (4-bit)',
      'Inkling 2 Mini · Compact (2.5-bit)',
    ]);

    // 3. Swap local model to Qwen 3.5 9B.
    localSelect.value = 'Qwen3.5-9B-MLX-4bit';
    await act(() => void localSelect.dispatchEvent(new Event('change', { bubbles: true })));
    await flush();
    expect(call).toHaveBeenCalledWith('omlx_set_active_model', { modelId: 'Qwen3.5-9B-MLX-4bit' });
    expect(onOmlx).toHaveBeenCalledWith(expect.objectContaining({ activeModel: 'Qwen3.5-9B-MLX-4bit' }));
    await rerender();

    // 4. Click agy right afterward -> switches cleanly back to agy!
    await click(button(/^Antigravity$/, root.querySelector('.studio-providers')!));
    expect(call).toHaveBeenCalledWith(
      'set_inference_selection',
      expect.objectContaining({ provider: 'agy' }),
    );
    expect(currentEngines.provider).toBe('agy');
    expect(currentEngines.agy?.installed).toBe(true);
  });

  it('keeps agy clickable even when an older backend omits the nested agy key on switch to Local', async () => {
    let currentEngines: Engines = fromAgyStatus(agyStatus());
    const onEngines = vi.fn((next: Engines) => {
      currentEngines = next;
    });

    call.mockImplementation(async (cmd: string, args?: Record<string, unknown>) => {
      if (cmd === 'app_update_status') return { state: 'up_to_date', currentVersion: '0.4.1' };
      if (cmd === 'set_inference_selection') {
        const nextProvider = String(args?.provider ?? 'omlx');
        // Exact buggy legacy shape: top-level installed/models + provider + claude, NO nested `agy` key.
        return {
          ...agyStatus({ engineProvider: nextProvider as 'omlx' | 'agy' }),
          provider: nextProvider,
          claude: { installed: false, binaryPath: null, models: [], defaultModel: null, efforts: [], error: null },
          claudeModel: null,
          claudeEffort: 'medium',
        };
      }
      return null;
    });

    const rerender = async () => {
      await act(() => void render(<StudioMenu {...props({ engines: currentEngines, onEngines })} />, root));
      await flush();
    };

    await rerender();
    await click(trigger());
    await openTutor();
    await click(button(/^Local$/, root.querySelector('.studio-providers')!));
    expect(currentEngines.provider).toBe('omlx');
    expect(currentEngines.agy?.installed).toBe(true);
    await rerender();

    expect(providerButtons()).toEqual(['Local', 'Antigravity']);
    await click(button(/^Antigravity$/, root.querySelector('.studio-providers')!));
    expect(currentEngines.provider).toBe('agy');
  });

  it('offers installed CLIs with a clean model list and only the efforts the model supports', async () => {
    call.mockResolvedValue({ state: 'up_to_date', currentVersion: '0.1.2' });
    const engines = fromAgyStatus(agyStatus());
    const p = await openMenu({ engines });
    expect(trigger().querySelector('.studio-anchor-engine')!.textContent).toBe('Gemini 4 Neon');
    await openTutor();

    expect(providerButtons()).toEqual(['Local', 'Antigravity']);
    const model = menu()!.querySelector<HTMLSelectElement>('select[aria-labelledby="studio-model-label"]')!;
    expect([...model.options].map((o) => o.textContent)).toEqual([
      'Gemini 4 Neon',
      'Gemini 4 Carbon',
      'Orchestrator (Neon)',
      'Claude Sonnet 5.5',
    ]);
    expect(model.value).toBe('gemini-4-neon');
    expect(effortButtons().map((b) => b.textContent)).toEqual(['Low', 'Med', 'High', 'XHigh']);
    expect(effortButtons().find((b) => b.getAttribute('aria-pressed') === 'true')!.textContent).toBe('High');

    // Picking an effort sends the CLI id that already carries it, so `--effort` never conflicts.
    call.mockResolvedValueOnce(agyStatus({ agyModel: 'gemini-4-neon-xhigh', agyEffort: 'xhigh' }));
    await click(effortButtons().find((b) => b.textContent === 'XHigh'));
    expect(call).toHaveBeenCalledWith('set_inference_selection', {
      provider: 'agy',
      agyModel: 'gemini-4-neon-xhigh',
      agyEffort: 'xhigh',
    });
    expect((p.onEngines as ReturnType<typeof vi.fn>).mock.calls.at(-1)![0].agy.effort).toBe('xhigh');

    // A model without XHigh lands on its nearest effort.
    call.mockResolvedValueOnce(agyStatus({ agyModel: 'gemini-4-carbon-high', agyEffort: 'high' }));
    model.value = 'gemini-4-carbon';
    await act(() => void model.dispatchEvent(new Event('change', { bubbles: true })));
    await flush();
    expect(call).toHaveBeenCalledWith('set_inference_selection', {
      provider: 'agy',
      agyModel: 'gemini-4-carbon-high',
      agyEffort: 'high',
    });
  });

  it('works in Kiosk Mode: model and effort change without unlocking', async () => {
    call.mockResolvedValue({ state: 'up_to_date', currentVersion: '0.1.2' });
    const p = await openMenu({ engines: fromAgyStatus(agyStatus()), locked: true, onShare: undefined });
    expect(action('share')).toBeNull();
    expect(action('settings')!.hasAttribute('disabled')).toBe(true);
    expect(action('settings')!.title).toBe('Unlock Kiosk Mode to change settings');

    await click(button(/^Modern$/, menu()!.querySelector('.studio-skin')!));
    expect(p.onSkin).toHaveBeenCalledWith('modern');
    expect(call).not.toHaveBeenCalledWith('kiosk_disable', expect.anything());

    await openTutor();

    call.mockResolvedValueOnce(agyStatus({ agyModel: 'gemini-4-neon-low', agyEffort: 'low' }));
    await click(effortButtons().find((b) => b.textContent === 'Low'));
    expect(call).toHaveBeenCalledWith('set_inference_selection', { provider: 'agy', agyModel: 'gemini-4-neon-low', agyEffort: 'low' });
    expect(call).not.toHaveBeenCalledWith('kiosk_disable', expect.anything());
    expect(p.onEngines).toHaveBeenCalled();
    expect(root.querySelector('dialog')).toBeNull();
  });

  it('pauses cloud tutors with a quiet hint in Strict Offline Mode', async () => {
    call.mockResolvedValue({ state: 'up_to_date', currentVersion: '0.1.2' });
    await openMenu({ engines: fromAgyStatus(agyStatus({ offlineMode: true })) });
    await openTutor();
    const agy = buttons(root.querySelector('.studio-providers')!).find((b) => b.textContent === 'Antigravity')!;
    expect(agy.disabled).toBe(true);
    expect(agy.title).toContain('Offline Mode');
    expect(menu()!.textContent).toContain('Cloud tutors are off');
    expect(menu()!.querySelector('[data-action="copy-mcp"]')).toBeNull();
    const online = buttons(menu()!).find((b) => b.textContent === 'Go online')!;
    expect(online).toBeDefined();
    await act(async () => void online.click());
    expect(call).toHaveBeenCalledWith('omlx_set_offline_mode', { offline: false });
    expect(menu()!.querySelector('.studio-efforts')).toBeNull();
  });

  it('switches to Claude through the unified engines API', async () => {
    call.mockResolvedValue({ state: 'up_to_date', currentVersion: '0.1.2' });
    detectUnified({ claudeModel: 'sonnet' });
    const engines = normalizeEngines(unifiedStatus({ provider: 'omlx' }))!;
    const p = await openMenu({ engines });
    await openTutor();
    expect(providerButtons()).toEqual(['Local', 'Claude']);
    expect(menu()!.querySelector('.studio-efforts')).toBeNull();

    call.mockResolvedValueOnce(unifiedStatus());
    await click(button(/^Claude$/, root.querySelector('.studio-providers')!));
    expect(call).toHaveBeenCalledWith('set_inference_selection', { provider: 'claude', claudeModel: 'sonnet', claudeEffort: 'medium' });
    const next = (p.onEngines as ReturnType<typeof vi.fn>).mock.calls.at(-1)![0] as Engines;
    expect(next.provider).toBe('claude');

    await act(() => void render(<StudioMenu {...props({ engines: next })} />, root));
    await flush();
    expect(effortButtons().map((b) => b.textContent)).toEqual(['Low', 'Med', 'High', 'XHigh', 'Max']);
  });

  it('a staged update shows one calm dot and a one-line restart', async () => {
    call.mockImplementation(async (cmd: string) =>
      cmd === 'app_update_status' ? { state: 'ready', currentVersion: '0.1.2', latestVersion: '0.1.3', notes: '' } : null,
    );
    await mountMenu();
    expect(trigger().querySelector('.studio-update-dot')).not.toBeNull();
    expect(trigger().getAttribute('aria-label')).toContain('Update ready');
    await click(trigger());
    expect(menu()!.querySelector('.studio-update')!.textContent).toContain('Didactum v0.1.3 ready');
    await click(action('restart'));
    expect(call).toHaveBeenCalledWith('app_update_apply');

    // Never while locked: an update must not restart a Kiosk session.
    render(null, root);
    await mountMenu({ locked: true });
    expect(trigger().querySelector('.studio-update-dot')).toBeNull();
  });

  it('is keyboard-first: focus moves in, arrows walk the rows, Escape returns to the anchor', async () => {
    call.mockResolvedValue({ state: 'up_to_date', currentVersion: '0.1.2' });
    await openMenu();
    expect(document.activeElement).toBe(action('switch-learner'));
    await key(document.activeElement!, 'ArrowDown');
    expect(document.activeElement).toBe(action('learning-profile'));
    await key(document.activeElement!, 'ArrowUp');
    await key(document.activeElement!, 'ArrowUp');
    expect(document.activeElement).toBe(action('settings'));
    await key(document.activeElement!, 'Home');
    expect(document.activeElement).toBe(action('switch-learner'));

    const escape = new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true });
    await act(() => void document.activeElement!.dispatchEvent(escape));
    expect(escape.defaultPrevented).toBe(true);
    expect(menu()).toBeNull();
    expect(document.activeElement).toBe(trigger());
  });

  it('shows installed and benchmarked downloadable models in one dropdown and downloads + auto-switches on select', async () => {
    const mixedCatalog: ModelCatalogItem[] = [
      {
        id: 'Inkling-2-Mini-oQ4e-mtp',
        displayName: 'Inkling 2 Mini · Balanced (4-bit)',
        repoId: 'mlx-community/Inkling-2-Mini-oQ4e-mtp',
        family: 'inkling',
        shortName: 'Inkling',
        familyLabel: 'Inkling',
        sizeGb: 16.9,
        minRamGb: 24,
        supportsVision: true,
        recommendedForHost: true,
        shortOfRam: false,
        fitLabel: 'Loaded & ready on oMLX',
        installed: true,
        localPath: '/models/Inkling-2-Mini-oQ4e-mtp',
      },
      {
        id: 'gemma-4-12B-it-MLX-4bit',
        displayName: 'Gemma 4 12B · Compact (4-bit)',
        repoId: 'lmstudio-community/gemma-4-12B-it-MLX-4bit',
        family: 'gemma4',
        shortName: 'Gemma 4',
        familyLabel: 'Gemma 4',
        sizeGb: 6.77,
        minRamGb: 16,
        supportsVision: true,
        recommendedForHost: false,
        shortOfRam: false,
        fitLabel: 'Fits comfortably',
        installed: false,
        localPath: null,
      },
      {
        id: 'Qwen3.5-9B-MLX-4bit',
        displayName: 'Qwen 3.5 9B · Compact (4-bit)',
        repoId: 'mlx-community/Qwen3.5-9B-MLX-4bit',
        family: 'qwen',
        shortName: 'Qwen 3.5',
        familyLabel: 'Qwen',
        sizeGb: 5.98,
        minRamGb: 16,
        supportsVision: true,
        recommendedForHost: false,
        shortOfRam: false,
        fitLabel: 'Fits comfortably',
        installed: false,
        localPath: null,
      },
      {
        id: 'Inkling-2-Mini-oQ2.5e-mtp',
        displayName: 'Inkling 2 Mini · Compact (2.5-bit)',
        repoId: 'mlx-community/Inkling-2-Mini-oQ2.5e-mtp',
        family: 'inkling',
        shortName: 'Inkling',
        familyLabel: 'Inkling',
        sizeGb: 11.6,
        minRamGb: 16,
        supportsVision: true,
        recommendedForHost: false,
        shortOfRam: false,
        fitLabel: 'Fits comfortably',
        installed: false,
        localPath: null,
      },
    ];

    let resolveDownload!: (value: ModelCatalogItem) => void;
    let downloadedGemma = false;
    const onOmlx = vi.fn();
    call.mockImplementation(async (cmd: string, args?: Record<string, unknown>) => {
      if (cmd === 'app_update_status') return { state: 'up_to_date', currentVersion: '0.4.2' };
      if (cmd === 'omlx_models') {
        return mixedCatalog.map((m) =>
          downloadedGemma && m.id === 'gemma-4-12B-it-MLX-4bit' ? { ...m, installed: true } : m,
        );
      }
      if (cmd === 'omlx_download_model') {
        return new Promise<ModelCatalogItem>((resolve) => {
          resolveDownload = (item) => {
            downloadedGemma = true;
            resolve(item);
          };
        });
      }
      if (cmd === 'omlx_set_active_model') {
        const modelId = String(args?.modelId ?? '');
        return omlx({ activeModel: modelId, loadedModels: [modelId] });
      }
      return null;
    });

    const liveProgress = {
      stage: 'downloading',
      message: 'Downloading Gemma 4 12B',
      percent: 42,
      bytesDone: 42,
      bytesTotal: 100,
      done: false,
      error: null,
    };

    await openMenu({
      engines: fromAgyStatus(notInstalled()),
      omlx: omlx({ activeModel: 'Inkling-2-Mini-oQ4e-mtp', loadedModels: ['Inkling-2-Mini-oQ4e-mtp'] }),
      progress: liveProgress,
      onOmlx,
    });
    await openTutor();

    const localSelect = menu()!.querySelector<HTMLSelectElement>('.model-picker select')!;
    expect(localSelect).not.toBeNull();
    const groups = [...localSelect.querySelectorAll('optgroup')];
    expect(groups.map((g) => g.label)).toEqual(['Ready', 'Gemma 4', 'Qwen', 'Inkling']);
    const optionTexts = [...localSelect.options].map((o) => o.textContent);
    expect(optionTexts).toEqual([
      'Inkling 2 Mini · Balanced (4-bit)',
      'Gemma 4 12B · Compact (4-bit) · 6.8 GB',
      'Qwen 3.5 9B · Compact (4-bit) · 6 GB',
      'Inkling 2 Mini · Compact (2.5-bit) · 11.6 GB',
    ]);

    // Selecting an uninstalled model starts omlx_download_model and renders inline progress.
    localSelect.value = 'gemma-4-12B-it-MLX-4bit';
    await act(() => void localSelect.dispatchEvent(new Event('change', { bubbles: true })));
    await flush(2);
    expect(call).toHaveBeenCalledWith('omlx_download_model', {
      repoId: 'lmstudio-community/gemma-4-12B-it-MLX-4bit',
    });
    const prog = menu()!.querySelector('[data-testid="model-progress"]');
    expect(prog).not.toBeNull();
    expect(prog!.textContent).toContain('42%');

    // Completing the download automatically activates the downloaded model.
    await act(async () => {
      resolveDownload({ ...mixedCatalog[1]!, installed: true });
    });
    await flush(6);
    expect(call).toHaveBeenCalledWith('omlx_set_active_model', { modelId: 'gemma-4-12B-it-MLX-4bit' });
    expect(onOmlx).toHaveBeenCalledWith(expect.objectContaining({ activeModel: 'gemma-4-12B-it-MLX-4bit' }));
  });

  it('offers a 1-click Start button when local oMLX is installed but stopped', async () => {
    const onOmlx = vi.fn();
    call.mockImplementation(async (cmd: string) => {
      if (cmd === 'app_update_status') return { state: 'up_to_date', currentVersion: '0.4.2' };
      if (cmd === 'omlx_models') return [];
      if (cmd === 'omlx_start') return omlx({ running: true, loading: false });
      return null;
    });
    await openMenu({
      engines: fromAgyStatus(notInstalled()),
      omlx: omlx({ installed: true, running: false, loading: false }),
      onOmlx,
    });
    await openTutor();
    const startBtn = action('start-omlx');
    expect(startBtn).not.toBeNull();
    await click(startBtn);
    expect(call).toHaveBeenCalledWith('omlx_start');
    expect(onOmlx).toHaveBeenCalledWith(expect.objectContaining({ running: true }));
  });

  it('never renders cramped #studio-cast-card and opens Cast cleanly via the single row', async () => {
    call.mockResolvedValue({ state: 'up_to_date', currentVersion: '0.4.2' });
    const onToggleCast = vi.fn();
    const onOpenCastStage = vi.fn();
    const activeCast: CastStatus = {
      running: true,
      port: 8787,
      lanIp: '127.0.0.1',
      url: 'http://127.0.0.1:8787',
      httpsUrl: null,
      loopbackBaseUrl: 'http://127.0.0.1:8787',
      streamToken: 'tok',
      pin: '4321',
      sessionToken: 'sess',
      qrSvg: '<svg></svg>',
      connectedDevice: 'iPad Pro',
      lastFrameAt: 100,
      frameSeq: 1,
      width: 1280,
      height: 720,
      sightEnabled: true,
      captureIntervalSecs: 15,
      snapshotCount: 1,
      airplayReady: true,
      dialReady: false,
    };

    await openMenu({ cast: activeCast, onToggleCast, onOpenCastStage });
    expect(menu()!.querySelector('#studio-cast-card')).toBeNull();
    const castRow = action('receive-cast')!;
    expect(castRow).not.toBeNull();
    expect(castRow.textContent).toContain('Cast');
    expect(castRow.textContent).toContain('iPad Pro');

    await click(castRow);
    expect(onOpenCastStage).toHaveBeenCalledTimes(1);
    expect(onToggleCast).not.toHaveBeenCalled();
    expect(menu()).toBeNull();
  });

  it('collapses to a single avatar, and reads right to left in Arabic', async () => {
    call.mockResolvedValue({ state: 'up_to_date', currentVersion: '0.1.2' });
    setLocale('ar');
    await openMenu({ collapsed: true });
    expect(document.documentElement.dir).toBe('rtl');
    expect(trigger().querySelector('.studio-avatar')!.textContent).toBe('L');
    expect(menu()!.classList.contains('beside')).toBe(true);
    expect(menu()!.getAttribute('aria-label')).toBe('قائمة الاستوديو');
    expect(action('settings')!.textContent).toContain('الإعدادات والتحديثات');
    expect(menu()!.style.insetInlineStart).toMatch(/px$/);
  });

  it('keeps the active local model selected even when owner-prefixed or external and shows RAM requirements on oversized models', async () => {
    const catalog: ModelCatalogItem[] = [
      {
        id: 'gemma-4-12B-it-MLX-4bit',
        displayName: 'Gemma 4 12B · Compact (4-bit)',
        repoId: 'lmstudio-community/gemma-4-12B-it-MLX-4bit',
        family: 'gemma4',
        shortName: 'Gemma 4',
        familyLabel: 'Gemma 4',
        sizeGb: 6.77,
        minRamGb: 16,
        supportsVision: true,
        recommendedForHost: false,
        shortOfRam: false,
        fitLabel: 'Fits comfortably',
        installed: true,
        localPath: '/models/gemma-4-12B-it-MLX-4bit',
      },
      {
        id: 'Qwen4-35B-A3B-oQ4e-mtp',
        displayName: 'Qwen4 35B-A3B · High-Capacity VLM (4-bit)',
        repoId: 'mlx-community/Qwen4-35B-A3B-oQ4e-mtp',
        family: 'qwen4',
        shortName: 'Qwen4',
        familyLabel: 'Qwen4',
        sizeGb: 35.2,
        minRamGb: 48,
        supportsVision: true,
        recommendedForHost: false,
        shortOfRam: true,
        fitLabel: 'Needs 48 GB RAM',
        installed: true,
        localPath: '/models/Qwen4-35B-A3B-oQ4e-mtp',
      },
    ];
    call.mockImplementation(async (cmd: string) => {
      if (cmd === 'app_update_status') return { state: 'up_to_date', currentVersion: '0.4.10' };
      if (cmd === 'omlx_models') return catalog;
      return null;
    });
    await openMenu({
      engines: fromAgyStatus(notInstalled()),
      omlx: omlx({
        running: true,
        loading: false,
        activeModel: 'Inkling-2-Mini-4bit',
        loadedModels: ['Inkling-2-Mini-4bit'],
      }),
    });
    await openTutor();
    const localSelect = menu()!.querySelector<HTMLSelectElement>('.model-picker select')!;
    expect(localSelect).not.toBeNull();
    // Must show the actually-active Inkling model rather than falling back to Gemma 4 12B.
    expect(localSelect.value).toBe('Inkling-2-Mini-4bit');
    const optionTexts = [...localSelect.options].map((o) => o.textContent);
    expect(optionTexts[0]).toBe('Inkling');
    expect(optionTexts).toContain('Qwen4 35B-A3B · High-Capacity VLM (4-bit) · Needs 48 GB RAM');
  });
});

/* ---- the engine model ---- */

describe('engines', () => {
  it('collapses per-effort CLI ids into base models with their real efforts', () => {
    const models = groupModels(agyStatus().models);
    expect(models.map((m) => [m.id, m.label, m.efforts.join(',')])).toEqual([
      ['gemini-4-neon', 'Gemini 4 Neon', 'low,medium,high,xhigh'],
      ['gemini-4-carbon', 'Gemini 4 Carbon', 'low,medium,high'],
      ['claude-sonnet-5-5', 'Claude Sonnet 5.5', 'medium,high'],
      ['gemini-pro-orchestrator-neon', 'Orchestrator (Neon)', ''],
    ]);
    expect(models[0].variants.xhigh).toBe('gemini-4-neon-xhigh');
  });

  it('passes already-grouped models through untouched', () => {
    const models = groupModels([{ id: 'gemini-4-neon', label: 'Gemini 4 Neon', efforts: ['high', 'low'] }]);
    expect(models).toEqual([{ id: 'gemini-4-neon', label: 'Gemini 4 Neon', efforts: ['low', 'high'], variants: {} }]);
  });

  it('clamps to the nearest effort, preferring the stronger on a tie', () => {
    expect(clampEffort('xhigh', ['low', 'medium', 'high'])).toBe('high');
    expect(clampEffort('medium', ['low', 'high'])).toBe('high');
    expect(clampEffort('max', [])).toBe('max');
  });

  it('a standalone model keeps the CLI effort flag; a stale suffixed selection resolves to its base', () => {
    const engines = fromAgyStatus(agyStatus({ agyModel: 'gemini-pro-orchestrator-neon', agyEffort: 'medium' }));
    expect(engines.agy!.model).toBe('gemini-pro-orchestrator-neon');
    expect(selectionArgs(engines, { provider: 'agy' })).toEqual({
      provider: 'agy',
      agyModel: 'gemini-pro-orchestrator-neon',
      agyEffort: 'medium',
    });
    expect(fromAgyStatus(agyStatus({ agyModel: 'gemini-4-carbon-medium', agyEffort: 'xhigh' })).agy).toMatchObject({
      model: 'gemini-4-carbon',
      effort: 'high',
    });
  });

  it('reads both reply shapes and names the tutor after the active engine', () => {
    expect(normalizeEngines(null)).toBeNull();
    const agyOnly = normalizeEngines(agyStatus())!;
    expect(agyOnly.claude).toBeNull();
    expect(tutorName(agyOnly, omlx())).toBe('Gemini 4 Neon');
    expect(tutorName({ ...agyOnly, offlineMode: true }, omlx())).toBe('Inkling');
    expect(tutorName(fromAgyStatus(notInstalled()), omlx())).toBe('Inkling');
    expect(tutorName(normalizeEngines(unifiedStatus())!, omlx())).toBe('Claude Sonnet');
  });

  it('preserves agy when a unified reply omits the nested agy key (legacy flat shape)', () => {
    const buggyReply = {
      ...agyStatus({ engineProvider: 'omlx', offlineMode: false }),
      provider: 'omlx',
      claude: { installed: false, binaryPath: null, models: [], defaultModel: null, efforts: [], error: null },
      claudeModel: null,
      claudeEffort: 'medium',
    };
    const parsed = normalizeEngines(buggyReply);
    expect(parsed).not.toBeNull();
    expect(parsed!.provider).toBe('omlx');
    expect(parsed!.agy?.installed).toBe(true);
    expect(parsed!.agy?.models.length).toBeGreaterThan(0);
    expect(parsed!.claude?.installed).toBe(false);
  });

  it('asks the backend that exists: agy_status today, engines_status once settings carry Claude', async () => {
    call.mockResolvedValue(agyStatus());
    detectUnified({ theme: 'dark' });
    await fetchEngines();
    expect(call).toHaveBeenLastCalledWith('agy_status');
    call.mockResolvedValue(unifiedStatus());
    detectUnified({ claudeModel: 'sonnet' });
    expect((await fetchEngines())!.provider).toBe('claude');
    expect(call).toHaveBeenLastCalledWith('engines_status');
  });
});

describe('studio skin persistence and flash-guard', () => {
  it('stores and restores skin via localStorage flash-guard and App persists changes to backend', async () => {
    const origStorage = Object.getOwnPropertyDescriptor(globalThis, 'localStorage');
    const mem = new Map<string, string>();
    Object.defineProperty(globalThis, 'localStorage', {
      configurable: true,
      value: {
        getItem: (k: string) => mem.get(k) ?? null,
        setItem: (k: string, v: string) => void mem.set(k, String(v)),
        removeItem: (k: string) => void mem.delete(k),
        clear: () => mem.clear(),
      },
    });
    try {
      expect(storedSkin()).toBe('classic');
      applySkin('minimalist');
      expect(document.documentElement.dataset.skin).toBe('minimalist');
      expect(storedSkin()).toBe('minimalist');

      backend();
      const baseImpl = call.getMockImplementation()!;
      call.mockImplementation(async (cmd: string, args?: unknown) => {
        if (cmd === 'get_settings') {
          return { ...(await baseImpl(cmd, args)), skin: 'modern' };
        }
        return baseImpl(cmd, args);
      });

      await act(() => void render(<App />, root));
      await flush(6);
      expect(document.documentElement.dataset.skin).toBe('modern');
      expect(storedSkin()).toBe('modern');

      await click(trigger());
      await click(button(/^Minimalist$/, menu()!.querySelector('.studio-skin')!));
      expect(call).toHaveBeenCalledWith('update_settings', { skin: 'minimalist' });
      expect(document.documentElement.dataset.skin).toBe('minimalist');
      expect(storedSkin()).toBe('minimalist');
    } finally {
      if (origStorage) Object.defineProperty(globalThis, 'localStorage', origStorage);
      else delete (globalThis as { localStorage?: Storage }).localStorage;
    }
  });
});
