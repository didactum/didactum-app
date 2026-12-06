// @vitest-environment jsdom
// Guards the learner-first Settings drawer: truthful "In use" vs "Ready" + "Use" switching
// across CLI and local providers, accurate active-tutor header subtitle, removal of internal
// oMLX developer explainers from the main view, and Advanced disclosure containment.
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { OmlxSetupModal } from '../src/components/OmlxSetupModal';
import { setLocale } from '../src/i18n';
import { detectUnified, type Engines } from '../src/lib/engines';
import type { AppUpdateStatus, ModelCatalogItem, OmlxStatus, Settings } from '../src/types';

const call = vi.hoisted(() => vi.fn());
vi.mock('../src/api', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../src/api')>()),
  call,
}));

const baseStatus = (overrides: Partial<OmlxStatus> = {}): OmlxStatus => ({
  installed: true,
  installSource: 'didactum',
  binaryPath: '/opt/didactum/omlx',
  omlxVersion: '0.8.5',
  running: true,
  loading: false,
  offlineMode: false,
  baseUrl: 'http://127.0.0.1:8000',
  activeModel: 'qwen-3.5-9b',
  loadedModels: ['qwen-3.5-9b'],
  hardware: {
    arch: 'arm64',
    isAppleSilicon: true,
    macosVersion: '15.2',
    totalRamGb: 32,
    recommendedRamBudgetGb: 20,
    freeDiskGb: 120,
    tier: 'pro',
  },
  lastError: null,
  ...overrides,
});

const externalStatus = (overrides: Partial<OmlxStatus> = {}): OmlxStatus =>
  baseStatus({
    installSource: 'environment',
    binaryPath: null,
    ...overrides,
  });

const catalog: ModelCatalogItem[] = [
  {
    id: 'qwen-3.5-9b',
    displayName: 'Qwen 3.5',
    repoId: 'mlx-community/Qwen3.5-9B-4bit',
    family: 'qwen4',
    sizeGb: 5.4,
    minRamGb: 16,
    supportsVision: true,
    recommendedForHost: true,
    fitLabel: 'Comfortable fit',
    installed: true,
    localPath: '/models/qwen-3.5-9b',
  },
  {
    id: 'inkling-8b',
    displayName: 'Inkling 8B',
    repoId: 'didactum/inkling-8b',
    family: 'inkling',
    sizeGb: 4.8,
    minRamGb: 16,
    supportsVision: false,
    recommendedForHost: false,
    fitLabel: 'Fast fit',
    installed: true,
    localPath: '/models/inkling-8b',
  },
];

const agyEngines = (overrides: Partial<Engines> = {}): Engines => ({
  provider: 'agy',
  offlineMode: false,
  agy: {
    installed: true,
    models: [{ id: 'gemini-4-neon', label: 'Gemini 4 Neon', efforts: ['medium', 'high'], variants: {} }],
    efforts: ['medium', 'high'],
    model: 'gemini-4-neon',
    effort: 'high',
    error: null,
  },
  claude: null,
  ...overrides,
});

const claudeEngines = (overrides: Partial<Engines> = {}): Engines => ({
  provider: 'claude',
  offlineMode: false,
  agy: null,
  claude: {
    installed: true,
    models: [{ id: 'sonnet', label: 'Claude Sonnet', efforts: ['medium', 'high'], variants: {} }],
    efforts: ['medium', 'high'],
    model: 'sonnet',
    effort: 'medium',
    error: null,
  },
  ...overrides,
});

const localEngines = (): Engines => ({
  provider: 'omlx',
  offlineMode: false,
  agy: {
    installed: true,
    models: [{ id: 'gemini-4-neon', label: 'Gemini 4 Neon', efforts: ['medium', 'high'], variants: {} }],
    efforts: ['medium', 'high'],
    model: 'gemini-4-neon',
    effort: 'high',
    error: null,
  },
  claude: null,
});

const appUpdate: AppUpdateStatus = {
  state: 'up_to_date',
  currentVersion: '0.4.1',
};

const settingsReply: Settings = {
  theme: 'dark',
  offlineMode: false,
  activeModel: 'qwen-3.5-9b',
  onboardingCompleted: true,
  updateUrl: '',
  telemetryEnabled: true,
};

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
});

afterEach(() => {
  render(null, root);
  root.remove();
});

const flush = async (times = 4) => {
  for (let i = 0; i < times; i++) await act(async () => {});
};

