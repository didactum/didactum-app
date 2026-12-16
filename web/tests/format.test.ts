import { describe, expect, it } from 'vitest';
import { aiStatus, groupModelsByFamily, modelShortName, tutorDisplayName } from '../src/lib/format';
import type { OmlxStatus } from '../src/types';

const running = (activeModel: string | null, loadedModels: string[] = []): OmlxStatus =>
  ({
    installed: true,
    running: true,
    loading: false,
    offlineMode: true,
    activeModel,
    loadedModels,
  }) as OmlxStatus;

describe('tutor branding follows the model that is actually loaded', () => {
  it('names the model family, never a fixed brand', () => {
    expect(modelShortName('lmstudio-community/gemma-4-12B-it-MLX-4bit')).toBe('Gemma 4');
    expect(modelShortName('mlx-community/Qwen3.5-9B-MLX-4bit')).toBe('Qwen 3.5');
    expect(modelShortName('Qwen-2.5-7B')).toBe('Qwen');
    expect(modelShortName('Qwen4-35B-A3B-oQ4e-mtp')).toBe('Qwen4');
    expect(modelShortName('Inkling-2-Mini-oQ4e-mtp')).toBe('Inkling');
    expect(modelShortName('mlx-community/Llama-3.2-3B')).toBe('Llama-3.2-3B');
    // Same spellings, same answers as `model_short_name` in crates/omlx/src/catalog.rs.
    expect(modelShortName('Qwen3-5-9B')).toBe('Qwen 3.5');
    expect(modelShortName('Qwen-3_5-9B')).toBe('Qwen 3.5');
    expect(modelShortName('qwen-3.5-9b')).toBe('Qwen 3.5');
    expect(modelShortName('Qwen35-9B')).toBe('Qwen 3.5');
    expect(modelShortName('Gemma4-12B')).toBe('Gemma 4');
    expect(modelShortName('GEMMA-4-12B')).toBe('Gemma 4');
    expect(modelShortName('qwen-4B')).toBe('Qwen4');
    expect(modelShortName('Qwen-2.5-7B')).toBe('Qwen');
    expect(modelShortName('gemma-3-4b')).toBe('gemma-3-4b');

    expect(tutorDisplayName(running('gemma-4-12B-it-MLX-4bit'))).toBe('Gemma 4');
    expect(tutorDisplayName(running('Qwen4-35B-A3B-oQ4e-mtp'))).toBe('Qwen4');
    expect(tutorDisplayName(running(null, ['Inkling-2-Mini-oQ4e-mtp']))).toBe('Inkling');
    expect(aiStatus(running('gemma-4-12B-it-MLX-4bit')).label).toBe('Ready · Gemma 4');
    expect(aiStatus(running('Qwen4-35B-A3B-oQ4e-mtp')).label).toBe('Ready · Qwen4');
    expect(aiStatus(running('Inkling-2-Mini-oQ4e-mtp')).label).toBe('Ready · Inkling');
  });

  it('says Tutor, not a model name, while nothing is loaded', () => {
    expect(tutorDisplayName(null)).toBe('Tutor');
    expect(tutorDisplayName({ ...running(null), running: false })).toBe('Tutor');
    expect(tutorDisplayName(running(null))).toBe('Tutor');
  });

  it('groups the catalog Gemma 4, Qwen, Qwen4, Inkling, everything else last', () => {
    const groups = groupModelsByFamily([
      { id: 'a', family: 'mlx' },
      { id: 'b', family: 'inkling' },
      { id: 'c', family: 'qwen4' },
      { id: 'd', family: 'qwen' },
      { id: 'e', family: 'gemma4' },
    ]);
    expect(groups.map((g) => g.label)).toEqual(['Gemma 4', 'Qwen', 'Qwen4', 'Inkling', 'Other MLX models']);
  });
});

describe('engine errors', () => {
  it('keeps the raw status of the local server off screen', async () => {
    const { learnerError } = await import('../src/lib/format');
    expect(learnerError('oMLX returned HTTP 401: {"detail":"x"}')).toBe('');
    expect(learnerError('oMLX returned HTTP 401: Unauthorized')).toBe('');
  });
});
