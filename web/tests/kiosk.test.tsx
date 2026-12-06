// @vitest-environment jsdom
// Kiosk Mode is the one screen that must never let a wrong password, Escape or a stale status through.
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { cooldownSeconds, KioskModal } from '../src/components/KioskModal';
import type { KioskStatus } from '../src/types';

const call = vi.hoisted(() => vi.fn());
const notify = vi.hoisted(() => vi.fn());
vi.mock('../src/components/ui', async (original) => ({ ...(await original<object>()), notify }));
vi.mock('../src/api', () => ({
  call,
  errorText: (e: unknown) => (e instanceof Error ? e.message : String(e)),
}));

const status = (over: Partial<KioskStatus> = {}): KioskStatus => ({
  active: false,
  hasPassword: true,
  autoEnter: false,
  lockedUntilMs: null,
  failedAttempts: 0,
  supported: true,
  ...over,
});

let root: HTMLDivElement;

beforeEach(() => {
  // jsdom has no <dialog> behaviour.
  HTMLDialogElement.prototype.showModal = function () {
    this.setAttribute('open', '');
  };
  HTMLDialogElement.prototype.close = function () {
    this.removeAttribute('open');
  };
  root = document.createElement('div');
  document.body.append(root);
  call.mockReset();
});

afterEach(() => {
  render(null, root);
  root.remove();
});

const flush = () => act(async () => {});
const input = (selector: string) => root.querySelector<HTMLInputElement>(selector)!;
const type = async (el: HTMLInputElement, value: string) => {
  el.value = value;
  await act(() => void el.dispatchEvent(new Event('input', { bubbles: true })));
};
const click = (el: Element | null | undefined) => act(() => void (el as HTMLElement).click());
const buttonNamed = (text: RegExp) => [...root.querySelectorAll('button')].find((b) => text.test(b.textContent ?? ''));

describe('unlocking', () => {
  it('Escape dismisses the dialog and never asks the backend to unlock', async () => {
    const onClose = vi.fn();
    render(<KioskModal mode="unlock" status={status({ active: true })} onStatus={() => {}} onClose={onClose} />, root);
    await flush();
    await act(() => void root.querySelector('dialog')!.dispatchEvent(new Event('cancel', { cancelable: true })));
    expect(onClose).toHaveBeenCalledTimes(1);
    expect(call).not.toHaveBeenCalled();
  });

  it('sends the secret as `secret` and reports the unlocked status', async () => {
    const onStatus = vi.fn();
    const onClose = vi.fn();
    call.mockResolvedValueOnce(status({ active: false }));
    render(<KioskModal mode="unlock" status={status({ active: true })} onStatus={onStatus} onClose={onClose} />, root);
    await type(input('input[type=password]'), 'DIDACTUM-ABCD-EFGH-JKLM');
    await click(buttonNamed(/^Unlock$/));
    expect(call).toHaveBeenCalledWith('kiosk_disable', { secret: 'DIDACTUM-ABCD-EFGH-JKLM' });
    expect(onStatus).toHaveBeenCalledWith(status({ active: false }));
    expect(onClose).toHaveBeenCalled();
  });

  it('unlocking with the recovery code announces it; a plain password does not', async () => {
    notify.mockClear();
    call.mockResolvedValueOnce({ ...status(), usedRecoveryCode: true });
    render(<KioskModal mode="unlock" status={status({ active: true })} onStatus={() => {}} onClose={() => {}} />, root);
    await type(input('input[type=password]'), 'DIDACTUM-ABCD-EFGH-JKLM');
    await click(buttonNamed(/^Unlock$/));
    await flush();
    expect(notify).toHaveBeenCalledWith(expect.stringContaining('Recovery code accepted'));

    notify.mockClear();
    call.mockResolvedValueOnce(status());
    await type(input('input[type=password]'), 'chalk-board');
    await click(buttonNamed(/^Unlock$/));
    await flush();
    expect(notify).not.toHaveBeenCalled();
  });

  it('a wrong password stays locked, clears the field and shows the rate-limit countdown', async () => {
    const onStatus = vi.fn();
    const onClose = vi.fn();
    const limited = status({ active: true, failedAttempts: 5, lockedUntilMs: Date.now() + 15_000 });
    call.mockRejectedValueOnce(new Error('Incorrect kiosk password.')).mockResolvedValueOnce(limited);
    render(<KioskModal mode="unlock" status={status({ active: true })} onStatus={onStatus} onClose={onClose} />, root);
    await type(input('input[type=password]'), 'nope');
    await click(buttonNamed(/^Unlock$/));
    await flush();
    expect(onClose).not.toHaveBeenCalled();
    expect(onStatus).toHaveBeenCalledWith(limited);
    expect(root.textContent).toMatch(/Try again in 1[45]s/);
    expect(input('input[type=password]').disabled).toBe(true);
  });

  it('counts the cooldown in whole seconds and never below zero', () => {
    expect(cooldownSeconds(null)).toBe(0);
    expect(cooldownSeconds(1_000, 5_000)).toBe(0);
    expect(cooldownSeconds(5_500, 5_000)).toBe(1);
  });
});

