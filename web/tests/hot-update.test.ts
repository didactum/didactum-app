// @vitest-environment jsdom
import { h, render } from 'preact';
import { act } from 'preact/test-utils';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { EventHandlers } from '../src/api';
import type { AppUpdateStatus } from '../src/types';

const call = vi.hoisted(() => vi.fn());
const subscribers = vi.hoisted(() => [] as EventHandlers[]);

vi.mock('../src/api', () => ({
  call,
  errorText: (e: unknown) => (e instanceof Error ? e.message : String(e)),
  subscribeEvents: (handlers: EventHandlers) => {
    subscribers.push(handlers);
    return () => {
      const idx = subscribers.indexOf(handlers);
      if (idx >= 0) subscribers.splice(idx, 1);
    };
  },
}));

import {
  consumeHotReloadState,
  HOT_RELOAD_STATE_KEY,
  type HotReloadSessionState,
  saveHotReloadState,
  UPDATE_CHECK_INTERVAL_MS,
  useAppUpdate,
  useHotUpdateReload,
} from '../src/hooks/useAppUpdate';

const flush = () =>
  act(async () => {
    for (let i = 0; i < 6; i++) await Promise.resolve();
  });

function setHidden(hidden: boolean) {
  Object.defineProperty(document, 'hidden', { configurable: true, value: hidden });
  Object.defineProperty(document, 'visibilityState', {
    configurable: true,
    value: hidden ? 'hidden' : 'visible',
  });
}

