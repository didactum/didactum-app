import { describe, expect, it } from 'vitest';
import { aiStatus, groupModelsByFamily, tutorDisplayName } from '../src/lib/format';
import type { OmlxStatus } from '../src/types';

const running = (servedModelName: string | null): OmlxStatus =>
  ({
    installed: true,
    running: true,
    loading: false,
    offlineMode: true,
    activeModel: 'mlx-community/some-folder',
    loadedModels: [],
    servedModelName,
  }) as unknown as OmlxStatus;

describe('tutor branding follows the model that is actually loaded', () => {
  // The names themselves are the backend's: `crates/local-engine/tests/hardware_catalog.rs`.
  it('uses the name the backend gave the served model', () => {
    expect(tutorDisplayName(running('Gemma 4'))).toBe('Gemma 4');
    expect(aiStatus(running('Qwen4')).label).toBe('Ready · Qwen4');
  });

  it('says Tutor, not a model name, while nothing is loaded', () => {
    expect(tutorDisplayName(null)).toBe('Tutor');
    expect(tutorDisplayName({ ...running('Inkling'), running: false })).toBe('Tutor');
    expect(tutorDisplayName(running(null))).toBe('Tutor');
  });

  it('groups the catalog Gemma 4, Qwen, Qwen4, Inkling, everything else last', () => {
    const groups = groupModelsByFamily([
      { family: 'llama', familyLabel: '' },
      { family: 'inkling', familyLabel: 'Inkling' },
      { family: 'qwen4', familyLabel: 'Qwen4' },
      { family: 'qwen', familyLabel: 'Qwen' },
      { family: 'gemma4', familyLabel: 'Gemma 4' },
    ]);
    expect(groups.map((g) => g.label)).toEqual(['Gemma 4', 'Qwen', 'Qwen4', 'Inkling', 'Other MLX models']);
  });
});

describe('engine errors', () => {
  it('keeps the raw status of the local server off screen', async () => {
    const { learnerError } = await import('../src/lib/format');
    expect(learnerError('The model server returned HTTP 401: {"detail":"x"}')).toBe('');
    expect(learnerError('The model server returned HTTP 401: Unauthorized')).toBe('');
  });
});
