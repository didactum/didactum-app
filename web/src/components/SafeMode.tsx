import { t } from '../i18n';
import type { LocalEngineStatus } from '../types';

/** Over every view while the model runs in safe mode, with the way back to full speed. */
export function SafeMode({ status, busy, onFullSpeed }: { status: LocalEngineStatus | null; busy: boolean; onFullSpeed: () => void }) {
  if (!status?.safeMode) return null;
  return (
    <div class="safe-mode">
      <span role="status">{t('work.safeMode')}</span>
      <button type="button" class="button small ghost" disabled={busy} onClick={onFullSpeed}>
        {t('work.fullSpeed')}
      </button>
    </div>
  );
}