describe('turning Kiosk Mode on', () => {
  it('shows the recovery code before locking, and locks only after it is confirmed saved', async () => {
    const locked = status({ active: true });
    call.mockImplementation(async (cmd: string) =>
      cmd === 'kiosk_set_password'
        ? { status: status(), recoveryCode: 'DIDACTUM-AB23-CD45-EF67' }
        : { status: locked },
    );
    const onStatus = vi.fn();
    const onClose = vi.fn();
    render(<KioskModal mode="setup" status={status({ hasPassword: false })} onStatus={onStatus} onClose={onClose} />, root);

    const [pw, again] = [...root.querySelectorAll<HTMLInputElement>('input[type=password]')];
    await type(pw!, 'abc');
    await type(again!, 'abc');
    expect(buttonNamed(/Create password/)!.disabled).toBe(true); // 3 characters is too short

    await type(pw!, 'chalk-board');
    await type(again!, 'chalk-board');
    await click(buttonNamed(/Create password/));
    await flush();
    expect(call).toHaveBeenCalledWith('kiosk_set_password', { newPassword: 'chalk-board' });
    expect(root.querySelector('[aria-label="Recovery code"]')!.textContent).toBe('DIDACTUM-AB23-CD45-EF67');
    expect(call).not.toHaveBeenCalledWith('kiosk_enable', expect.anything());

    // The code cannot be dismissed by accident: Escape is swallowed while it is on screen.
    await act(() => void root.querySelector('dialog')!.dispatchEvent(new Event('cancel', { cancelable: true })));
    expect(onClose).not.toHaveBeenCalled();

    const go = buttonNamed(/Continue into Kiosk/)!;
    expect(go.disabled).toBe(true);
    await click(input('input[type=checkbox]'));
    await click(go);
    await flush();
    expect(call).toHaveBeenCalledWith('kiosk_enable', { password: 'chalk-board' });
    expect(onStatus).toHaveBeenLastCalledWith(locked);
    expect(onClose).toHaveBeenCalled();
  });

  it('a failed Continue shows its error on the recovery screen and blocks a double click', async () => {
    call.mockImplementation(async (cmd: string) => {
      if (cmd === 'kiosk_set_password') return { status: status(), recoveryCode: 'DIDACTUM-AB23-CD45-EF67' };
      throw new Error('failed to enter macOS kiosk lock');
    });
    render(<KioskModal mode="setup" status={status({ hasPassword: false })} onStatus={() => {}} onClose={() => {}} />, root);
    const [pw, again] = [...root.querySelectorAll<HTMLInputElement>('input[type=password]')];
    await type(pw!, 'chalk-board');
    await type(again!, 'chalk-board');
    await click(buttonNamed(/Create password/));
    await flush();
    await click(input('input[type=checkbox]'));
    await click(buttonNamed(/Continue into Kiosk/));
    await flush();
    expect(root.querySelector('[role=alert]')!.textContent).toContain('failed to enter macOS kiosk lock');
    expect(call.mock.calls.filter(([cmd]) => cmd === 'kiosk_enable')).toHaveLength(1);
  });
});
