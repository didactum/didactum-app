// Cancelling or pausing a model download, the same from every surface that shows one.

import { useState } from 'preact/hooks';
import { call } from '../api';
import { notify } from '../components/ui';
import { t } from '../i18n';
import type { InstallProgress } from '../types';

let announced = false;
let paused = false;

/** Says the download was cancelled once, whether the click or the download itself hears of it first. */
export function announceCancelled(): void {
  if (!announced) notify(t('localEngine.downloadCancelled'));
  announced = true;
}

/** A new download: a cancellation from here on is news again. */
export const expectCancel = (): void => {
  announced = false;
  paused = false;
};

/** A cancelled download leaves nothing on screen; a paused one leaves what had arrived. */
export const nextProgress = (held: InstallProgress | null, next: InstallProgress): InstallProgress | null =>
  next.stage === 'cancelled'
    ? null
    : next.stage === 'paused'
      ? { ...next, percent: held?.percent ?? null, bytesDone: held?.bytesDone ?? null, bytesTotal: held?.bytesTotal ?? null }
      : next;

/** The download that just ended was only paused: what arrived is kept and its bar stays. */
export const wasPaused = (): boolean => paused;

export async function pauseDownload(failed: (reason: unknown) => void, repoId?: string | null): Promise<void> {
  // Set first: the download may end before this call is answered.
  paused = true;
  try {
    const reply = await call<{ paused: boolean } | null>('local_engine_pause_download', repoId ? { repoId } : {});
    if (reply?.paused !== true) paused = false;
  } catch (reason) {
    paused = false;
    failed(reason);
  }
}

export function useDownloadCancel(on: { cancelled: () => void; failed: (reason: unknown) => void }) {
  const [cancelling, setCancelling] = useState(false);
  const cancel = async (repoId?: string | null, opts?: { paused?: boolean }): Promise<boolean> => {
    if (cancelling) return false;
    expectCancel();
    setCancelling(true);
    try {
      const reply = await call<{ cancelled: boolean } | null>('local_engine_cancel_download', repoId ? { repoId } : {});
      // Nothing was left to cancel: for an active download, its own outcome tells the learner
      // what happened; for a paused download, there is no in-flight promise so clear its bar here.
      if (reply?.cancelled !== true && !opts?.paused) return false;
      on.cancelled();
      announceCancelled();
      return true;
    } catch (reason) {
      on.failed(reason);
      return false;
    } finally {
      setCancelling(false);
    }
  };
  return { cancelling, cancel };
}
