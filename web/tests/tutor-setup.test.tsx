// @vitest-environment jsdom
// A first-time student sets the tutor up in one tap, and the question they already asked goes out by itself.
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { ChatPane } from '../src/components/ChatPane';
import { useChat } from '../src/hooks/useChat';
import { hardwareModel, provisionTutor } from '../src/lib/engines';
import type { ModelCatalogItem } from '../src/types';

const call = vi.hoisted(() => vi.fn());
vi.mock('../src/api', () => ({
  call,
  errorText: (e: unknown) => (e instanceof Error ? e.message : String(e)),
}));

const model = (over: Partial<ModelCatalogItem>): ModelCatalogItem => ({
  id: 'm', displayName: 'M', repoId: 'org/m', family: 'f', shortName: 'M', familyLabel: '', shortOfRam: false, sizeGb: 2, minRamGb: 8,
  supportsVision: false, recommendedForHost: false, fitLabel: '', installed: false, localPath: null, ...over,
});

let root: HTMLDivElement;
let chat: ReturnType<typeof useChat>;
let ready = false;
function Probe() {
  chat = useChat('Tutor', ready);
  return null;
}

beforeEach(async () => {
  call.mockReset();
  call.mockImplementation(async (cmd: string) => (cmd === 'send_chat_message' ? { userMessage: { id: 'u' } } : []));
  ready = false;
  root = document.createElement('div');
  document.body.append(root);
  await act(() => void render(<Probe />, root));
  await act(() => chat.select('c1'));
});
afterEach(() => {
  render(null, root);
  root.remove();
});

describe('staged turn', () => {
  it('waits in the queued chip while no tutor runs, then sends once when it is ready', async () => {
    await act(() => chat.send('what is a limit?', { activeExplainerId: null }));
    expect(chat.queued?.text).toBe('what is a limit?');
    expect(call).not.toHaveBeenCalledWith('send_chat_message', expect.anything());

    ready = true;
    await act(() => void render(<Probe />, root));
    expect(call.mock.calls.filter(([c]) => c === 'send_chat_message')).toHaveLength(1);
    expect(call).toHaveBeenCalledWith('send_chat_message', expect.objectContaining({ content: 'what is a limit?' }));
    expect(chat.queued).toBeNull();
  });
});

describe('one-tap setup', () => {
  it('chains install, download, activate, start in order for the host-matched model', async () => {
    const pick = hardwareModel([model({ id: 'a' }), model({ id: 'b', recommendedForHost: true })])!;
    expect(pick.id).toBe('b');
    const order: string[] = [];
    call.mockImplementation(async (cmd: string) => {
      order.push(cmd);
      return cmd === 'omlx_download_model' ? pick : { running: true };
    });
    await provisionTutor({ model: pick, installed: false });
    expect(order).toEqual(['omlx_install', 'omlx_download_model', 'omlx_set_active_model', 'omlx_start']);
  });

  it('the setup bar starts it with one click and shows the live progress', () => {
    const run = vi.fn();
    const host = document.createElement('div');
    const pane = (busy: boolean) => (
      <ChatPane
        chat={{ messages: [], attachments: [], draft: '' } as never}
        aiReady={false}
        tutorName="Tutor"
        activeExplainer={null}
        onOpenExplainer={() => {}}
        onSetupAi={() => {}}
        oneTap={{ model: 'Qwen', busy, run, progress: busy ? ({ message: 'Downloading', percent: 40 } as never) : null }}
        thinking={false}
        onThinking={() => {}}
      />
    );
    act(() => render(pane(false), host));
    host.querySelector<HTMLButtonElement>('.notice.setup')!.click();
    expect(run).toHaveBeenCalledTimes(1);
    act(() => render(pane(true), host));
    expect(host.querySelector('.notice.setup')!.textContent).toContain('Downloading');
    expect(host.querySelector('[role="progressbar"]')!.getAttribute('aria-valuenow')).toBe('40');
  });
});
