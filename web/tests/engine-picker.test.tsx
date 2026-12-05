// @vitest-environment jsdom
// Kiosk-safe Engine, Model & Effort picker: hidden when agy is absent, always accessible when
// agy is installed, and disabled cleanly when Strict Offline Mode is enabled.
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { EnginePicker } from '../src/components/EnginePicker';
import { setLocale } from '../src/i18n';
import type { AgyStatus, OmlxStatus } from '../src/types';

const setInferenceSelection = vi.hoisted(() => vi.fn());
const refreshAgyModels = vi.hoisted(() => vi.fn());

vi.mock('../src/api', () => ({
  setInferenceSelection,
  refreshAgyModels,
  errorText: (e: unknown) => (e instanceof Error ? e.message : String(e)),
}));

const sampleOmlx: OmlxStatus = {
  installed: true,
  installSource: 'didactum',
  binaryPath: '/tmp/omlx',
  omlxVersion: '0.8.5',
  running: true,
  loading: false,
  offlineMode: false,
  baseUrl: 'http://127.0.0.1:8000',
  activeModel: 'Qwen4-35B-A3B-oQ4e-mtp',
  loadedModels: ['Qwen4-35B-A3B-oQ4e-mtp'],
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
};

const sampleAgy = (overrides: Partial<AgyStatus> = {}): AgyStatus => ({
  installed: true,
  binaryPath: '/opt/homebrew/bin/agy',
  models: [
    { id: 'gemini-4-neon-high', label: 'Gemini 4 Neon (High)' },
    { id: 'claude-sonnet-5-5-medium', label: 'Claude Sonnet 5.5 (Medium)' },
  ],
  defaultModel: 'gemini-4-neon-high',
  efforts: ['low', 'medium', 'high', 'xhigh', 'max'],
  error: null,
  engineProvider: 'omlx',
  agyModel: 'claude-sonnet-5-5-medium',
  agyEffort: 'medium',
  offlineMode: false,
  ...overrides,
});

let root: HTMLDivElement;

beforeEach(() => {
  setLocale('en');
  root = document.createElement('div');
  document.body.append(root);
  setInferenceSelection.mockReset();
  refreshAgyModels.mockReset();
});

afterEach(() => {
  render(null, root);
  root.remove();
});

const click = async (el: Element | null | undefined) => {
  expect(el).toBeTruthy();
  await act(() => void (el as HTMLElement).click());
  await act(async () => {});
};

const button = (text: RegExp) =>
  [...root.querySelectorAll('button')].find((b) => text.test(b.textContent?.trim() ?? ''));

describe('EnginePicker', () => {
  it('renders nothing when agy is not installed', () => {
    render(
      <EnginePicker
        agy={sampleAgy({ installed: false, binaryPath: null, models: [] })}
        omlx={sampleOmlx}
        offlineMode={false}
        onChange={vi.fn()}
      />,
      root,
    );
    expect(root.querySelector('.engine-pill')).toBeNull();
    expect(root.textContent).toBe('');
  });

  it('shows active local engine pill and switches to agy with model and effort persistence', async () => {
    const onChange = vi.fn();
    const initial = sampleAgy({ engineProvider: 'omlx' });
    render(<EnginePicker agy={initial} omlx={sampleOmlx} offlineMode={false} onChange={onChange} />, root);

    const pill = root.querySelector('.engine-pill')!;
    expect(pill.textContent).toContain('Local · Qwen4');

    await click(pill);
    const agyUpdated = sampleAgy({ engineProvider: 'agy', agyModel: 'claude-sonnet-5-5-medium', agyEffort: 'medium' });
    setInferenceSelection.mockResolvedValueOnce(agyUpdated);

    await click(button(/^agy$/));
    expect(setInferenceSelection).toHaveBeenCalledWith({
      provider: 'agy',
      agyModel: 'claude-sonnet-5-5-medium',
      agyEffort: 'medium',
    });
    expect(onChange).toHaveBeenCalledWith(agyUpdated);
  });

  it('lets the learner pick a model and reasoning effort while agy is active', async () => {
    const onChange = vi.fn();
    const active = sampleAgy({
      engineProvider: 'agy',
      agyModel: 'claude-sonnet-5-5-medium',
      agyEffort: 'medium',
    });
    render(<EnginePicker agy={active} omlx={sampleOmlx} offlineMode={false} onChange={onChange} />, root);

    const pill = root.querySelector('.engine-pill')!;
    expect(pill.textContent).toContain('agy · Claude Sonnet 5.5 · Medium');

    await click(pill);

    const pickedModel = sampleAgy({
      engineProvider: 'agy',
      agyModel: 'gemini-4-neon-high',
      agyEffort: 'medium',
    });
    setInferenceSelection.mockResolvedValueOnce(pickedModel);
    await click(button(/Gemini 4 Neon \(High\)/));
    expect(setInferenceSelection).toHaveBeenCalledWith({
      provider: 'agy',
      agyModel: 'gemini-4-neon-high',
      agyEffort: 'medium',
    });
    expect(onChange).toHaveBeenCalledWith(pickedModel);

    const pickedEffort = sampleAgy({
      engineProvider: 'agy',
      agyModel: 'claude-sonnet-5-5-medium',
      agyEffort: 'xhigh',
    });
    setInferenceSelection.mockResolvedValueOnce(pickedEffort);
    await click(button(/^XHigh$/));
    expect(setInferenceSelection).toHaveBeenCalledWith({
      provider: 'agy',
      agyModel: 'claude-sonnet-5-5-medium',
      agyEffort: 'xhigh',
    });
    expect(onChange).toHaveBeenCalledWith(pickedEffort);
  });

  it('disables the agy toggle with a clear tooltip and note when Strict Offline Mode is enabled', async () => {
    render(<EnginePicker agy={sampleAgy()} omlx={sampleOmlx} offlineMode={true} onChange={vi.fn()} />, root);

    await click(root.querySelector('.engine-pill'));
    const agyBtn = button(/^agy$/) as HTMLButtonElement;
    expect(agyBtn.disabled).toBe(true);
    expect(agyBtn.title).toContain('Strict Offline Mode');
    expect(root.textContent).toContain('Strict Offline Mode');
    expect(setInferenceSelection).not.toHaveBeenCalled();
  });
});
