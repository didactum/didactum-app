// @vitest-environment jsdom
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { describe, expect, it, vi } from 'vitest';
import { CustomServerPicker } from '../src/components/CustomServerPicker';
import { fromEnginesStatus, selectionArgs } from '../src/lib/engines';

const status = {
  provider: 'custom',
  offlineMode: true,
  localEngine: {},
  agy: { installed: false, models: [] },
  claude: { installed: false, models: [] },
  custom: {
    url: 'http://127.0.0.1:11434',
    model: 'llama3.2:3b',
    keySet: false,
    reachable: true,
    models: ['llama3.2:3b'],
    discovered: [
      { label: 'Ollama', baseUrl: 'http://127.0.0.1:11434', models: ['llama3.2:3b', 'qwen3:8b'] },
      { label: 'LM Studio', baseUrl: 'http://127.0.0.1:1234', models: ['gemma-4-12b'] },
    ],
  },
};

describe('custom OpenAI-compatible engine', () => {
  it('parses engines_status and sends only the custom fields on selection', () => {
    const engines = fromEnginesStatus(status);
    expect(engines.provider).toBe('custom');
    expect(engines.custom?.discovered.map((d) => d.label)).toEqual(['Ollama', 'LM Studio']);
    expect(
      selectionArgs(engines, { provider: 'custom', customUrl: 'http://192.0.2.5:8080', customModel: 'm', customApiKey: 'k' }),
    ).toEqual({ provider: 'custom', customUrl: 'http://192.0.2.5:8080', customModel: 'm', customApiKey: 'k' });
  });

  it('picks a discovered server and its model in one tap', () => {
    const onUse = vi.fn();
    const custom = fromEnginesStatus(status).custom!;
    const host = document.createElement('div');
    document.body.append(host);
    act(() => render(<CustomServerPicker custom={{ ...custom, url: null, model: null }} busy={false} onUse={onUse} />, host));
    act(() => host.querySelector('button')!.click());
    act(() => render(null, host));
    expect(onUse).toHaveBeenCalledWith({
      provider: 'custom',
      customUrl: 'http://127.0.0.1:11434',
      customModel: 'llama3.2:3b',
    });
  });
});
