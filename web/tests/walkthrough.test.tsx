// @vitest-environment jsdom
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import {
  hasSeenWalkthrough,
  WalkthroughModal,
} from '../src/components/WalkthroughModal';

let root: HTMLDivElement;
let memStore: Map<string, string>;

beforeEach(() => {
  if (!HTMLDialogElement.prototype.showModal) {
    HTMLDialogElement.prototype.showModal = function showModal() {
      this.setAttribute('open', '');
    };
  }
  if (!HTMLDialogElement.prototype.close) {
    HTMLDialogElement.prototype.close = function close() {
      this.removeAttribute('open');
    };
  }
  root = document.createElement('div');
  document.body.appendChild(root);
  memStore = new Map();
  Object.defineProperty(globalThis, 'localStorage', {
    configurable: true,
    value: {
      getItem: (k: string) => memStore.get(k) ?? null,
      setItem: (k: string, v: string) => void memStore.set(k, String(v)),
      removeItem: (k: string) => void memStore.delete(k),
      clear: () => memStore.clear(),
    },
  });
});

afterEach(() => {
  render(null, root);
  root.remove();
});

describe('WalkthroughModal — first-run & on-demand tour', () => {
  it('walks through all 4 steps via Next/Back and keyboard arrows, then marks seen on finish', async () => {
    const onClose = vi.fn();
    const onFinish = vi.fn();

    await act(() => {
      render(
        <WalkthroughModal firstRun needsAiSetup onClose={onClose} onFinish={onFinish} />,
        root,
      );
    });

    expect(hasSeenWalkthrough()).toBe(false);
    expect(root.querySelector('[data-tour-step]')?.getAttribute('data-tour-step')).toBe('studio');
    expect(root.textContent).toContain('Step 1 of 4');

    // Advance with Next button.
    const nextBtn = () => root.querySelector<HTMLButtonElement>('[data-action="tour-next"]');
    await act(() => void nextBtn()!.click());
    expect(root.querySelector('[data-tour-step]')?.getAttribute('data-tour-step')).toBe('local-ai');

    // Advance with ArrowRight keyboard shortcut.
    await act(() => void window.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowRight' })));
    expect(root.querySelector('[data-tour-step]')?.getAttribute('data-tour-step')).toBe('cast');

    // Step back with ArrowLeft.
    await act(() => void window.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowLeft' })));
    expect(root.querySelector('[data-tour-step]')?.getAttribute('data-tour-step')).toBe('local-ai');

    // Jump directly to final step via step dot.
    const dots = [...root.querySelectorAll<HTMLButtonElement>('.tour-dot')];
    expect(dots.length).toBe(4);
    await act(() => void dots[3]!.click());
    expect(root.querySelector('[data-tour-step]')?.getAttribute('data-tour-step')).toBe('kiosk');

    const finishBtn = root.querySelector<HTMLButtonElement>('[data-action="tour-finish"]')!;
    expect(finishBtn.textContent?.trim()).toBe('Set Up Local AI');
    await act(() => void finishBtn.click());

    expect(hasSeenWalkthrough()).toBe(true);
    expect(onFinish).toHaveBeenCalledTimes(1);
    expect(onClose).not.toHaveBeenCalled();
  });

  it('persists seen state immediately on Skip and labels replay finish as Done', async () => {
    const onClose = vi.fn();
    await act(() => {
      render(<WalkthroughModal firstRun={false} onClose={onClose} />, root);
    });

    const skip = root.querySelector<HTMLButtonElement>('.tour-skip')!;
    await act(() => void skip.click());
    expect(hasSeenWalkthrough()).toBe(true);
    expect(onClose).toHaveBeenCalledTimes(1);

    // Re-open on demand and jump to step 4 -> shows Done.
    const onClose2 = vi.fn();
    await act(() => {
      render(<WalkthroughModal firstRun={false} onClose={onClose2} />, root);
    });
    const dots = [...root.querySelectorAll<HTMLButtonElement>('.tour-dot')];
    await act(() => void dots[3]!.click());
    expect(root.querySelector('[data-action="tour-finish"]')?.textContent?.trim()).toBe('Done');
  });
});
