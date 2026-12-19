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
    shortName: 'Qwen4',
    familyLabel: 'Qwen4',
    sizeGb: 5.4,
    minRamGb: 16,
    supportsVision: true,
    recommendedForHost: true,
    shortOfRam: false,
    fitLabel: 'Comfortable fit',
    installed: true,
    localPath: '/models/qwen-3.5-9b',
  },
  {
    id: 'inkling-8b',
    displayName: 'Inkling 8B',
    repoId: 'didactum/inkling-8b',
    family: 'inkling',
    shortName: 'Inkling',
    familyLabel: 'Inkling',
    sizeGb: 4.8,
    minRamGb: 16,
    supportsVision: false,
    recommendedForHost: false,
    shortOfRam: false,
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
          status={status}
          engines={agyEngines()}
          progress={null}
          onStatus={onStatus}
          onEngines={onEngines}
          onClearProgress={() => {}}
          onClose={() => {}}
        />,
        root,
      );
    });
    await flush();

    // Header reflects the true active tutor (agy), not oMLX.
    const subtitle = root.querySelector('.drawer-head p')?.textContent ?? '';
    expect(subtitle).toBe('Gemini 4 Neon · via Antigravity');

    // Loaded oMLX model must NOT say "In use" while agy is answering.
    const picker = root.querySelector('.model-picker')!;
    const select = picker.querySelector<HTMLSelectElement>('select')!;
    expect(select.querySelectorAll('option').length).toBe(2);
    expect(select.value).toBe('qwen-3.5-9b');
    expect(picker.textContent).not.toContain('In use');
    expect(select.querySelector('optgroup')?.getAttribute('label')).toBe('Ready');

    const useButton = picker.querySelector<HTMLButtonElement>('button');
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
          status={status}
          engines={claudeEngines()}
          progress={null}
          onStatus={() => {}}
          onEngines={onEngines}
          onClearProgress={() => {}}
          onClose={() => {}}
        />,
        root,
      );
    });
    await flush();

    expect(root.querySelector('.drawer-head p')?.textContent).toBe('Claude Sonnet · via Claude');
    const picker = root.querySelector('.model-picker')!;
    expect(picker.textContent).not.toContain('In use');
    expect(picker.querySelector('optgroup')?.getAttribute('label')).toBe('Ready');
    const useButton = picker.querySelector<HTMLButtonElement>('button');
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
          status={status}
          engines={localEngines()}
          progress={null}
          onStatus={() => {}}
          onEngines={() => {}}
          onClearProgress={() => {}}
          onClose={() => {}}
        />,
        root,
      );
    });
    await flush();

    expect(root.querySelector('.drawer-head p')?.textContent).toBe('Qwen 3.5 · On-device');

    const picker = root.querySelector('.model-picker')!;
    const select = picker.querySelector<HTMLSelectElement>('select')!;
    expect(select.value).toBe('qwen-3.5-9b');
    expect(picker.querySelector('.model-picker-status')?.textContent).toContain('In use');
    expect(picker.querySelector('button')).toBeNull();
  });

  it('omits verbose external-oMLX and internal developer explainers from the main view', async () => {
    const status = externalStatus();
    mockBackend({ status });

    await act(() => {
      render(
        <OmlxSetupModal
          status={status}
          engines={localEngines()}
          progress={null}
          onStatus={() => {}}
          onEngines={() => {}}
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

    // Duplicate Appearance section was consolidated into StudioMenu; learner-friendly sections remain.
    expect(mainText).not.toContain('Appearance');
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
          status={status}
          engines={localEngines()}
          progress={null}
          onStatus={() => {}}
          onEngines={() => {}}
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
          status={status}
          engines={localEngines()}
          progress={null}
          onStatus={() => {}}
          onEngines={() => {}}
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

    expect(details.textContent).toMatch(/another install method/i);
    expect(details.textContent).toMatch(/detect again/i);
  });

  it('always shows downloadable benchmarked catalog models even when managedExternally is true, and downloads + auto-switches', async () => {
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
        recommendedForHost: false,
        shortOfRam: false,
        fitLabel: 'Loaded & ready on oMLX',
        installed: true,
        localPath: null,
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
        recommendedForHost: true,
        shortOfRam: false,
        fitLabel: 'Recommended for your Mac',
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
        installed: false,
        localPath: null,
      },
    ];
    const status = externalStatus({
      activeModel: 'Inkling-2-Mini-oQ4e-mtp',
      loadedModels: ['Inkling-2-Mini-oQ4e-mtp'],
    });
    mockBackend({ status, models: mixedCatalog });
    const baseImpl = call.getMockImplementation()!;
    call.mockImplementation(async (cmd: string, args?: Record<string, unknown>) => {
      if (cmd === 'omlx_download_model') {
        return { ...mixedCatalog[1]!, installed: true };
      }
      return baseImpl(cmd, args);
    });
    const onEngines = vi.fn();

    await act(() => {
      render(
        <OmlxSetupModal
          status={status}
          engines={agyEngines()}
          progress={null}
          onStatus={() => {}}
          onEngines={onEngines}
          onClearProgress={() => {}}
          onClose={() => {}}
        />,
        root,
      );
    });
    await flush();

    // Installed model appears first, AND downloadable benchmarked models are in the compact picker even when managedExternally.
    const picker = root.querySelector('.model-picker')!;
    const select = picker.querySelector<HTMLSelectElement>('select')!;
    const options = [...select.querySelectorAll('option')];
    // The same families, sizes and memory warning the Studio menu shows.
    expect([...select.querySelectorAll('optgroup')].map((g) => g.label)).toEqual(['Ready', 'Gemma 4', 'Qwen', 'Qwen4']);
    expect(options.map((o) => o.textContent)).toEqual([
      'Inkling 2 Mini · Balanced (4-bit)',
      'Gemma 4 12B · Compact (4-bit) · 6.8 GB',
      'Qwen 3.5 9B · Compact (4-bit) · 6 GB',
      'Qwen4 35B-A3B · High-Capacity VLM (4-bit) · 35.2 GB · Needs 48 GB RAM',
    ]);
    const text = mainViewTextExcludingDetails(root);
    expect(text).toContain('Gemma 4 12B · Compact (4-bit)');
    expect(text).toContain('Qwen 3.5 9B · Compact (4-bit)');
    expect(text).toContain('Qwen4 35B-A3B · High-Capacity VLM (4-bit)');
    expect(text).not.toMatch(/\bDownload\b/);
    // Since a model is already installed, downloadable options stay calm (no Recommended tag).
    expect(options.find((o) => o.value === 'gemma-4-12B-it-MLX-4bit')?.textContent).not.toContain('Recommended');

    // Selecting an uninstalled model implicitly downloads it AND automatically activates it + switches provider to omlx.
    await act(() => {
      select.value = 'gemma-4-12B-it-MLX-4bit';
      select.dispatchEvent(new Event('change', { bubbles: true }));
    });
    await flush(6);

    expect(call).toHaveBeenCalledWith('omlx_download_model', {
      repoId: 'lmstudio-community/gemma-4-12B-it-MLX-4bit',
    });
    expect(call).toHaveBeenCalledWith('omlx_set_active_model', { modelId: 'gemma-4-12B-it-MLX-4bit' });
    expect(call).toHaveBeenCalledWith('set_inference_selection', { provider: 'omlx' });
    expect(onEngines).toHaveBeenCalledWith(expect.objectContaining({ provider: 'omlx' }));
  });

  it('cancelling an in-flight start does not flash a cancelled error or clear busy prematurely', async () => {
    const stoppedStatus = baseStatus({ running: false, activeModel: null, loadedModels: [] });
    let rejectStart!: (reason: Error) => void;
    let resolveStop!: (status: OmlxStatus) => void;

    call.mockImplementation(async (cmd: string) => {
      if (cmd === 'omlx_status') return stoppedStatus;
      if (cmd === 'omlx_models') return catalog;
      if (cmd === 'get_settings') return settingsReply;
      if (cmd === 'app_update_status') return appUpdate;
      if (cmd === 'omlx_start') {
        return new Promise<OmlxStatus>((_, reject) => {
          rejectStart = reject;
        });
      }
      if (cmd === 'omlx_stop') {
        return new Promise<OmlxStatus>((resolve) => {
          resolveStop = resolve;
        });
      }
      return {};
    });

    await act(() => {
      render(
        <OmlxSetupModal
          status={stoppedStatus}
          engines={localEngines()}
          progress={null}
          onStatus={() => {}}
          onEngines={() => {}}
          onClearProgress={() => {}}
          onClose={() => {}}
        />,
        root,
      );
    });
    await flush();

    const engineBtn = () => root.querySelector<HTMLButtonElement>('.engine button')!;
    expect(engineBtn().textContent?.trim()).toBe('Start Engine');

    // Start engine -> button turns into Cancel start.
    await act(() => void engineBtn().click());
    await flush(2);
    expect(engineBtn().textContent?.trim()).toBe('Cancel start');

    // Click Cancel start -> omlx_start rejects while omlx_stop is still pending.
    await act(() => void engineBtn().click());
    await flush(2);
    await act(async () => {
      rejectStart(new Error('oMLX start was cancelled'));
    });
    await flush(4);

    // No red error alert flashed, and busy has NOT cleared while omlx_stop is still pending.
    expect(root.querySelector('[role="alert"]')).toBeNull();
    expect(engineBtn().disabled).toBe(true);

    // Once omlx_stop finishes, busy clears cleanly with no error alert.
    await act(async () => {
      resolveStop(stoppedStatus);
    });
    await flush(4);
    expect(root.querySelector('[role="alert"]')).toBeNull();
    expect(engineBtn().disabled).toBe(false);
  });

  it('implicitly stages an available app update when clicking Check in Settings', async () => {
    const status = baseStatus();
    mockBackend({ status });
    const baseImpl = call.getMockImplementation()!;
    call.mockImplementation(async (cmd: string, args?: Record<string, unknown>) => {
      if (cmd === 'app_update_check') {
        return { state: 'available', currentVersion: '0.4.3', latestVersion: '0.4.4' };
      }
      if (cmd === 'app_update_stage') {
        return { state: 'ready', currentVersion: '0.4.3', latestVersion: '0.4.4', mode: 'hot', liveReady: true };
      }
      return baseImpl(cmd, args);
    });

    await act(() => {
      render(
        <OmlxSetupModal
          status={status}
          engines={localEngines()}
          progress={null}
          onStatus={() => {}}
          onEngines={() => {}}
          onClearProgress={() => {}}
          onClose={() => {}}
        />,
        root,
      );
    });
    await flush();

    const checkBtn = [...root.querySelectorAll<HTMLButtonElement>('button')].find(
      (b) => b.textContent?.trim() === 'Check',
    )!;
    expect(checkBtn).toBeTruthy();
    await act(() => void checkBtn.click());
    await flush(6);

    expect(call).toHaveBeenCalledWith('app_update_check');
    expect(call).toHaveBeenCalledWith('app_update_stage');
    expect(mainViewTextExcludingDetails(root)).toContain('Didactum 0.4.4 · Update ready');
  });
});
