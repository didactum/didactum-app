// "Didactum vX.Y.Z ready — Restart to apply". The update was downloaded and verified while the
// learner studied; nothing restarts until they choose to, so a quiz or lesson is never cut off.

import { useEffect, useState } from 'preact/hooks';
import { call, errorText, subscribeEvents } from '../api';
import type { AppUpdateReady, AppUpdateStatus } from '../types';
import { t } from '../i18n';
import { Icon } from './Icons';
import { notify } from './ui';

export function UpdateBanner(props: { hidden: boolean }) {
  const [update, setUpdate] = useState<AppUpdateReady | null>(null);
  const [dismissed, setDismissed] = useState<string | null>(null);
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

  if (!update || props.hidden || dismissed === update.version) return null;

  const restart = async () => {
    setApplying(true);
    try {
      await call('app_update_apply');
    } catch (reason) {
      setApplying(false);
      notify(errorText(reason), 'bad');
    }
  };

  return (
    <div class="notice update-banner" role="status">
      <Icon name="download" />
      <p>
        <strong>{t('update.ready', { version: update.version })}</strong>
        {update.notes && <small>{update.notes}</small>}
      </p>
      <button type="button" class="button small" disabled={applying} onClick={() => setDismissed(update.version)}>
        {t('update.later')}
      </button>
      <button type="button" class="button small primary" disabled={applying} onClick={() => void restart()}>
        {applying ? t('update.restarting') : t('update.restart')}
      </button>
    </div>
  );
}
