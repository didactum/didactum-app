// Settings → Licence: what this Mac holds, how far it is from being owned, and who else uses it.

import { useEffect, useState } from 'preact/hooks';
import { call, errorText } from '../api';
import { PRODUCT } from '../brand.generated';
import { getLocale, t } from '../i18n';
import type { LicenseStatus } from '../types';
import { notify } from './ui';

const fail = (reason: unknown) => notify(errorText(reason), 'bad');

const dayText = (date: string): string => {
  const text = date.trim();
  const parsed = /^\d+$/.test(text) ? new Date(Number(text) * 1000) : new Date(text);
  return Number.isNaN(parsed.getTime()) ? date : new Intl.DateTimeFormat(getLocale(), { dateStyle: 'medium' }).format(parsed);
};

function Account({ license, setLicense }: { license: LicenseStatus; setLicense: (next: LicenseStatus) => void }) {
  const [unlinking, setUnlinking] = useState<string | null>(null);
  const { account } = license;
  const org = account?.org ?? null;
  const devices = account?.devices ?? [];
  const total = account?.monthsToOwn ?? 0;
  const months = Math.min(account?.paidMonths ?? 0, total);
  const ownership = total > 0 ? t('account.month', { n: months, total }) : '';
  const hasPortal = Boolean(account?.portalUrl || PRODUCT.portalUrl);
  const isTeam = Boolean(org || (license.plan && /^(team|enterprise)$/i.test(license.plan)));
  if (!account && !hasPortal) return null;
  const seatLimit = org?.seatLimit ?? 0;
  const seatsUsed = org?.seatsUsed ?? 0;
  const seatsLabel = seatLimit > 0 ? t('account.seats', { used: seatsUsed, total: seatLimit }) : '';
  const seatPercent = seatLimit > 0 ? Math.min(100, Math.max(0, Math.round((seatsUsed / seatLimit) * 100))) : 0;
  return (
    <>
      {account &&
        (org ? (
          <div class="account-team">
            <strong dir="auto">{org.name}</strong>
            {seatLimit > 0 && (
              <>
                <span>{seatsLabel}</span>
                {seatLimit <= 20 ? (
                  <div
                    class="ownership-months"
                    role="progressbar"
                    aria-label={org.name}
                    aria-valuemin={0}
                    aria-valuemax={seatLimit}
                    aria-valuenow={Math.min(seatsUsed, seatLimit)}
                    aria-valuetext={seatsLabel}
                  >
                    {Array.from({ length: seatLimit }, (_, n) => (
                      <i key={n} class={n < seatsUsed ? 'on' : undefined} />
                    ))}
                  </div>
                ) : (
                  <div
                    class="seat-meter"
                    role="progressbar"
                    aria-label={org.name}
                    aria-valuemin={0}
                    aria-valuemax={seatLimit}
                    aria-valuenow={Math.min(seatsUsed, seatLimit)}
                    aria-valuetext={seatsLabel}
                  >
                    <i style={{ width: `${seatPercent}%` }} />
                  </div>
                )}
              </>
            )}
          </div>
        ) : (
          account.paidMonths !== null &&
          total > 0 && (
            <div class="ownership">
              <span>{t('account.ownership')}</span>
              <span>{ownership}</span>
              <div
                class="ownership-months"
                role="progressbar"
                aria-label={t('account.ownership')}
                aria-valuemin={0}
                aria-valuemax={total}
                aria-valuenow={months}
                aria-valuetext={ownership}
              >
                {Array.from({ length: Math.min(total, 60) }, (_, n) => (
                  <i key={n} class={n < months ? 'on' : undefined} />
                ))}
              </div>
            </div>
          )
        ))}
      {account?.pausedUntil && <p>{t('account.paused', { date: dayText(account.pausedUntil) })}</p>}
      {devices.length > 0 && (
        <div class="account-macs">
          <h3>{t('account.macs')}</h3>
          <ul>
            {devices.map((device) => {
              const name = device.name ?? 'Mac';
              return (
                <li key={device.id}>
                  <span class="ellipsis" dir="auto">
                    {name}
                  </span>
                  <small>{device.current ? t('work.thisMac') : device.lastSeenAt && dayText(device.lastSeenAt)}</small>
                  {!device.current && (
                    <button
                      type="button"
                      class="button small ghost"
                      aria-label={t('account.unlinkLabel', { name })}
                      disabled={unlinking !== null}
                      onClick={() => {
                        setUnlinking(device.id);
                        void call<LicenseStatus>('license_unlink', { deviceId: device.id })
                          .then(setLicense, fail)
                          .finally(() => setUnlinking(null));
                      }}
                    >
                      {t('account.unlink')}
                    </button>
                  )}
                </li>
              );
            })}
          </ul>
        </div>
      )}
      {hasPortal && (
        <button type="button" class="button small" onClick={() => void call('license_portal').catch(fail)}>
          {t(isTeam ? 'account.team' : 'account.billing')} ↗
        </button>
      )}
    </>
  );
}

