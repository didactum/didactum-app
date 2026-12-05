// Kiosk Mode: the educator password, the one-time recovery code, and the unlock prompt.
// Escape and a click outside only dismiss this dialog; they never unlock.

import { useEffect, useState } from 'preact/hooks';
import { call, errorText } from '../api';
import type { EnableKioskResult, KioskStatus, SetPasswordResult } from '../types';
import { AIRDROP_TIP } from './AirDropToast';
import { Icon } from './Icons';
import { Modal, notify } from './ui';

export const MIN_PASSWORD = 4;

/** Whole seconds left on a rate-limit, or 0. */
export const cooldownSeconds = (lockedUntilMs: number | null, now = Date.now()): number =>
  lockedUntilMs && lockedUntilMs > now ? Math.ceil((lockedUntilMs - now) / 1000) : 0;

function useNow(active: boolean): number {
  const [now, setNow] = useState(Date.now());
  useEffect(() => {
    if (!active) return;
    setNow(Date.now());
    const tick = setInterval(() => setNow(Date.now()), 500);
    return () => clearInterval(tick);
  }, [active]);
  return now;
}

/* ---- unlock ---- */

function Unlock(props: { status: KioskStatus; onStatus: (s: KioskStatus) => void; onClose: () => void }) {
  const [secret, setSecret] = useState('');
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [lockedUntil, setLockedUntil] = useState(props.status.lockedUntilMs);
  const now = useNow(lockedUntil !== null);
  const wait = cooldownSeconds(lockedUntil, now);

  const submit = async (event: Event) => {
    event.preventDefault();
    if (!secret || busy || wait > 0) return;
    setBusy(true);
    setError(null);
    try {
      const next = await call<KioskStatus>('kiosk_disable', { secret });
      props.onStatus(next);
      if (!next.hasPassword && props.status.hasPassword) {
        notify('Recovery code accepted. Set a new educator password in Kiosk settings.');
      }
      props.onClose();
    } catch (reason) {
      setError(errorText(reason));
      setSecret('');
      try {
        const fresh = await call<KioskStatus>('kiosk_status');
        props.onStatus(fresh);
        setLockedUntil(fresh.lockedUntilMs);
      } catch {
        /* the original error is the useful one */
      }
    } finally {
      setBusy(false);
    }
  };

  return (
    <form class="panel-body" onSubmit={submit}>
      <header class="panel-head">
        <span class="panel-badge">
          <Icon name="lock" size={18} />
        </span>
        <div>
          <h2>Kiosk Mode is on</h2>
          <p>Enter the educator password, or your recovery code, to leave.</p>
        </div>
      </header>
      <label class="field">
        <span>Educator password or recovery code</span>
        <input
          type="password"
          autocomplete="off"
          spellcheck={false}
          autofocus
          value={secret}
          placeholder="Password or DIDACTUM-XXXX-XXXX-XXXX"
          disabled={wait > 0}
          onInput={(e) => setSecret(e.currentTarget.value)}
        />
      </label>
      {wait > 0 ? (
        <p class="notice bad" role="alert">
          <Icon name="alert" />
          <span>Too many attempts. Try again in {wait}s.</span>
        </p>
      ) : (
        error && (
          <p class="notice bad" role="alert">
            <Icon name="alert" />
            <span>{error}</span>
          </p>
        )
      )}
      <div class="panel-actions">
        <button type="button" class="button ghost" onClick={props.onClose}>
          Stay in Kiosk Mode
        </button>
        <button type="submit" class="button primary" disabled={!secret || busy || wait > 0}>
          {busy ? 'Checking…' : 'Unlock'}
        </button>
      </div>
    </form>
  );
}

/* ---- recovery code ---- */

function Recovery(props: { code: string; confirmLabel: string; onConfirm: () => void; onLater?: () => void }) {
  const [saved, setSaved] = useState(false);
  return (
    <div class="panel-body">
      <header class="panel-head">
        <span class="panel-badge">
          <Icon name="check" size={18} />
        </span>
        <div>
          <h2>Save your recovery code</h2>
          <p>It is the only way back in if the password is forgotten. It works once and is never shown again.</p>
        </div>
      </header>
      <p class="recovery-code" role="status" aria-label="Recovery code">
        {props.code}
      </p>
      <div class="panel-actions start">
        <button
          type="button"
          class="button"
          onClick={() => {
            navigator.clipboard?.writeText(props.code).then(
              () => notify('Recovery code copied.'),
              () => notify('Copy failed. Write the code down instead.', 'bad'),
            );
          }}
        >
          <Icon name="copy" size={14} />
          Copy
        </button>
      </div>
      <label class="check">
        <input type="checkbox" checked={saved} onChange={(e) => setSaved(e.currentTarget.checked)} />
        <span>I have saved this recovery code somewhere safe.</span>
      </label>
      <div class="panel-actions">
        {props.onLater && (
          <button type="button" class="button ghost" onClick={props.onLater}>
            Not now
          </button>
        )}
        <button type="button" class="button primary" disabled={!saved} onClick={props.onConfirm}>
          {props.confirmLabel}
        </button>
      </div>
    </div>
  );
}

