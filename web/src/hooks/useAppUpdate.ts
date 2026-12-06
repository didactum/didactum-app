// The app's own update, downloaded and verified while the learner studied. Live hot bundles
// swap in-place with zero restart (preserving Kiosk Mode, oMLX, and active study state);
// native updates go in on quit, sleep, or after ten idle minutes.

import { useCallback, useEffect, useRef, useState } from 'preact/hooks';
import { call, errorText, subscribeEvents } from '../api';
import type { LibraryFilter, SmartView } from '../components/NavRail';
import { notify } from '../components/ui';
import type { AppUpdateReady, AppUpdateStatus } from '../types';

export const HOT_RELOAD_STATE_KEY = 'didactum.hotReloadState';

export type HotReloadMode = 'studio' | 'review' | 'graph';

const VALID_MODES = new Set<HotReloadMode>(['studio', 'review', 'graph']);
const VALID_VIEWS = new Set<SmartView>(['all', 'due', 'lesson', 'quiz', 'flashcards', 'weak', 'pinned', 'graph']);

export interface HotReloadSessionState {
  conversationId: string | null;
  activeExplainerId: string | null;
  mode: HotReloadMode;
  filter: LibraryFilter;
  castStageOpen: boolean;
  focus: boolean;
  draft: string;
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
    const mode: HotReloadMode =
      typeof parsed.mode === 'string' && VALID_MODES.has(parsed.mode as HotReloadMode)
        ? (parsed.mode as HotReloadMode)
        : 'studio';
    return {
      conversationId: typeof parsed.conversationId === 'string' ? parsed.conversationId : null,
      activeExplainerId: typeof parsed.activeExplainerId === 'string' ? parsed.activeExplainerId : null,
      mode,
      filter: parseFilter(parsed.filter),
      castStageOpen: parsed.castStageOpen === true,
      focus: parsed.focus === true,
      draft: typeof parsed.draft === 'string' ? parsed.draft : '',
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
  const latest = useRef(opts);
  latest.current = opts;

  const performReload = useCallback(() => {
    saveHotReloadState({
      conversationId: latest.current.conversationId,
      activeExplainerId: latest.current.activeExplainerId,
      mode: latest.current.mode,
      filter: latest.current.filter,
      castStageOpen: latest.current.castStageOpen,
      focus: latest.current.focus,
      draft: latest.current.draft,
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
