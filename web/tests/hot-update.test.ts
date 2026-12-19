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
  type HotReloadSessionState,
  saveHotReloadState,
  UPDATE_CHECK_INTERVAL_MS,
  useAppUpdate,
  useHotUpdateReload,
} from '../src/hooks/useAppUpdate';
import { useVoiceInput } from '../src/hooks/useVoiceInput';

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

/** A stand-in for the database's checkpoint table. */
function fakeCheckpoints() {
  const rows = new Map<string, { kind: string; scope: string; payload: string }>();
  call.mockImplementation(async (cmd: string, args?: { kind: string; scope: string; payload: string }) => {
    if (cmd === 'session_checkpoint_save') rows.set(`${args!.kind}|${args!.scope}`, { ...args! });
    else if (cmd === 'session_checkpoint_clear') rows.delete(`${args!.kind}|${args!.scope}`);
    else if (cmd === 'session_checkpoint_list') return [...rows.values()];
    return {};
  });
  return rows;
}

/** A relaunch: the module state is gone, the database stays. */
async function relaunch() {
  vi.resetModules();
  return import('../src/hooks/useAppUpdate');
}

describe('HotReloadSessionState persistence', () => {
  beforeEach(() => {
    call.mockReset();
  });

  it('round-trips all UI state fields through the checkpoint and consumes them once', async () => {
    const rows = fakeCheckpoints();
    const saved: HotReloadSessionState = {
      conversationId: 'conv-42',
      activeExplainerId: 'exp-fourier',
      mode: 'graph',
      filter: { view: 'lesson', subjectId: 'subj-physics', topicId: 'topic-waves' },
      castStageOpen: true,
      focus: true,
      draft: 'Explain why Nyquist sampling needs 2x bandwidth',
      reloaded: true,
      updatedVersion: '0.3.1',
    };

    await saveHotReloadState(saved);
    expect(rows.size).toBe(1);
    const next = await relaunch();
    expect(await next.consumeHotReloadState()).toEqual(saved);
    expect(await next.consumeHotReloadState()).toBeNull();
    expect(call).toHaveBeenCalledWith('session_checkpoint_clear', { kind: 'shell', scope: '' });
  });

  it('defaults missing or invalid fields safely for backwards compatibility', async () => {
    const rows = fakeCheckpoints();
    rows.set('shell|', {
      kind: 'shell',
      scope: '',
      payload: JSON.stringify({
        conversationId: 'conv-old',
        activeExplainerId: null,
        mode: 'invalid-mode',
        filter: { view: 'not-a-view', subjectId: '' },
      }),
    });

    const next = await relaunch();
    expect(await next.consumeHotReloadState()).toEqual({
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
    fakeCheckpoints();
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
    await flush();
    expect(reload).toHaveBeenCalledTimes(1);
    expect((await consumeHotReloadState())?.updatedVersion).toBe('0.3.1');
  });

  it('auto-applies a live hot update after streaming ends even when useAppUpdate and useHotUpdateReload are mounted together', async () => {
    const liveReadyStatus: AppUpdateStatus = {
      state: 'ready',
      currentVersion: '0.4.1',
      latestVersion: '0.4.2',
      notes: 'Co-mounted streaming guard',
      mode: 'live',
      liveReady: true,
    };
    call.mockImplementation(async (cmd: string) => {
      if (cmd === 'app_update_status') return liveReadyStatus;
      if (cmd === 'app_update_apply') return { liveApplied: true };
      return {};
    });

    function StudioMenuConsumer() {
      // StudioMenu calls useAppUpdate() without passing isStreaming; it relies on shared
      // streamingOwners notifications to wake up when sibling useHotUpdateReload goes idle.
      useAppUpdate();
      return h('div', null);
    }
    function ReloadOwner({ isStreaming }: { isStreaming: boolean }) {
      useHotUpdateReload({
        isStreaming,
        conversationId: 'conv-1',
        activeExplainerId: null,
        mode: 'studio',
        filter: { view: 'all' },
        castStageOpen: false,
        focus: false,
        draft: '',
        reload: vi.fn(),
      });
      return h('div', null);
    }
    function AppOrderHarness({ isStreaming }: { isStreaming: boolean }) {
      return h('div', null, h(ReloadOwner, { isStreaming }), h(StudioMenuConsumer, null));
    }

    await act(() => void render(h(AppOrderHarness, { isStreaming: true }), root));
    await flush();
    expect(call).not.toHaveBeenCalledWith('app_update_apply');

    // When ReloadOwner transitions to idle, StudioMenuConsumer wakes up and auto-applies once.
    await act(() => void render(h(AppOrderHarness, { isStreaming: false }), root));
    await flush();
    expect(call.mock.calls.filter(([cmd]) => cmd === 'app_update_apply')).toHaveLength(1);
  });
});

describe('useVoiceInput fatal-error & restart guard', () => {
  let root: HTMLDivElement;

  beforeEach(() => {
    root = document.createElement('div');
    document.body.append(root);
  });

  afterEach(() => {
    render(null, root);
    root.remove();
    delete (window as unknown as Record<string, unknown>).SpeechRecognition;
  });

  it('stops cleanly on fatal audio-capture error instead of looping rec.start() on onend', async () => {
    let startCount = 0;
    let instance: {
      onresult: ((e: unknown) => void) | null;
      onerror: ((e: { error?: string }) => void) | null;
      onend: (() => void) | null;
      start: () => void;
      stop: () => void;
    } | null = null;

    class FakeSpeechRecognition {
      continuous = false;
      interimResults = false;
      lang = '';
      onresult: ((e: unknown) => void) | null = null;
      onerror: ((e: { error?: string }) => void) | null = null;
      onend: (() => void) | null = null;
      constructor() {
        instance = this;
      }
      start() {
        startCount += 1;
      }
      stop() {}
    }

    (window as unknown as Record<string, unknown>).SpeechRecognition = FakeSpeechRecognition;

    const onError = vi.fn();
    let api!: ReturnType<typeof useVoiceInput>;
    function VoiceHarness() {
      api = useVoiceInput({ onTranscript: vi.fn(), onError });
      return h('div', null);
    }

    await act(() => void render(h(VoiceHarness, null), root));
    await act(() => api.toggle());
    expect(startCount).toBe(1);
    expect(api.listening).toBe(true);

    // Fatal mic error followed by onend must report error and NOT restart in a loop.
    await act(() => {
      instance?.onerror?.({ error: 'audio-capture' });
      instance?.onend?.();
    });
    expect(onError).toHaveBeenCalledWith('audio-capture');
    expect(startCount).toBe(1);
    expect(api.listening).toBe(false);
  });

  it('useAppUpdate live auto-apply clears applying cleanly instead of self-cancelling on setApplying(true)', async () => {
    let resolveApply!: (value: { liveApplied: boolean }) => void;
    call.mockImplementation((cmd: string) => {
      if (cmd === 'app_update_status') {
        return Promise.resolve({
          state: 'ready',
          currentVersion: '0.4.2',
          latestVersion: '0.4.3',
          liveReady: true,
        } satisfies Partial<AppUpdateStatus>);
      }
      if (cmd === 'app_update_apply') {
        return new Promise((resolve) => {
          resolveApply = resolve;
        });
      }
      return Promise.resolve(null);
    });

    let latest!: ReturnType<typeof useAppUpdate>;
    function Harness() {
      latest = useAppUpdate({ isStreaming: false });
      return h('div', null);
    }

    await act(() => void render(h(Harness, null), root));
    await flush();

    // Auto-apply started and set applying=true.
    expect(call).toHaveBeenCalledWith('app_update_apply');
    expect(latest.applying).toBe(true);

    // Resolving app_update_apply MUST clear applying=false and clear update (must NOT be self-cancelled).
    await act(async () => {
      resolveApply({ liveApplied: true });
      await Promise.resolve();
    });
    await flush();
    expect(latest.applying).toBe(false);
    expect(latest.update).toBeNull();
  });
});
