// The app's own update, downloaded and verified while the learner studied. It goes in by itself
// when Didactum quits, the Mac sleeps, or nobody has touched it for ten minutes — never under a
// lesson being generated. The Studio menu only says so; "Restart" is one tap for an educator.

import { useCallback, useEffect, useState } from 'preact/hooks';
import { call, errorText, subscribeEvents } from '../api';
import { notify } from '../components/ui';
import type { AppUpdateReady, AppUpdateStatus } from '../types';

export function useAppUpdate() {
  const [update, setUpdate] = useState<AppUpdateReady | null>(null);
  const [applying, setApplying] = useState(false);

  useEffect(() => {
    call<AppUpdateStatus>('app_update_status').then(
      (status) => {
        if (status.state === 'ready' && status.latestVersion) {
          setUpdate({ version: status.latestVersion, notes: status.notes ?? '' });
        }
      },
      () => {},
    );
    return subscribeEvents({ appUpdateReady: setUpdate });
  }, []);

  const restart = useCallback(async () => {
    setApplying(true);
    try {
      await call('app_update_apply');
    } catch (reason) {
      setApplying(false);
      notify(errorText(reason), 'bad');
    }
  }, []);

  return { update, applying, restart };
}
