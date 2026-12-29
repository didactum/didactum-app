// The app's own update, downloaded and verified while the learner studied. Live hot bundles
// swap in-place with zero restart (preserving Kiosk Mode, the local engine, and active study state);
// native updates go in on quit, sleep, or after ten idle minutes.

import { useCallback, useEffect, useRef, useState } from 'preact/hooks';
import { call, errorText, subscribeEvents } from '../api';
import type { LibraryFilter, SmartView } from '../components/NavRail';
import { notify } from '../components/ui';
import { clearCheckpoint, flushCheckpoints, loadCheckpoints, saveCheckpoint, takeRestored } from '../lib/checkpoint';
import type { AppUpdateReady, AppUpdateStatus, HotUpdateApplied, UpdateChannel } from '../types';

export const UPDATE_CHECK_INTERVAL_MS = 15 * 60_000;

export type HotReloadMode = 'studio' | 'review' | 'graph';

const VALID_MODES = new Set<HotReloadMode>(['studio', 'review', 'graph']);
const VALID_VIEWS = new Set<SmartView>([
  'all',
  'due',
  'lesson',
  'board',
  'notebook',
  'slideshow',
  'quiz',
  'test',
  'flashcards',
  'cheatsheet',
  'sources',
  'weak',
  'pinned',
  'graph',
  'trash',
]);

// Shared across active hook instances on the same page (e.g. App + StudioMenu) so background
// polling and live auto-apply never double-fire and always honor an active streaming turn.
let mountedAppUpdateHooks = 0;
let lastStageCheckAt = 0;
let stageCheckInFlight = false;
const autoAppliedVersions = new Set<string>();
const streamingOwners = new Set<symbol>();
const streamingIdleListeners = new Set<() => void>();
const channelListeners = new Set<() => void>();

/**
 * Follow another release channel, then fetch what it publishes. A live bundle applies by itself
 * through the mounted hook; a native build waits for a restart as usual.
 */
export async function switchUpdateChannel(channel: UpdateChannel): Promise<AppUpdateStatus> {
  await call<AppUpdateStatus>('app_update_set_channel', { channel });
  // What was ready belonged to the old channel, and a version may be installed a second time.
  autoAppliedVersions.clear();
  for (const listener of [...channelListeners]) listener();
  return call<AppUpdateStatus>('app_update_stage');
}

const isAnyStreaming = (local?: boolean): boolean => Boolean(local) || streamingOwners.size > 0;

function setStreamingOwner(token: symbol, streaming: boolean): void {
  const wasStreaming = streamingOwners.size > 0;
  if (streaming) streamingOwners.add(token);
  else streamingOwners.delete(token);
  if (wasStreaming && streamingOwners.size === 0) {
    for (const listener of [...streamingIdleListeners]) listener();
  }
}

export interface HotReloadSessionState {
  conversationId: string | null;
  activeExplainerId: string | null;
  mode: HotReloadMode;
  filter: LibraryFilter;
  castStageOpen: boolean;
  focus: boolean;
  draft: string;
  /** Set when the window was reloaded for a live update, as opposed to a crash. */
  reloaded?: boolean;
  updatedVersion?: string;
}

function parseFilter(raw: unknown): LibraryFilter {
  if (!raw || typeof raw !== 'object') return { view: 'all' };
  const rec = raw as Partial<LibraryFilter>;
  const view: SmartView =
    typeof rec.view === 'string' && VALID_VIEWS.has(rec.view as SmartView) ? (rec.view as SmartView) : 'all';
  const out: LibraryFilter = { view };
  if (typeof rec.subjectId === 'string' && rec.subjectId.length > 0) out.subjectId = rec.subjectId;
  if (typeof rec.topicId === 'string' && rec.topicId.length > 0) out.topicId = rec.topicId;
  return out;
}

/** Parks the window state in the session checkpoint, so a reload and a crash share one restore path. */
export async function saveHotReloadState(state: HotReloadSessionState): Promise<void> {
  saveCheckpoint('shell', '', state);
  await flushCheckpoints();
}

export async function consumeHotReloadState(): Promise<HotReloadSessionState | null> {
  try {
    await loadCheckpoints();
    const parsed = takeRestored<Partial<HotReloadSessionState>>('shell');
    if (!parsed || typeof parsed !== 'object') return null;
    void clearCheckpoint('shell');
    const mode: HotReloadMode =
      typeof parsed.mode === 'string' && VALID_MODES.has(parsed.mode as HotReloadMode)
        ? (parsed.mode as HotReloadMode)
        : 'studio';
    const state: HotReloadSessionState = {
      conversationId: typeof parsed.conversationId === 'string' ? parsed.conversationId : null,
      activeExplainerId: typeof parsed.activeExplainerId === 'string' ? parsed.activeExplainerId : null,
      mode,
      filter: parseFilter(parsed.filter),
      castStageOpen: parsed.castStageOpen === true,
      focus: parsed.focus === true,
      draft: typeof parsed.draft === 'string' ? parsed.draft : '',
    };
    if (parsed.reloaded === true) state.reloaded = true;
    if (typeof parsed.updatedVersion === 'string' && parsed.updatedVersion.trim().length > 0) {
      state.updatedVersion = parsed.updatedVersion.trim();
    }
    return state;
  } catch {
    return null;
  }
}

