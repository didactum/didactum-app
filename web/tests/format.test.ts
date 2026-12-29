import { describe, expect, it } from 'vitest';
import { aiStatus, tutorDisplayName } from '../src/lib/format';
import type { LocalEngineStatus } from '../src/types';

const running = (servedModelName: string | null): LocalEngineStatus =>
  ({
    installed: true,
    running: true,
    loading: false,
    offlineMode: true,
    activeModel: 'mlx-community/some-folder',
    loadedModels: [],
    servedModelName,
  }) as unknown as LocalEngineStatus;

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
});

describe('engine errors', () => {
  it('keeps the raw status of the local server off screen', async () => {
    const { learnerError } = await import('../src/lib/format');
    expect(learnerError('The model server returned HTTP 401: {"detail":"x"}')).toBe('');
    expect(learnerError('The model server returned HTTP 401: Unauthorized')).toBe('');
  });
});