export function License(props: {
  license: LicenseStatus | null;
  setLicense: (next: LicenseStatus) => void;
  /** From an invite link, for the person to take up. */
  invite?: string | null;
  /** Called once `invite` has been copied into the input so it is not re-shown on remount. */
  onInviteTaken?: () => void;
}) {
  const { license, setLicense, invite, onInviteTaken } = props;
  const [key, setKey] = useState(invite ?? '');
  /** Set while asking for a lost key: the address to send it to. */
  const [email, setEmail] = useState<string | null>(null);
  useEffect(() => {
    if (!invite) return;
    setEmail(null);
    setKey(invite);
    onInviteTaken?.();
  }, [invite, onInviteTaken]);
  const held = Boolean(license?.plan);
  useEffect(() => {
    // Without a connection, what was last heard stays.
    if (held && PRODUCT.apiBase) void call<LicenseStatus>('license_refresh').then((next) => next && setLicense(next), () => {});
  }, [held]);
  if (!license || license.state === 'always_unlocked') return null;

  const line =
    license.state === 'trial'
      ? t('work.trial', { n: license.daysLeft ?? 0 })
      : license.state === 'owned'
        ? t('work.owned', { version: license.fallbackVersion ?? '' })
        : license.state === 'licensed'
          ? [t('work.licensed'), license.expires].filter(Boolean).join(' · ')
          : t('work.free');

  return (
    <section class="account" aria-label={t('work.license')}>
      <h2>{t('work.license')}</h2>
      <p>{line}</p>
      <Account license={license} setLicense={setLicense} />
      {email !== null ? (
        <form
          class="work-row"
          onSubmit={(event) => {
            event.preventDefault();
            call('license_recover', { email }).then(() => {
              setEmail(null);
              notify(t('work.keySent'));
            }, fail);
          }}
        >
          <input
            type="email"
            required
            autoFocus
            autocomplete="email"
            aria-label={t('work.licenseEmail')}
            placeholder={t('work.licenseEmail')}
            value={email}
            onInput={(e) => setEmail(e.currentTarget.value)}
          />
          <button type="submit" class="button small" disabled={!email.trim()}>
            {t('work.sendKey')}
          </button>
          <button type="button" class="button small ghost" onClick={() => setEmail(null)}>
            {t('common.cancel')}
          </button>
        </form>
      ) : (
        <form
          class="work-row"
          onSubmit={(event) => {
            event.preventDefault();
            call<LicenseStatus>('license_activate', { key }).then((next) => {
              setLicense(next);
              setKey('');
              // It may open a newer release, which then announces itself.
              call('app_update_stage').catch(() => {});
            }, fail);
          }}
        >
          <input aria-label={t('work.licenseKey')} placeholder={t('work.licenseKey')} value={key} onInput={(e) => setKey(e.currentTarget.value)} />
          <button type="submit" class="button small" disabled={!key.trim()}>
            {t('work.activate')}
          </button>
          {license.plan && (
            <button type="button" class="button small ghost" onClick={() => call<LicenseStatus>('license_deactivate').then(setLicense, fail)}>
              {t('work.deactivate')}
            </button>
          )}
        </form>
      )}
      {PRODUCT.apiBase && !license.plan && email === null && (
        <div class="work-row">
          {PRODUCT.portalUrl && (
            <button
              type="button"
              class="button small primary"
              onClick={() => void call('license_portal').catch(fail)}
            >
              {t('work.upgrade')} ↗
            </button>
          )}
          <button type="button" class="button small ghost" onClick={() => setEmail('')}>
            {t('work.lostKey')}
          </button>
        </div>
      )}
    </section>
  );
}
