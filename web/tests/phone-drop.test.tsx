// @vitest-environment jsdom
// Verifies the minimal Attach popover ("Choose files…" | "From phone") and Exam Kiosk fallback.
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { afterEach, describe, expect, it, vi } from 'vitest';

const { startPhoneDrop, stopPhoneDrop } = vi.hoisted(() => ({
  startPhoneDrop: vi.fn(),
  stopPhoneDrop: vi.fn().mockResolvedValue({ ok: true }),
}));

vi.mock('../src/api', async (orig) => {
  const actual = await orig<typeof import('../src/api')>();
  return {
    ...actual,
    startPhoneDrop,
    stopPhoneDrop,
  };
});

import { ChatPane } from '../src/components/ChatPane';

const baseChat = () => ({
  activeId: 'conv-1',
  messages: [],
  attachments: [],
  draft: '',
  setDraft: vi.fn(),
  addFiles: vi.fn(),
  removeAttachment: vi.fn(),
  send: vi.fn(),
  retry: vi.fn(),
  stop: vi.fn(),
});

afterEach(() => {
  startPhoneDrop.mockReset();
  stopPhoneDrop.mockClear();
  document.body.innerHTML = '';
});

describe('Attach popover (file picker & phone drop)', () => {
  it('opens a compact Choose files / From phone menu, shows the QR code, and stops on Escape', async () => {
    startPhoneDrop.mockResolvedValue({
      url: 'http://127.0.0.1:54321/d/abc123',
      qrSvg: '<svg data-testid="phone-qr"></svg>',
      token: 'abc123',
    });

    const root = document.createElement('div');
    document.body.appendChild(root);
    act(() =>
      render(
        <ChatPane
          chat={baseChat() as never}
          aiReady
          tutorName="Tutor"
          activeExplainer={null}
          onOpenExplainer={() => {}}
          thinking={false}
          onThinking={() => {}}
          phoneAttachAllowed
        />,
        root,
      ),
    );

    const attachBtn = Array.from(root.querySelectorAll('button')).find((b) => b.textContent?.includes('Attach'))!;
    expect(attachBtn).toBeTruthy();

    // Open menu
    act(() => attachBtn.click());
    const items = Array.from(root.querySelectorAll('[role="menuitem"]'));
    expect(items.map((el) => el.textContent?.trim())).toEqual(['Choose files…', 'From phone']);

    // Click "From phone" -> renders compact QR popover
    await act(async () => {
      (items[1] as HTMLButtonElement).click();
      await Promise.resolve();
    });
    expect(startPhoneDrop).toHaveBeenCalledWith('conv-1');
    expect(root.querySelector('[data-testid="phone-qr"]')).not.toBeNull();
    expect(root.querySelector('.attach-qr-url')?.textContent).toBe('http://127.0.0.1:54321/d/abc123');

    // Escape closes popover and stops the ephemeral LAN listener
    act(() => {
      document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
    });
    expect(root.querySelector('.attach-popover')).toBeNull();
    expect(stopPhoneDrop).toHaveBeenCalledTimes(1);
  });

  it('skips the phone menu in Exam Kiosk Mode and invokes the file picker directly', () => {
    const root = document.createElement('div');
    document.body.appendChild(root);
    act(() =>
      render(
        <ChatPane
          chat={baseChat() as never}
          aiReady
          tutorName="Tutor"
          activeExplainer={null}
          onOpenExplainer={() => {}}
          thinking={false}
          onThinking={() => {}}
          phoneAttachAllowed={false}
        />,
        root,
      ),
    );

    const fileInput = root.querySelector<HTMLInputElement>('input[type="file"]')!;
    const clickSpy = vi.spyOn(fileInput, 'click');
    const attachBtn = Array.from(root.querySelectorAll('button')).find((b) => b.textContent?.includes('Attach'))!;

    act(() => attachBtn.click());
    expect(clickSpy).toHaveBeenCalledTimes(1);
    expect(root.querySelector('.attach-popover')).toBeNull();
  });
});
