// The app's own update, downloaded and verified while the learner studied. Live hot bundles
// swap in-place with zero restart (preserving Kiosk Mode, oMLX, and active study state);
// native updates go in on quit, sleep, or after ten idle minutes.

import { useCallback, useEffect, useRef, useState } from 'preact/hooks';
import { call, errorText, subscribeEvents } from '../api';
import { notify } from '../components/ui';
import type { AppUpdateReady, AppUpdateStatus } from '../types';

export const HOT_RELOAD_STATE_KEY = 'didactum.hotReloadState';

export interface HotReloadSessionState {
  conversationId: string | null;
  activeExplainerId: string | null;
}

export function saveHotReloadState(state: HotReloadSessionState): void {
  try {
    sessionStorage.setItem(HOT_RELOAD_STATE_KEY, JSON.stringify(state));
  } catch {
    // Ignore storage quota / privacy mode failures.
  }
}

export function consumeHotReloadState(): HotReloadSessionState | null {
  try {
    const raw = sessionStorage.getItem(HOT_RELOAD_STATE_KEY);
    if (!raw) return null;
    sessionStorage.removeItem(HOT_RELOAD_STATE_KEY);
    const parsed = JSON.parse(raw) as Partial<HotReloadSessionState> | null;
    if (!parsed || typeof parsed !== 'object') return null;
    return {
      conversationId: typeof parsed.conversationId === 'string' ? parsed.conversationId : null,
      activeExplainerId: typeof parsed.activeExplainerId === 'string' ? parsed.activeExplainerId : null,
    };
  } catch {
    return null;
  }
}

export function useAppUpdate() {
  const [update, setUpdate] = useState<AppUpdateReady | null>(null);
  const [applying, setApplying] = useState(false);

  useEffect(() => {
    call<AppUpdateStatus>('app_update_status').then(
      (status) => {
        if (status.state === 'ready' && status.latestVersion) {
          setUpdate({
            version: status.latestVersion,
            notes: status.notes ?? '',
            mode: status.mode,
            liveReady: status.liveReady,
          });
        }
      },
      () => {},
    );
    return subscribeEvents({ appUpdateReady: setUpdate });
  }, []);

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
 * once no tutor stream is mid-token, preserving the active conversation and explainer.
 */
export function useHotUpdateReload(opts: {
  isStreaming: boolean;
  conversationId: string | null;
  activeExplainerId: string | null;
  reload?: () => void;
}) {
  const [pending, setPending] = useState(false);
  const latest = useRef(opts);
  latest.current = opts;

  const performReload = useCallback(() => {
    saveHotReloadState({
      conversationId: latest.current.conversationId,
      activeExplainerId: latest.current.activeExplainerId,
    });
    if (latest.current.reload) latest.current.reload();
    else window.location.reload();
  }, []);

  useEffect(
    () =>
      subscribeEvents({
        hotUpdateApplied: () => {
          if (latest.current.isStreaming) {
            setPending(true);
          } else {
            performReload();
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
