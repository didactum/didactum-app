// @vitest-environment jsdom
// Guards the Settings drawer: four tabs, a pick that takes effect at once whichever
// tutor was answering, and every technical control inside Advanced.
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { LocalEngineSetupModal } from '../src/components/LocalEngineSetupModal';
import { Toasts } from '../src/components/ui';
import { setLocale } from '../src/i18n';
import { detectUnified, type Engines } from '../src/lib/engines';
import type { AppUpdateStatus, ModelCatalogItem, LocalEngineStatus, Settings } from '../src/types';
import { PLUMBING, tutorModels } from './tutorModels';

const call = vi.hoisted(() => vi.fn());
vi.mock('../src/api', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../src/api')>()),
  call,
}));

const baseStatus = (overrides: Partial<LocalEngineStatus> = {}): LocalEngineStatus => ({
  installed: true,
  installSource: 'didactum',
  binaryPath: '/opt/didactum/dade-server',
  localEngineVersion: '0.8.5',
  running: true,
  loading: false,
  offlineMode: false,
  baseUrl: 'http://127.0.0.1:8000',
  activeModel: 'Qwen3.5-9B-MLX-4bit',
  loadedModels: ['Qwen3.5-9B-MLX-4bit'],
  hardware: {
    arch: 'arm64',
    isAppleSilicon: true,
    macosVersion: '15.2',
    totalRamGb: 24,
    recommendedRamBudgetGb: 20,
    freeDiskGb: 120,
    tier: 'pro',
  },
  lastError: null,
  ...overrides,
});

const externalStatus = (overrides: Partial<LocalEngineStatus> = {}): LocalEngineStatus =>
  baseStatus({
    installSource: 'environment',
    binaryPath: null,
    ...overrides,
  });

const catalog = tutorModels();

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
  provider: 'local_engine',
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
  activeModel: 'Qwen3.5-9B-MLX-4bit',
  onboardingCompleted: true,
  updateUrl: '',
  telemetryEnabled: true,
};

let root: HTMLDivElement;
let toasts: HTMLDivElement;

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
  toasts = document.createElement('div');
  document.body.append(root, toasts);
  call.mockReset();
});

afterEach(() => {
  render(null, root);
  render(null, toasts);
  root.remove();
  toasts.remove();
});

const flush = async (times = 4) => {
  for (let i = 0; i < times; i++) await act(async () => {});
};

