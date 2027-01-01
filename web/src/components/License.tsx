// Settings → Licence: what this Mac holds, how far it is from being owned, and who else uses it.

import { useEffect, useState } from 'preact/hooks';
import { call, errorText } from '../api';
import { PRODUCT } from '../brand.generated';
import { getLocale, t } from '../i18n';
import type { LicenseStatus } from '../types';
import { notify } from './ui';

const fail = (reason: unknown) => notify(errorText(reason), 'bad');

const dayText = (date: string): string => {
  const at = new Date(date);
  return Number.isNaN(at.getTime()) ? date : new Intl.DateTimeFormat(getLocale(), { dateStyle: 'medium' }).format(at);
};

function Account({ license, setLicense }: { license: LicenseStatus; setLicense: (next: LicenseStatus) => void }) {
  const [unlinking, setUnlinking] = useState<string | null>(null);
  const { account } = license;
  if (!account) return null;
  const { org, devices, monthsToOwn: total } = account;
  const months = Math.min(account.paidMonths ?? 0, total ?? 0);
  const ownership = total ? t('account.month', { n: months, total }) : '';
  return (
    <>
      {org ? (
        <div class="account-team">
          <strong dir="auto">{org.name}</strong>
          {org.seatLimit !== null && <span>{t('account.seats', { used: org.seatsUsed ?? 0, total: org.seatLimit })}</span>}
        </div>
      ) : (
        account.paidMonths !== null &&
        total && (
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
      )}
      {account.pausedUntil && <p>{t('account.paused', { date: dayText(account.pausedUntil) })}</p>}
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
      {(account.portalUrl || PRODUCT.portalUrl) && (
        <button type="button" class="button small" onClick={() => void call('license_portal').catch(fail)}>
          {t(org ? 'account.team' : 'account.billing')} ↗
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
}) {
  const { license, setLicense, invite } = props;
  const [key, setKey] = useState(invite ?? '');
  /** Set while asking for a lost key: the address to send it to. */
  const [email, setEmail] = useState<string | null>(null);
  useEffect(() => {
    if (!invite) return;
    setEmail(null);
    setKey(invite);
  }, [invite]);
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
        <button type="button" class="button small ghost" onClick={() => setEmail('')}>
          {t('work.lostKey')}
        </button>
      )}
    </section>
  );
}