function toReadyUpdate(status: AppUpdateStatus | null | undefined): AppUpdateReady | null {
  if (!status || status.state !== 'ready' || !status.latestVersion) return null;
  return {
    version: status.latestVersion,
    notes: status.notes ?? '',
    mode: status.mode,
    liveReady: status.liveReady,
  };
}

export function useAppUpdate(opts?: { isStreaming?: boolean }) {
  const [update, setUpdate] = useState<AppUpdateReady | null>(null);
  const [applying, setApplying] = useState(false);
  const [idleTick, setIdleTick] = useState(0);
  const owner = useRef(Symbol('useAppUpdate'));
  const isStreamingRef = useRef(Boolean(opts?.isStreaming));
  isStreamingRef.current = Boolean(opts?.isStreaming);

  // Publish this hook's streaming state so sibling callers (like StudioMenu) pause too,
  // and wake up whenever the last streaming owner (e.g. useHotUpdateReload) becomes idle.
  useEffect(() => {
    const token = owner.current;
    setStreamingOwner(token, Boolean(opts?.isStreaming));
    return () => {
      setStreamingOwner(token, false);
    };
  }, [opts?.isStreaming]);

  useEffect(() => {
    const onIdle = () => setIdleTick((n) => n + 1);
    streamingIdleListeners.add(onIdle);
    return () => {
      streamingIdleListeners.delete(onIdle);
    };
  }, []);

  // Reset shared coordination state when the first hook mounts / last hook unmounts.
  const mountedRef = useRef(true);
  const applyingRef = useRef(false);
  useEffect(() => {
    mountedRef.current = true;
    if (mountedAppUpdateHooks === 0) {
      lastStageCheckAt = Date.now();
      stageCheckInFlight = false;
      autoAppliedVersions.clear();
    }
    mountedAppUpdateHooks += 1;
    return () => {
      mountedRef.current = false;
      mountedAppUpdateHooks = Math.max(0, mountedAppUpdateHooks - 1);
      if (mountedAppUpdateHooks === 0) {
        lastStageCheckAt = 0;
        stageCheckInFlight = false;
        autoAppliedVersions.clear();
      }
    };
  }, []);

  useEffect(() => {
    const forget = () => setUpdate(null);
    channelListeners.add(forget);
    return () => {
      channelListeners.delete(forget);
    };
  }, []);

  const adoptStatus = useCallback((status: AppUpdateStatus | null | undefined) => {
    const ready = toReadyUpdate(status);
    if (ready) setUpdate(ready);
  }, []);

  useEffect(() => {
    let active = true;
    call<AppUpdateStatus>('app_update_status').then(
      (status) => {
        if (active) adoptStatus(status);
      },
      () => {},
    );
    const unsub = subscribeEvents({
      appUpdateReady: (incoming) => {
        if (!active) return;
        setUpdate(incoming);
        // v0.3.0 AppUpdateReady events omit `liveReady`; read full status so live hot bundles auto-apply.
        if (incoming.liveReady === undefined) {
          call<AppUpdateStatus>('app_update_status').then(
            (status) => {
              if (active) adoptStatus(status);
            },
            () => {},
          );
        }
      },
    });
    return () => {
      active = false;
      unsub();
    };
  }, [adoptStatus]);

  const maybeStageCheck = useCallback(
    async (minElapsedMs: number) => {
      if (typeof document !== 'undefined' && (document.hidden || document.visibilityState === 'hidden')) return;
      if (isAnyStreaming(isStreamingRef.current)) return;
      if (stageCheckInFlight) return;
      if (Date.now() - lastStageCheckAt < minElapsedMs) return;

      lastStageCheckAt = Date.now();
      stageCheckInFlight = true;
      try {
        const status = await call<AppUpdateStatus>('app_update_stage');
        adoptStatus(status);
      } catch {
        // Swallow silently on offline / dev / test hosts.
      } finally {
        stageCheckInFlight = false;
      }
    },
    [adoptStatus],
  );

  // Polite 15-minute background poll + foreground visibility nudge when >= 15 min elapsed.
  useEffect(() => {
    const interval = setInterval(() => {
      void maybeStageCheck(UPDATE_CHECK_INTERVAL_MS - 1_000);
    }, UPDATE_CHECK_INTERVAL_MS);
    const onVisibility = () => {
      if (typeof document !== 'undefined' && document.visibilityState === 'visible') {
        void maybeStageCheck(UPDATE_CHECK_INTERVAL_MS);
      }
    };
    if (typeof document !== 'undefined') {
      document.addEventListener('visibilitychange', onVisibility);
    }
    return () => {
      clearInterval(interval);
      if (typeof document !== 'undefined') {
        document.removeEventListener('visibilitychange', onVisibility);
      }
    };
  }, [maybeStageCheck]);

  // If a periodic check was deferred while streaming, run it once all streaming owners settle.
  useEffect(() => {
    if (!isAnyStreaming(opts?.isStreaming)) {
      void maybeStageCheck(UPDATE_CHECK_INTERVAL_MS);
    }
  }, [opts?.isStreaming, idleTick, maybeStageCheck]);

  // Zero-intervention live hot-update apply once idle (native updates still wait for manual restart).
  useEffect(() => {
    if (!update?.liveReady) return;
    if (applyingRef.current) return;
    if (isAnyStreaming(opts?.isStreaming)) return;
    if (autoAppliedVersions.has(update.version)) return;

    const version = update.version;
    autoAppliedVersions.add(version);
    applyingRef.current = true;
    setApplying(true);
    void call<{ liveApplied?: boolean } | null>('app_update_apply').then(
      (result) => {
        applyingRef.current = false;
        if (!mountedRef.current) return;
        setApplying(false);
        if (result?.liveApplied) {
          setUpdate(null);
        } else {
          autoAppliedVersions.delete(version);
        }
      },
      () => {
        applyingRef.current = false;
        autoAppliedVersions.delete(version);
        // Quietly keep the manual control available if live apply cannot proceed yet.
        if (mountedRef.current) setApplying(false);
      },
    );
  }, [update, opts?.isStreaming, idleTick]);

  const restart = useCallback(async () => {
    setApplying(true);
    try {
      const result = await call<{ liveApplied?: boolean } | null>('app_update_apply');
      if (result?.liveApplied) {
        setApplying(false);
        setUpdate(null);
      }
    } catch (reason) {
      setApplying(false);
      notify(errorText(reason), 'bad');
    }
  }, []);

  return { update, applying, restart };
}