function mockBackend(opts: { status?: LocalEngineStatus; models?: ModelCatalogItem[] } = {}) {
  let currentStatus = opts.status ?? baseStatus();
  const models = opts.models ?? catalog;
  call.mockImplementation(async (cmd: string, args?: Record<string, unknown>) => {
    if (cmd === 'local_engine_status') return currentStatus;
    if (cmd === 'local_engine_models') return models;
    if (cmd === 'get_settings') return settingsReply;
    if (cmd === 'app_update_status') return appUpdate;
    if (cmd === 'local_engine_download_model') return { ...models.find((m) => m.repoId === args?.repoId), installed: true };
    if (cmd === 'local_engine_set_active_model') {
      const modelId = String(args?.modelId ?? '');
      currentStatus = { ...currentStatus, activeModel: modelId, loadedModels: [modelId] };
      return currentStatus;
    }
    if (cmd === 'set_inference_selection') {
      return {
        provider: args?.provider ?? 'local_engine',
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

const mount = async (over: Partial<Parameters<typeof LocalEngineSetupModal>[0]> = {}) => {
  await act(() => {
    render(
      <LocalEngineSetupModal
        status={baseStatus()}
        engines={localEngines()}
        progress={null}
        theme="dark"
        skin="classic"
        onTheme={() => {}}
        onSkin={() => {}}
        onStatus={() => {}}
        onEngines={() => {}}
        onClearProgress={() => {}}
        onClose={() => {}}
        {...over}
      />,
      root,
    );
  });
  await flush();
};
const custom = {
  url: 'http://192.0.2.7:1234', model: 'm', keySet: true, reachable: true, models: ['m'], discovered: [],
};
const models = () => root.querySelector<HTMLElement>('.model-picker')!;
const row = (id: string) => models().querySelector<HTMLButtonElement>(`[data-model="${id}"]`)!;
const tier = (name: string) => root.querySelector<HTMLButtonElement>(`[data-tier="${name}"]`)!;

const tab = async (name: string) => {
  await act(() => void [...root.querySelectorAll<HTMLButtonElement>('[role="tab"]')].find((b) => b.textContent === name)!.click());
  await flush(2);
};

describe('Settings', () => {
  it('keeps every technical control in Advanced, and arrow keys move between the tabs', async () => {
    // The noisiest Mac there is: a server someone else runs, a custom one, and a beta channel.
    mockBackend({ status: externalStatus() });
    await mount({ status: externalStatus(), engines: { ...localEngines(), custom } });
    const tabs = () => [...root.querySelectorAll<HTMLButtonElement>('[role="tab"]')];
    const key = async (name: string) => {
      await act(() => void document.activeElement!.dispatchEvent(new KeyboardEvent('keydown', { key: name, bubbles: true })));
      await flush(2);
    };
    expect(tabs().map((b) => b.textContent)).toEqual(['Models', 'General', 'Appearance', 'Advanced']);
    tabs()[0]!.focus();

    for (const part of ['Choose', 'Offline Mode', 'Theme']) {
      if (part !== 'Choose') expect(root.textContent).toContain(part);
      expect(mainViewTextExcludingDetails(root)).not.toMatch(PLUMBING);
      expect([...root.querySelectorAll('.tab-panel input:not([type="checkbox"])')]).toEqual([]);
      await key('ArrowRight');
    }
    expect(document.activeElement).toBe(tabs()[3]);
    for (const part of ['Other Local / LAN Server', 'API key', 'Refresh', 'Endpoint: http://127.0.0.1:8000', 'Nightly', 'Update source', 'Copy MCP config']) {
      expect(root.querySelector('[role="tabpanel"]')!.textContent).toContain(part);
    }
    await key('ArrowRight');
    expect(tabs()[0]!.getAttribute('aria-selected')).toBe('true');
  });

  it('lists the five families with what is downloaded and how it fits', async () => {
    mockBackend();
    await mount();
    expect([...models().querySelectorAll('h4')].map((h) => h.textContent)).toEqual(['Gemma', 'Inkling', 'Mistral', 'Qwen', 'Muse Glimmer']);
    expect(row('Qwen3.5-9B-MLX-4bit').textContent).toBe('Qwen 3.5 · 9BDownloaded · Great fit');
    expect(row('gemma-4-26b-a4b-it-4bit').textContent).toBe('Gemma 4 · 26BNot downloaded · 15.4 GB · Tight on 24 GB');
    expect(row('Qwen4-35B-A3B-oQ4e-mtp').textContent).toBe('Qwen 4 · 35BNot downloaded · 35.2 GB · Needs 48 GB');
    expect(row('Qwen4-35B-A3B-oQ4e-mtp').disabled).toBe(true);
    expect(models().textContent).not.toMatch(PLUMBING);
  });

  it('hides a model an older app marks unsupported, and still lists one only its server knows', async () => {
    const status = externalStatus({ activeModel: 'someone/House-Model', loadedModels: ['someone/House-Model'], servedModelName: 'House-Model' });
    mockBackend({ status, models: catalog.map((m) => (m.familyLabel === 'Inkling' ? { ...m, unsupported: true } : m)) });
    await mount({ status });
    expect([...models().querySelectorAll('h4')].map((h) => h.textContent)).toEqual(['Gemma', 'Mistral', 'Qwen', 'Muse Glimmer', 'On this Mac']);
    expect(row('someone/House-Model').getAttribute('aria-pressed')).toBe('true');
  });

  it.each([
    ['agy', agyEngines, 'Gemini 4 Neon · via Antigravity'],
    ['Claude', claudeEngines, 'Claude Sonnet · via Claude'],
  ])('while %s answers, no local model claims to; switching to Local is one tap', async (_, engines, subtitle) => {
    mockBackend();
    const onEngines = vi.fn();
    await mount({ engines: engines(), onEngines });
    expect(root.querySelector('.drawer-head p')?.textContent).toBe(subtitle);
    expect(root.querySelector('.tier-picker, .model-picker')).toBeNull();

    await act(() => void [...root.querySelectorAll('button')].find((b) => b.textContent === 'Local')!.click());
    await flush();
    expect(call).toHaveBeenCalledWith('set_inference_selection', { provider: 'local_engine' });
    expect(onEngines).toHaveBeenCalledWith(expect.objectContaining({ provider: 'local_engine' }));
  });

  it('offline, hides the cloud switch and a tier takes over from the cloud tutor', async () => {
    const status = baseStatus({ offlineMode: true });
    mockBackend({ status });
    const onEngines = vi.fn();
    await mount({ status, engines: agyEngines(), onEngines });
    expect(root.querySelector('.studio-providers')).toBeNull();
    await act(() => void tier('smart').click());
    await flush(6);
    expect(call).toHaveBeenCalledWith('local_engine_download_model', { repoId: 'mlx-community/gemma-3-12b-it-4bit' });
    expect(call).toHaveBeenCalledWith('set_inference_selection', { provider: 'local_engine' });
    expect(onEngines).toHaveBeenCalledWith(expect.objectContaining({ provider: 'local_engine' }));
  });

  it('picking a model puts it to work, with no second button', async () => {
    mockBackend();
    const onStatus = vi.fn();
    await mount({ onStatus });
    expect(root.querySelector('.drawer-head p')?.textContent).toBe('Qwen 3.5 · 9B · On-device');
    expect(tier('balanced').getAttribute('aria-pressed')).toBe('true');
    await act(() => void row('Mistral-7B-Instruct-v0.3-4bit').click());
    await flush(6);
    expect(call).toHaveBeenCalledWith('local_engine_download_model', { repoId: 'mlx-community/Mistral-7B-Instruct-v0.3-4bit' });
    expect(call).toHaveBeenCalledWith('local_engine_set_active_model', { modelId: 'Mistral-7B-Instruct-v0.3-4bit' });
    expect(onStatus).toHaveBeenLastCalledWith(expect.objectContaining({ activeModel: 'Mistral-7B-Instruct-v0.3-4bit' }));
  });

  it('cancelling an in-flight start does not flash a cancelled error or clear busy prematurely', async () => {
    const stoppedStatus = baseStatus({ running: false, activeModel: null, loadedModels: [] });
    let rejectStart!: (reason: Error) => void;
    let resolveStop!: (status: LocalEngineStatus) => void;

    call.mockImplementation(async (cmd: string) => {
      if (cmd === 'local_engine_status') return stoppedStatus;
      if (cmd === 'local_engine_models') return catalog;
      if (cmd === 'get_settings') return settingsReply;
      if (cmd === 'app_update_status') return appUpdate;
      if (cmd === 'local_engine_start') {
        return new Promise<LocalEngineStatus>((_, reject) => {
          rejectStart = reject;
        });
      }
      if (cmd === 'local_engine_stop') {
        return new Promise<LocalEngineStatus>((resolve) => {
          resolveStop = resolve;
        });
      }
      return {};
    });

    await mount({ status: stoppedStatus });

    await tab('Advanced');
    const engineBtn = () => root.querySelector<HTMLButtonElement>('.engine button:last-child')!;
    expect(engineBtn().textContent?.trim()).toBe('Start Engine');

    // Start engine -> button turns into Cancel start.
    await act(() => void engineBtn().click());
    await flush(2);
    expect(engineBtn().textContent?.trim()).toBe('Cancel start');

    // Click Cancel start -> local_engine_start rejects while local_engine_stop is still pending.
    await act(() => void engineBtn().click());
    await flush(2);
    await act(async () => {
      rejectStart(new Error('the local engine start was cancelled'));
    });
    await flush(4);

    // No red error alert flashed, and busy has NOT cleared while local_engine_stop is still pending.
    expect(root.querySelector('[role="alert"]')).toBeNull();
    expect(engineBtn().disabled).toBe(true);

    // Once local_engine_stop finishes, busy clears cleanly with no error alert.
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

    await mount({ status: status });

    await tab('General');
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

  it('cancels an active download without showing a red error alert', async () => {
    let rejectDownload!: (reason: Error) => void;
    const onClearProgress = vi.fn();
    mockBackend();
    const baseImpl = call.getMockImplementation()!;
    call.mockImplementation(async (cmd: string, args?: Record<string, unknown>) => {
      if (cmd === 'local_engine_download_model') {
        return new Promise((_, reject) => {
          rejectDownload = reject;
        });
      }
      if (cmd === 'local_engine_cancel_download') {
        return { cancelled: true };
      }
      return baseImpl(cmd, args);
    });

    await act(() => render(<Toasts />, toasts));
    await mount({ onClearProgress });
    await act(() => void row('Mistral-7B-Instruct-v0.3-4bit').click());
    await flush(2);

    const cancelBtn = root.querySelector<HTMLButtonElement>('[data-action="cancel-download"]');
    expect(cancelBtn).toBeTruthy();
    await act(() => void cancelBtn!.click());
    await flush(2);
    expect(call).toHaveBeenCalledWith('local_engine_cancel_download', { repoId: 'mlx-community/Mistral-7B-Instruct-v0.3-4bit' });

    await act(async () => {
      const err = new Error('Download cancelled');
      (err as Error & { code?: string }).code = 'cancelled';
      rejectDownload(err);
    });
    await flush(4);
    expect(root.querySelector('[role="alert"]')).toBeNull();
    expect(onClearProgress).toHaveBeenCalled();
    expect(toasts.textContent!.split('Download cancelled')).toHaveLength(2);
  });

  it.each([
    ['nothing was left to cancel', async () => ({ cancelled: false }), 'not enough free disk space'],
    ['the cancel was refused', async () => Promise.reject(new Error('the educator holds this')), 'the educator holds this'],
  ])('shows what went wrong when %s', async (_, cancel, first) => {
    let rejectDownload!: (reason: Error) => void;
    mockBackend();
    const baseImpl = call.getMockImplementation()!;
    call.mockImplementation(async (cmd: string, args?: Record<string, unknown>) => {
      if (cmd === 'local_engine_download_model') return new Promise((_, reject) => (rejectDownload = reject));
      if (cmd === 'local_engine_cancel_download') return cancel();
      return baseImpl(cmd, args);
    });
    await act(() => render(<Toasts />, toasts));
    await mount();
    await act(() => void row('Mistral-7B-Instruct-v0.3-4bit').click());
    await flush(2);
    await act(() => void root.querySelector<HTMLButtonElement>('[data-action="cancel-download"]')!.click());
    await flush(2);
    if (first === 'the educator holds this') expect(root.querySelector('[role="alert"]')?.textContent).toContain(first);

    await act(async () => rejectDownload(new Error('not enough free disk space')));
    await flush(4);
    expect(root.querySelector('[role="alert"]')?.textContent).toContain('not enough free disk space');
    expect(toasts.textContent).not.toContain('Download cancelled');
  });

  it('takes back an open remove confirm when the other one opens or the list closes', async () => {
    const local = catalog.map((m) => (m.installed ? { ...m, localPath: `/models/${m.repoId}` } : m));
    mockBackend({ models: local });
    await mount();
    const press = async (action: string) => {
      await act(() => void root.querySelector<HTMLButtonElement>(`[data-action="${action}"]`)!.click());
      await flush(1);
    };
    const open = () => ['confirm-delete-model', 'confirm-delete-all-models'].filter((a) => root.querySelector(`[data-action="${a}"]`));

    await press('delete-model');
    expect(open()).toEqual(['confirm-delete-model']);
    await press('delete-all-models');
    expect(open()).toEqual(['confirm-delete-all-models']);
    await press('delete-model');
    expect(open()).toEqual(['confirm-delete-model']);

    for (const action of ['delete-model', 'delete-all-models']) {
      if (!open().length) await press(action);
      await act(() => void root.querySelector('.model-disclosure')!.dispatchEvent(new Event('toggle')));
      await flush(1);
      expect(open()).toEqual([]);
    }
  });

  it('cancels an in-progress transfer banner when the drawer is reopened', async () => {
    mockBackend();
    const baseImpl = call.getMockImplementation()!;
    call.mockImplementation(async (cmd: string, args?: Record<string, unknown>) =>
      cmd === 'local_engine_cancel_download' ? { cancelled: true } : baseImpl(cmd, args),
    );
    const onClearProgress = vi.fn();
    await mount({
      onClearProgress,
      progress: {
        stage: 'downloading',
        message: 'Downloading org/model',
        percent: 33,
        bytesDone: 330,
        bytesTotal: 1000,
        done: false,
        error: null,
      },
    });
    const cancelBtn = root.querySelector<HTMLButtonElement>('[data-action="cancel-download"]');
    expect(cancelBtn).toBeTruthy();
    await act(() => void cancelBtn!.click());
    await flush(2);
    expect(call).toHaveBeenCalledWith('local_engine_cancel_download', {});
    expect(onClearProgress).toHaveBeenCalled();
  });

  it('cancelling a paused download invokes local_engine_cancel_download with the repo id', async () => {
    let rejectDownload!: (reason: Error) => void;
    const onClearProgress = vi.fn();
    mockBackend();
    const baseImpl = call.getMockImplementation()!;
    call.mockImplementation(async (cmd: string, args?: Record<string, unknown>) => {
      if (cmd === 'local_engine_download_model') {
        return new Promise((_, reject) => {
          rejectDownload = reject;
        });
      }
      if (cmd === 'local_engine_pause_download') return { paused: true };
      if (cmd === 'local_engine_cancel_download') return { cancelled: true };
      return baseImpl(cmd, args);
    });

    await act(() => render(<Toasts />, toasts));
    await mount({
      onClearProgress,
      progress: {
        stage: 'downloading',
        message: 'Downloading',
        percent: 40,
        bytesDone: 400,
        bytesTotal: 1000,
        done: false,
        error: null,
      },
    });
    await act(() => void row('Mistral-7B-Instruct-v0.3-4bit').click());
    await flush(2);

    const pauseBtn = root.querySelector<HTMLButtonElement>('[data-action="pause-download"]');
    expect(pauseBtn).toBeTruthy();
    await act(() => void pauseBtn!.click());
    await flush(2);
    await act(async () => {
      const err = new Error('Download paused');
      (err as Error & { code?: string }).code = 'cancelled';
      rejectDownload(err);
    });
    await flush(8);

    const resumeBtn = root.querySelector<HTMLButtonElement>('[data-action="resume-download"]');
    expect(resumeBtn).toBeTruthy();
    const cancelBtn = root.querySelector<HTMLButtonElement>('[data-action="cancel-download"]');
    expect(cancelBtn).toBeTruthy();
    await act(() => void cancelBtn!.click());
    await flush(4);
    expect(call).toHaveBeenCalledWith('local_engine_cancel_download', { repoId: 'mlx-community/Mistral-7B-Instruct-v0.3-4bit' });
    expect(onClearProgress).toHaveBeenCalled();
    expect(root.querySelector('[data-action="resume-download"]')).toBeNull();
  });

  it('deletes one local model and cleans up all models via 2-step inline confirms', async () => {
    const localModels = catalog.map((m) =>
      m.id === 'Qwen3.5-9B-MLX-4bit'
        ? // Another publisher's copy stands in the catalog card.
          {
            ...m,
            installed: true,
            localPath: '/models/lmstudio-community/Qwen3.5-9B-MLX-4bit',
            localId: 'lmstudio-community/Qwen3.5-9B-MLX-4bit',
          }
        : m.id === 'Qwen3.5-4B-MLX-4bit'
          ? { ...m, installed: true, localPath: '/models/mlx-community/Qwen3.5-4B-MLX-4bit' }
          : m,
    );
    mockBackend({ models: localModels });
    const baseImpl = call.getMockImplementation()!;
    call.mockImplementation(async (cmd: string, args?: Record<string, unknown>) => {
      if (cmd === 'local_engine_delete_model') {
        return { removedCount: 1, reclaimedBytes: 5_980_000_000 };
      }
      if (cmd === 'local_engine_delete_all_models') {
        return { removedCount: 2, reclaimedBytes: 9_040_000_000 };
      }
      return baseImpl(cmd, args);
    });

    await mount();

    // Ensure no nested button-inside-button DOM structure.
    expect(root.querySelector('button button')).toBeNull();

    // Delete single model: click trash -> shows Remove? / Cancel -> click Remove?.
    const delBtn = root.querySelector<HTMLButtonElement>('[data-action="delete-model"][data-delete-model="Qwen3.5-9B-MLX-4bit"]');
    expect(delBtn).toBeTruthy();
    await act(() => void delBtn!.click());
    await flush(2);
    const confirmBtn = root.querySelector<HTMLButtonElement>('[data-action="confirm-delete-model"][data-delete-model="Qwen3.5-9B-MLX-4bit"]');
    expect(confirmBtn?.textContent).toBe('Remove?');
    await act(() => void confirmBtn!.click());
    await flush(6);
    // By its folder, which no other owner's model shares.
    expect(call).toHaveBeenCalledWith('local_engine_delete_model', { modelId: 'lmstudio-community/Qwen3.5-9B-MLX-4bit' });

    // Clean up all models footer: shows total size + 2-step inline confirm.
    const footer = root.querySelector('[data-testid="model-storage-footer"]');
    expect(footer?.textContent).toContain('9 GB');
    const cleanAllBtn = root.querySelector<HTMLButtonElement>('[data-action="delete-all-models"]');
    expect(cleanAllBtn).toBeTruthy();
    await act(() => void cleanAllBtn!.click());
    await flush(2);
    const confirmAllBtn = root.querySelector<HTMLButtonElement>('[data-action="confirm-delete-all-models"]');
    expect(confirmAllBtn?.textContent).toBe('Delete all?');
    await act(() => void confirmAllBtn!.click());
    await flush(6);
    expect(call).toHaveBeenCalledWith('local_engine_delete_all_models');
  });

  it('hides model delete controls when managed externally or kiosk-locked', async () => {
    const localModels = catalog.map((m) =>
      m.id === 'Qwen3.5-9B-MLX-4bit'
        ? { ...m, installed: true, localPath: '/models/mlx-community/Qwen3.5-9B-MLX-4bit' }
        : m,
    );
    mockBackend({ status: externalStatus(), models: localModels });
    await mount({ status: externalStatus() });
    expect(root.querySelector('[data-action="delete-model"]')).toBeNull();
    expect(root.querySelector('[data-testid="model-storage-footer"]')).toBeNull();

    // Kiosk-locked on managed engine also hides delete controls.
    await act(() => render(null, root));
    mockBackend({ status: baseStatus(), models: localModels });
    const baseImpl = call.getMockImplementation()!;
    call.mockImplementation(async (cmd: string, args?: Record<string, unknown>) => {
      if (cmd === 'kiosk_status') return { active: true };
      return baseImpl(cmd, args);
    });
    await mount({ status: baseStatus() });
    expect(root.querySelector('[data-action="delete-model"]')).toBeNull();
    expect(root.querySelector('[data-testid="model-storage-footer"]')).toBeNull();
  });
});