function mockBackend(opts: { status?: OmlxStatus; models?: ModelCatalogItem[] } = {}) {
  let currentStatus = opts.status ?? baseStatus();
  const models = opts.models ?? catalog;
  call.mockImplementation(async (cmd: string, args?: Record<string, unknown>) => {
    if (cmd === 'omlx_status') return currentStatus;
    if (cmd === 'omlx_models') return models;
    if (cmd === 'get_settings') return settingsReply;
    if (cmd === 'app_update_status') return appUpdate;
    if (cmd === 'omlx_set_active_model') {
      const modelId = String(args?.modelId ?? '');
      currentStatus = { ...currentStatus, activeModel: modelId, loadedModels: [modelId] };
      return currentStatus;
    }
    if (cmd === 'set_inference_selection') {
      return {
        provider: args?.provider ?? 'omlx',
        offlineMode: false,
        agy: {
          installed: true,
          binaryPath: '/opt/homebrew/bin/agy',
          models: [{ id: 'gemini-4-neon', label: 'Gemini 4 Neon', efforts: ['medium', 'high'] }],
          defaultModel: 'gemini-4-neon',
          efforts: ['medium', 'high'],
          error: null,
        },
        claude: {
          installed: true,
          binaryPath: '/usr/local/bin/claude',
          version: '2.1.0',
          models: [{ id: 'sonnet', label: 'Claude Sonnet', efforts: ['medium', 'high'] }],
          defaultModel: 'sonnet',
          efforts: ['medium', 'high'],
          error: null,
        },
        agyModel: 'gemini-4-neon',
        agyEffort: 'high',
        claudeModel: 'sonnet',
        claudeEffort: 'medium',
      };
    }
    return {};
  });
}

function mainViewTextExcludingDetails(container: HTMLElement): string {
  const clone = container.cloneNode(true) as HTMLElement;
  clone.querySelectorAll('details').forEach((el) => el.remove());
  return clone.textContent ?? '';
}

