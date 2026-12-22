import { useEffect, useState } from 'preact/hooks';
import { controlNames, type ControlState } from '../hooks/useControl';
import { t } from '../i18n';

const ALLOW_ARM_DELAY_MS = 500;

export function ControlPresence(props: { control: ControlState }) {
  const { control } = props;
  const { status, announcement, pointer } = control;
  const { active, request } = status;
  const requestId = request?.id ?? null;
  const [armed, setArmed] = useState(false);

  // Arm `Allow` 500 ms after the request strip mounts; never move focus programmatically (S3).
  useEffect(() => {
    if (!requestId) {
      setArmed(false);
      return;
    }
    setArmed(false);
    const timer = setTimeout(() => setArmed(true), ALLOW_ARM_DELAY_MS);
    return () => clearTimeout(timer);
  }, [requestId]);

  if (!active.length && !request && !announcement && !pointer) {
    return null;
  }

  return (
    <>
      <span class="control-live-region" aria-live="assertive" aria-atomic="true">
        {announcement}
      </span>

      {request && (
        <div class="control-strip" data-control-chrome role="status">
          <span class="control-strip-text">{t('control.request', { name: request.label })}</span>
          <div class="control-strip-actions">
            <button
              type="button"
              class="control-strip-btn control-strip-allow"
              disabled={!armed}
              onClick={control.allow}
            >
              {t('control.allow')}
            </button>
            <button type="button" class="control-strip-btn" onClick={control.decline}>
              {t('control.decline')}
            </button>
          </div>
        </div>
      )}

      {active.length > 0 && (
        <div class="control-strip control-strip-active" data-control-chrome role="status">
          <span class="control-strip-text">{t('control.active', { name: controlNames(active) })}</span>
          <button
            type="button"
            class="control-strip-btn control-strip-stop"
            onClick={control.stop}
          >
            {t('control.stop')}
          </button>
        </div>
      )}

      {pointer && (
        <div class="control-pointer-layer" aria-hidden="true">
          {pointer.mode === 'point' && pointer.w && pointer.h ? (
            <div
              key={pointer.key}
              class="control-pointer-rect"
              style={{
                left: `${pointer.x}px`,
                top: `${pointer.y}px`,
                width: `${pointer.w}px`,
                height: `${pointer.h}px`,
              }}
            />
          ) : (
            <div
              key={pointer.key}
              class="control-pointer-ring"
              style={{
                left: `${pointer.x}px`,
                top: `${pointer.y}px`,
              }}
            />
          )}
        </div>
      )}
    </>
  );
}