/* ---- enable / configure ---- */

type Step = { kind: 'form' } | { kind: 'recovery'; code: string; password: string; autoEnter: boolean; enter: boolean };

function PasswordPair(props: {
  password: string;
  confirm: string;
  onPassword: (v: string) => void;
  onConfirm: (v: string) => void;
  label?: string;
}) {
  return (
    <>
      <label class="field">
        <span>{props.label ?? 'Educator password'}</span>
        <input
          type="password"
          autocomplete="new-password"
          value={props.password}
          placeholder={`At least ${MIN_PASSWORD} characters`}
          onInput={(e) => props.onPassword(e.currentTarget.value)}
        />
      </label>
      <label class="field">
        <span>Confirm password</span>
        <input type="password" autocomplete="new-password" value={props.confirm} onInput={(e) => props.onConfirm(e.currentTarget.value)} />
      </label>
    </>
  );
}

function Setup(props: {
  status: KioskStatus;
  allowAirdrop: boolean;
  onAllowAirdrop: (allow: boolean) => void;
  onStatus: (s: KioskStatus) => void;
  onClose: () => void;
  /** True while a recovery code is on screen and must not be dismissed by accident. */
  onGuard: (guarded: boolean) => void;
}) {
  const { status } = props;
  const [step, setStep] = useState<Step>({ kind: 'form' });
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const [password, setPassword] = useState('');
  const [confirm, setConfirm] = useState('');
  const [autoEnter, setAutoEnter] = useState(false);

  const [changing, setChanging] = useState(false);
  const [current, setCurrent] = useState('');
  const [autoPassword, setAutoPassword] = useState('');
  const [wantAuto, setWantAuto] = useState(status.autoEnter);

  const work = async (job: () => Promise<void>) => {
    setBusy(true);
    setError(null);
    try {
      await job();
    } catch (reason) {
      setError(errorText(reason));
    } finally {
      setBusy(false);
    }
  };

  useEffect(() => props.onGuard(step.kind === 'recovery'), [step.kind]);

  const mismatch = confirm !== '' && password !== confirm;
  const passwordOk = password.length >= MIN_PASSWORD && password === confirm;

  // The password and its recovery code are made first, so the code is on screen and saved
  // before the screen locks.
  const create = () =>
    work(async () => {
      const made = await call<SetPasswordResult>('kiosk_set_password', { newPassword: password });
      props.onStatus(made.status);
      setStep({ kind: 'recovery', code: made.recoveryCode, password, autoEnter, enter: true });
    });

  const enter = (secret?: string, auto?: boolean) =>
    work(async () => {
      const result = await call<EnableKioskResult>('kiosk_enable', {
        ...(secret ? { password: secret } : {}),
        ...(auto === undefined ? {} : { autoEnter: auto }),
      });
      props.onStatus(result.status);
      props.onClose();
    });

  const change = () =>
    work(async () => {
      const made = await call<SetPasswordResult>('kiosk_set_password', { currentPassword: current, newPassword: password });
      props.onStatus(made.status);
      setStep({ kind: 'recovery', code: made.recoveryCode, password, autoEnter: made.status.autoEnter, enter: false });
    });

  const saveAuto = () =>
    work(async () => {
      props.onStatus(await call<KioskStatus>('kiosk_set_auto_enter', { password: autoPassword, autoEnter: wantAuto }));
      setAutoPassword('');
      notify(wantAuto ? 'Kiosk Mode will start when Didactum launches.' : 'Kiosk Mode will no longer start automatically.');
    });

  if (step.kind === 'recovery') {
    return (
      <Recovery
        code={step.code}
        confirmLabel={step.enter ? 'I’ve saved this recovery code — Continue into Kiosk' : 'Done'}
        onLater={step.enter ? props.onClose : undefined}
        onConfirm={() => (step.enter ? void enter(step.password, step.autoEnter || undefined) : props.onClose())}
      />
    );
  }

  const autoDirty = wantAuto !== status.autoEnter;

  return (
    <div class="panel-body">
      <header class="panel-head">
        <span class="panel-badge">
          <Icon name="lock" size={18} />
        </span>
        <div>
          <h2>Kiosk Mode</h2>
          <p>
            {status.hasPassword
              ? 'Keeps Didactum full screen and locked to studying until the educator password is entered.'
              : 'Set an educator password first. It is the only way out of Kiosk Mode.'}
          </p>
        </div>
      </header>

      {!status.hasPassword ? (
        <>
          <PasswordPair password={password} confirm={confirm} onPassword={setPassword} onConfirm={setConfirm} />
          {mismatch && <p class="field-note bad">The two passwords do not match.</p>}
          <label class="check">
            <input type="checkbox" checked={autoEnter} onChange={(e) => setAutoEnter(e.currentTarget.checked)} />
            <span>Auto-enter Kiosk Mode when Didactum launches</span>
          </label>
        </>
      ) : (
        <>
          <button type="button" class="button primary wide" disabled={busy} onClick={() => void enter()}>
            <Icon name="lock" size={14} />
            Enter Kiosk Mode
          </button>

          <div class="toggle">
            <span>
              <strong>Auto-enter on launch</strong>
              <small>Didactum locks itself every time it opens.</small>
            </span>
            <input type="checkbox" role="switch" checked={wantAuto} onChange={(e) => setWantAuto(e.currentTarget.checked)} />
          </div>
          {autoDirty && (
            <div class="inline-confirm">
              <input
                type="password"
                autocomplete="off"
                aria-label="Educator password to confirm"
                placeholder="Educator password to confirm"
                value={autoPassword}
                onInput={(e) => setAutoPassword(e.currentTarget.value)}
              />
              <button type="button" class="button" disabled={busy || !autoPassword} onClick={() => void saveAuto()}>
                Save
              </button>
            </div>
          )}

          <div class="toggle">
            <span>
              <strong>Allow AirDrop (classroom)</strong>
              <small>Students can receive files and share Didactum. Turn off for exams: nothing but Didactum.</small>
              {props.allowAirdrop && <small>{AIRDROP_TIP}</small>}
            </span>
            <input
              type="checkbox"
              role="switch"
              aria-label="Allow AirDrop in Kiosk Mode"
              checked={props.allowAirdrop}
              onChange={(e) => props.onAllowAirdrop(e.currentTarget.checked)}
            />
          </div>

          <details class="disclosure" open={changing} onToggle={(e) => setChanging(e.currentTarget.open)}>
            <summary>Change password</summary>
            <div class="disclosure-body">
              <label class="field">
                <span>Current password</span>
                <input type="password" autocomplete="off" value={current} onInput={(e) => setCurrent(e.currentTarget.value)} />
              </label>
              <PasswordPair label="New password" password={password} confirm={confirm} onPassword={setPassword} onConfirm={setConfirm} />
              {mismatch && <p class="field-note bad">The two passwords do not match.</p>}
              <button type="button" class="button" disabled={busy || !current || !passwordOk} onClick={() => void change()}>
                Change password and get a new recovery code
              </button>
            </div>
          </details>
        </>
      )}

      {error && (
        <p class="notice bad" role="alert">
          <Icon name="alert" />
          <span>{error}</span>
        </p>
      )}

      <p class="field-note">
        {status.supported
          ? 'Kiosk Mode blocks quitting, closing and switching away inside Didactum. The power button, Spotlight and force quit belong to macOS: use Screen Time or MDM for a hard lock.'
          : 'This build can only lock Didactum’s own window. Full-screen lock needs macOS, and the power button belongs to macOS itself.'}
      </p>

      <div class="panel-actions">
        <button type="button" class="button ghost" onClick={props.onClose}>
          Close
        </button>
        {!status.hasPassword && (
          <button type="button" class="button primary" disabled={busy || !passwordOk} onClick={() => void create()}>
            Create password
          </button>
        )}
      </div>
    </div>
  );
}

export function KioskModal(props: {
  mode: 'unlock' | 'setup';
  status: KioskStatus;
  /** Classroom (true) lets AirDrop prompts surface over the lock; exam (false) does not. */
  allowAirdrop?: boolean;
  onAllowAirdrop?: (allow: boolean) => void;
  onStatus: (status: KioskStatus) => void;
  onClose: () => void;
}) {
  const [guarded, setGuarded] = useState(false);
  return (
    <Modal
      label={props.mode === 'unlock' ? 'Unlock Kiosk Mode' : 'Kiosk Mode'}
      class="panel-dialog"
      onClose={() => !guarded && props.onClose()}
    >
      {props.mode === 'unlock' ? (
        <Unlock {...props} />
      ) : (
        <Setup
          {...props}
          allowAirdrop={props.allowAirdrop ?? true}
          onAllowAirdrop={props.onAllowAirdrop ?? (() => {})}
          onGuard={setGuarded}
        />
      )}
    </Modal>
  );
}