describe('OmlxSetupModal — truthful active tutor & learner-first simplification', () => {
  it('never labels an oMLX model "In use" while agy is active, shows Ready + Use, and switches provider on click', async () => {
    const status = externalStatus();
    mockBackend({ status });
    const onStatus = vi.fn();
    const onEngines = vi.fn();

    await act(() => {
      render(
        <OmlxSetupModal
          firstRun={false}
          status={status}
          engines={agyEngines()}
          progress={null}
          theme="dark"
          onStatus={onStatus}
          onEngines={onEngines}
          onTheme={() => {}}
          onClearProgress={() => {}}
          onClose={() => {}}
        />,
        root,
      );
    });
    await flush();

    // Header reflects the true active tutor (agy), not oMLX.
    const subtitle = root.querySelector('.drawer-head p')?.textContent ?? '';
    expect(subtitle).toBe('Gemini 4 Neon · via agy');

    // Loaded oMLX model must NOT say "In use" while agy is answering.
    const cards = [...root.querySelectorAll('.models li')];
    expect(cards.length).toBe(2);
    const loadedCard = cards[0]!;
    expect(loadedCard.classList.contains('active')).toBe(false);
    expect(loadedCard.textContent).not.toContain('In use');
    expect(loadedCard.textContent).toContain('Ready');

    const useButton = loadedCard.querySelector<HTMLButtonElement>('.model-actions button');
    expect(useButton?.textContent?.trim()).toBe('Use');

    // Clicking "Use" sets the local model AND switches Didactum's active provider to omlx.
    await act(() => void useButton!.click());
    await flush();

    expect(call).toHaveBeenCalledWith('omlx_set_active_model', { modelId: 'qwen-3.5-9b' });
    expect(call).toHaveBeenCalledWith('set_inference_selection', { provider: 'omlx' });
    expect(onEngines).toHaveBeenCalledWith(expect.objectContaining({ provider: 'omlx' }));
  });

  it('never labels an oMLX model "In use" while Claude is active either', async () => {
    const status = baseStatus();
    mockBackend({ status });
    const onEngines = vi.fn();

    await act(() => {
      render(
        <OmlxSetupModal
          firstRun={false}
          status={status}
          engines={claudeEngines()}
          progress={null}
          theme="dark"
          onStatus={() => {}}
          onEngines={onEngines}
          onTheme={() => {}}
          onClearProgress={() => {}}
          onClose={() => {}}
        />,
        root,
      );
    });
    await flush();

    expect(root.querySelector('.drawer-head p')?.textContent).toBe('Claude Sonnet · via Claude');
    const loadedCard = root.querySelector('.models li')!;
    expect(loadedCard.textContent).not.toContain('In use');
    expect(loadedCard.textContent).toContain('Ready');
    const useButton = loadedCard.querySelector<HTMLButtonElement>('.model-actions button');
    expect(useButton?.textContent?.trim()).toBe('Use');

    await act(() => void useButton!.click());
    await flush();
    expect(call).toHaveBeenCalledWith('set_inference_selection', { provider: 'omlx' });
    expect(onEngines).toHaveBeenCalledWith(expect.objectContaining({ provider: 'omlx' }));
  });

  it('displays "In use" and On-device subtitle when local oMLX is the active provider', async () => {
    const status = baseStatus();
    mockBackend({ status });

    await act(() => {
      render(
        <OmlxSetupModal
          firstRun={false}
          status={status}
          engines={localEngines()}
          progress={null}
          theme="dark"
          onStatus={() => {}}
          onEngines={() => {}}
          onTheme={() => {}}
          onClearProgress={() => {}}
          onClose={() => {}}
        />,
        root,
      );
    });
    await flush();

    expect(root.querySelector('.drawer-head p')?.textContent).toBe('Qwen 3.5 · On-device');

    const cards = [...root.querySelectorAll('.models li')];
    expect(cards[0]!.classList.contains('active')).toBe(true);
    expect(cards[0]!.querySelector('.model-actions')?.textContent).toContain('In use');
    expect(cards[1]!.classList.contains('active')).toBe(false);
    expect(cards[1]!.querySelector('.model-actions button')?.textContent?.trim()).toBe('Use');
  });

  it('omits verbose external-oMLX and internal developer explainers from the main view', async () => {
    const status = externalStatus();
    mockBackend({ status });

    await act(() => {
      render(
        <OmlxSetupModal
          firstRun={false}
          status={status}
          engines={localEngines()}
          progress={null}
          theme="dark"
          onStatus={() => {}}
          onEngines={() => {}}
          onTheme={() => {}}
          onClearProgress={() => {}}
          onClose={() => {}}
        />,
        root,
      );
    });
    await flush();

    const mainText = mainViewTextExcludingDetails(root);
    expect(mainText).not.toMatch(/existing omlx/i);
    expect(mainText).not.toMatch(/managed by this mac/i);
    expect(mainText).not.toMatch(/managed outside didactum/i);
    expect(mainText).not.toMatch(/without reinstalling omlx/i);
    expect(mainText).not.toMatch(/HF_HUB_OFFLINE/);
    expect(mainText).not.toMatch(/USB stick/i);
    expect(mainText).not.toMatch(/Endpoint:/i);

    // Compact learner-friendly sections are present.
    expect(mainText).toContain('Appearance');
    expect(mainText).toContain('On-Device AI');
    expect(mainText).toContain('Privacy');
    expect(mainText).toContain('Stay completely offline');
    expect(mainText).toContain('Crash reports');
    expect(mainText).toContain('Help fix app bugs');
    expect(mainText).toContain('Didactum 0.4.1 · Up to date');
  });

  it('keeps hardware stats, local model import, and custom update source collapsed inside Advanced by default', async () => {
    const status = baseStatus();
    mockBackend({ status });

    await act(() => {
      render(
        <OmlxSetupModal
          firstRun={false}
          status={status}
          engines={localEngines()}
          progress={null}
          theme="dark"
          onStatus={() => {}}
          onEngines={() => {}}
          onTheme={() => {}}
          onClearProgress={() => {}}
          onClose={() => {}}
        />,
        root,
      );
    });
    await flush();

    const details = root.querySelector<HTMLDetailsElement>('details.disclosure');
    expect(details).toBeTruthy();
    expect(details!.open).toBe(false);
    expect(details!.querySelector('summary')?.textContent?.trim()).toBe('Advanced');

    // Hardware telemetry, local model folder import, and custom update URL live INSIDE <details>, not outside.
    const hardware = root.querySelector('dl.hardware');
    expect(hardware).toBeTruthy();
    expect(details!.contains(hardware)).toBe(true);

    const importInput = root.querySelector('input[placeholder="/Volumes/Drive/model-folder"]');
    expect(importInput).toBeTruthy();
    expect(details!.contains(importInput)).toBe(true);

    const updateSourceInput = root.querySelector('input[placeholder*="/Volumes/Dist/didactum"]');
    expect(updateSourceInput).toBeTruthy();
    expect(details!.contains(updateSourceInput)).toBe(true);

    // Main view outside <details> has zero raw path/URL inputs and zero hardware telemetry wall.
    const outsideInputs = [...root.querySelectorAll('input:not([type="checkbox"])')].filter((el) => !details!.contains(el));
    expect(outsideInputs).toEqual([]);
  });

  it('puts Install via uv and Detect again inside Advanced when oMLX is not installed', async () => {
    const status = baseStatus({
      installed: false,
      installSource: null,
      binaryPath: null,
      running: false,
      activeModel: null,
      loadedModels: [],
    });
    mockBackend({ status, models: [] });

    await act(() => {
      render(
        <OmlxSetupModal
          firstRun={false}
          status={status}
          engines={localEngines()}
          progress={null}
          theme="dark"
          onStatus={() => {}}
          onEngines={() => {}}
          onTheme={() => {}}
          onClearProgress={() => {}}
          onClose={() => {}}
        />,
        root,
      );
    });
    await flush();

    const details = root.querySelector<HTMLDetailsElement>('details.disclosure')!;
    expect(details.open).toBe(false);

    const mainText = mainViewTextExcludingDetails(root);
    expect(mainText).toContain('Install on-device AI');
    expect(mainText).not.toMatch(/uv/i);
    expect(mainText).not.toMatch(/detect again/i);

    expect(details.textContent).toMatch(/uv/i);
    expect(details.textContent).toMatch(/detect again/i);
  });
});
