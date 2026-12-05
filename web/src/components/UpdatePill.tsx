// A quiet "Didactum vX.Y.Z ready" pill. The build was downloaded and verified while the
// learner studied, and it goes in by itself when Didactum quits, the Mac sleeps, or nobody
// has touched it for ten minutes — never under a lesson being generated. The pill only
// says so; "Restart now" is one click away for an educator who wants it sooner.

import { useEffect, useState } from 'preact/hooks';
import { call, errorText, subscribeEvents } from '../api';
import type { AppUpdateReady, AppUpdateStatus } from '../types';
import { t } from '../i18n';
import { Icon } from './Icons';
import { notify } from './ui';

export function UpdatePill(props: { hidden: boolean }) {
  const [update, setUpdate] = useState<AppUpdateReady | null>(null);
  const [open, setOpen] = useState(false);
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

  if (!update || props.hidden) return null;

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
    <div class="update-pill" role="status">
      <button
        type="button"
        class="update-pill-face"
        aria-expanded={open}
        title={update.notes || t('update.whenAway')}
        onClick={() => setOpen((v) => !v)}
      >
        <Icon name="download" />
        {t('update.ready', { version: update.version })}
      </button>
      {open && (
        <div class="update-pill-detail">
          <small>{t('update.whenAway')}</small>
          <button type="button" class="button small" disabled={applying} onClick={() => void restart()}>
            {applying ? t('update.restarting') : t('update.restart')}
          </button>
        </div>
      )}
    </div>
  );
}