describe('HotReloadSessionState persistence', () => {
  beforeEach(() => {
    sessionStorage.clear();
  });

  it('round-trips all UI state fields including optional updatedVersion and consumes them once', () => {
    const saved: HotReloadSessionState = {
      conversationId: 'conv-42',
      activeExplainerId: 'exp-fourier',
      mode: 'graph',
      filter: { view: 'lesson', subjectId: 'subj-physics', topicId: 'topic-waves' },
      castStageOpen: true,
      focus: true,
      draft: 'Explain why Nyquist sampling needs 2x bandwidth',
      updatedVersion: '0.3.1',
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

describe('15-min polite background check & zero-intervention live auto-apply', () => {
  let root: HTMLDivElement;

  beforeEach(() => {
    vi.useFakeTimers();
    sessionStorage.clear();
    subscribers.length = 0;
    call.mockReset();
    setHidden(false);
    root = document.createElement('div');
    document.body.append(root);
  });

  afterEach(() => {
    render(null, root);
    root.remove();
    vi.useRealTimers();
    setHidden(false);
  });

  function UpdateHarness({ isStreaming }: { isStreaming: boolean }) {
    useAppUpdate({ isStreaming });
    return h('div', null);
  }

  it('polls app_update_stage every 15 minutes when visible and idle, skips while hidden/streaming, and checks on visibility return', async () => {
    const idleStatus: AppUpdateStatus = { state: 'up_to_date', currentVersion: '0.3.0' };
    call.mockImplementation(async (cmd: string) => {
      if (cmd === 'app_update_status') return idleStatus;
      if (cmd === 'app_update_stage') return idleStatus;
      return {};
    });

    await act(() => void render(h(UpdateHarness, { isStreaming: false }), root));
    await flush();
    expect(call).not.toHaveBeenCalledWith('app_update_stage');

    // 1. After 15 minutes while visible and idle -> calls app_update_stage once.
    await act(async () => {
      vi.advanceTimersByTime(UPDATE_CHECK_INTERVAL_MS);
    });
    await flush();
    expect(call.mock.calls.filter(([cmd]) => cmd === 'app_update_stage')).toHaveLength(1);

    // 2. While hidden -> skips periodic check; when returning to visible after >= 15 min -> checks immediately.
    call.mockClear();
    setHidden(true);
    await act(async () => {
      vi.advanceTimersByTime(UPDATE_CHECK_INTERVAL_MS);
    });
    await flush();
    expect(call).not.toHaveBeenCalledWith('app_update_stage');

    setHidden(false);
    await act(() => void document.dispatchEvent(new Event('visibilitychange')));
    await flush();
    expect(call.mock.calls.filter(([cmd]) => cmd === 'app_update_stage')).toHaveLength(1);

    // 3. While streaming -> skips periodic check, swallows errors when it later runs.
    call.mockClear();
    call.mockImplementation(async (cmd: string) => {
      if (cmd === 'app_update_stage') throw new Error('offline');
      return idleStatus;
    });
    await act(() => void render(h(UpdateHarness, { isStreaming: true }), root));
    await act(async () => {
      vi.advanceTimersByTime(UPDATE_CHECK_INTERVAL_MS);
    });
    await flush();
    expect(call).not.toHaveBeenCalledWith('app_update_stage');

    // Once streaming stops, deferred check runs and swallows offline errors cleanly.
    await act(() => void render(h(UpdateHarness, { isStreaming: false }), root));
    await flush();
    expect(call.mock.calls.filter(([cmd]) => cmd === 'app_update_stage')).toHaveLength(1);
  });

  it('auto-applies liveReady hot updates once when idle and waits when streaming, without auto-applying native updates', async () => {
    const liveReadyStatus: AppUpdateStatus = {
      state: 'ready',
      currentVersion: '0.3.0',
      latestVersion: '0.3.1',
      notes: 'Stage crafting',
      mode: 'live',
      liveReady: true,
    };
    call.mockImplementation(async (cmd: string) => {
      if (cmd === 'app_update_status') return liveReadyStatus;
      if (cmd === 'app_update_apply') return { liveApplied: true };
      return {};
    });

    // While streaming, live update must wait.
    await act(() => void render(h(UpdateHarness, { isStreaming: true }), root));
    await flush();
    expect(call).not.toHaveBeenCalledWith('app_update_apply');

    // Transition to idle -> auto-applies strictly once for v0.3.1.
    await act(() => void render(h(UpdateHarness, { isStreaming: false }), root));
    await flush();
    expect(call.mock.calls.filter(([cmd]) => cmd === 'app_update_apply')).toHaveLength(1);

    // Re-rendering does not trigger a second apply for the same version.
    await act(() => void render(h(UpdateHarness, { isStreaming: false }), root));
    await flush();
    expect(call.mock.calls.filter(([cmd]) => cmd === 'app_update_apply')).toHaveLength(1);

    // Unmount and mount with a native (non-live) update: must NOT auto-apply.
    render(null, root);
    call.mockReset();
    call.mockImplementation(async (cmd: string) => {
      if (cmd === 'app_update_status') {
        return {
          state: 'ready',
          currentVersion: '0.3.0',
          latestVersion: '0.4.0',
          notes: 'Native build',
          mode: 'native',
          liveReady: false,
        } satisfies AppUpdateStatus;
      }
      return {};
    });
    await act(() => void render(h(UpdateHarness, { isStreaming: false }), root));
    await flush();
    expect(call).not.toHaveBeenCalledWith('app_update_apply');
  });

  it('persists updatedVersion into HotReloadSessionState when hotUpdateApplied reloads after streaming ends', async () => {
    const reload = vi.fn();
    function ReloadHarness({ isStreaming }: { isStreaming: boolean }) {
      useHotUpdateReload({
        isStreaming,
        conversationId: 'conv-9',
        activeExplainerId: 'exp-1',
        mode: 'studio',
        filter: { view: 'all' },
        castStageOpen: false,
        focus: false,
        draft: 'draft text',
        reload,
      });
      return h('div', null);
    }

    await act(() => void render(h(ReloadHarness, { isStreaming: true }), root));
    await act(() => {
      for (const sub of [...subscribers]) {
        sub.hotUpdateApplied?.({ version: '0.3.1', notes: 'Live polish' });
      }
    });
    expect(reload).not.toHaveBeenCalled();

    await act(() => void render(h(ReloadHarness, { isStreaming: false }), root));
    expect(reload).toHaveBeenCalledTimes(1);
    expect(consumeHotReloadState()?.updatedVersion).toBe('0.3.1');
  });
});