/**
 * Listens for live `HotUpdateApplied` events and performs an in-place WebView reload
 * once no tutor stream is mid-token, preserving the learner's full study session state.
 */
export function useHotUpdateReload(opts: {
  isStreaming: boolean;
  conversationId: string | null;
  activeExplainerId: string | null;
  mode: HotReloadMode;
  filter: LibraryFilter;
  castStageOpen: boolean;
  focus: boolean;
  draft: string;
  reload?: () => void;
}) {
  const [pending, setPending] = useState(false);
  const owner = useRef(Symbol('useHotUpdateReload'));
  const pendingVersionRef = useRef<string | undefined>(undefined);
  const latest = useRef(opts);
  latest.current = opts;

  useEffect(() => {
    const token = owner.current;
    setStreamingOwner(token, opts.isStreaming);
    return () => {
      setStreamingOwner(token, false);
    };
  }, [opts.isStreaming]);

  const performReload = useCallback(async (version?: string) => {
    const updatedVersion = version ?? pendingVersionRef.current;
    pendingVersionRef.current = undefined;
    const state: HotReloadSessionState = {
      conversationId: latest.current.conversationId,
      activeExplainerId: latest.current.activeExplainerId,
      mode: latest.current.mode,
      filter: latest.current.filter,
      castStageOpen: latest.current.castStageOpen,
      focus: latest.current.focus,
      draft: latest.current.draft,
      reloaded: true,
    };
    if (typeof updatedVersion === 'string' && updatedVersion.trim().length > 0) {
      state.updatedVersion = updatedVersion.trim();
    }
    await saveHotReloadState(state);
    if (latest.current.reload) latest.current.reload();
    else window.location.reload();
  }, []);

  useEffect(
    () =>
      subscribeEvents({
        hotUpdateApplied: (payload?: HotUpdateApplied) => {
          const version = typeof payload?.version === 'string' && payload.version.trim() ? payload.version.trim() : undefined;
          if (latest.current.isStreaming) {
            pendingVersionRef.current = version;
            setPending(true);
          } else {
            performReload(version);
          }
        },
      }),
    [performReload],
  );

  useEffect(() => {
    if (pending && !opts.isStreaming) {
      setPending(false);
      performReload();
    }
  }, [pending, opts.isStreaming, performReload]);
}
