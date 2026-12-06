// @vitest-environment jsdom
import { beforeEach, describe, expect, it } from 'vitest';
import {
  consumeHotReloadState,
  HOT_RELOAD_STATE_KEY,
  type HotReloadSessionState,
  saveHotReloadState,
} from '../src/hooks/useAppUpdate';

describe('HotReloadSessionState persistence', () => {
  beforeEach(() => {
    sessionStorage.clear();
  });

  it('round-trips all 7 UI state fields and consumes them once', () => {
    const saved: HotReloadSessionState = {
      conversationId: 'conv-42',
      activeExplainerId: 'exp-fourier',
      mode: 'graph',
      filter: { view: 'lesson', subjectId: 'subj-physics', topicId: 'topic-waves' },
      castStageOpen: true,
      focus: true,
      draft: 'Explain why Nyquist sampling needs 2x bandwidth',
    };

    saveHotReloadState(saved);
    expect(consumeHotReloadState()).toEqual(saved);
    expect(consumeHotReloadState()).toBeNull();
  });

  it('defaults missing or invalid fields safely for backwards compatibility', () => {
    sessionStorage.setItem(
      HOT_RELOAD_STATE_KEY,
      JSON.stringify({
        conversationId: 'conv-old',
        activeExplainerId: null,
        mode: 'invalid-mode',
        filter: { view: 'not-a-view', subjectId: '' },
      }),
    );

    expect(consumeHotReloadState()).toEqual({
      conversationId: 'conv-old',
      activeExplainerId: null,
      mode: 'studio',
      filter: { view: 'all' },
      castStageOpen: false,
      focus: false,
      draft: '',
    });
  });
});
