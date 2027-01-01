// @vitest-environment jsdom
// A first-time student sets the tutor up in one tap, and the question they already asked goes out by itself.
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { ChatPane } from '../src/components/ChatPane';
import { useChat } from '../src/hooks/useChat';
import { hardwareModel, provisionTutor } from '../src/lib/engines';
import { tutorModels } from './tutorModels';

const call = vi.hoisted(() => vi.fn());
vi.mock('../src/api', () => ({
  call,
  errorText: (e: unknown) => (e instanceof Error ? e.message : String(e)),
}));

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
    const fresh = tutorModels().map((m) => ({ ...m, installed: false }));
    const pick = hardwareModel(fresh)!;
    expect(pick.displayName).toBe('Gemma 3 · 12B');
    // A tier already on this Mac beats the recommended download.
    expect(hardwareModel(tutorModels())!.displayName).toBe('Qwen 3.5 · 9B');
    const order: string[] = [];
    call.mockImplementation(async (cmd: string) => {
      order.push(cmd);
      return cmd === 'local_engine_download_model' ? pick : { running: true };
    });
    await provisionTutor({ model: pick, installed: false });
    expect(order).toEqual(['local_engine_install', 'local_engine_download_model', 'local_engine_set_active_model', 'local_engine_start']);
  });

  it('the first-run card downloads the chosen tier in one click and shows one bar', async () => {
    const run = vi.fn();
    const onTier = vi.fn();
    const host = document.createElement('div');
    const models = tutorModels().map((m) => ({ ...m, installed: false }));
    const pane = (busy: boolean) => (
      <ChatPane
        chat={{ messages: [], attachments: [], draft: '' } as never}
        aiReady={false}
        tutorName="Tutor"
        activeExplainer={null}
        onOpenExplainer={() => {}}
        onSetupAi={() => {}}
        firstRun={{ models, model: models[1]!, tier: 'balanced', onTier, busy, run, progress: busy ? ({ message: 'org/repo', percent: 42 } as never) : null }}
        thinking={false}
        onThinking={() => {}}
      />
    );
    const button = (text: string) => [...host.querySelectorAll('button')].find((b) => b.textContent === text)!;
    // This Mac is measured first.
    act(() => render(pane(false), host));
    await act(() => new Promise<void>((resolve) => setTimeout(resolve, 0)));
    const card = host.querySelector('.first-run')!;
    expect(card.textContent).toBe(
      'Download your private tutorRuns 100% offline on this Mac · Balanced (~6 GB)Download & StartChoose speed',
    );
    act(() => button('Choose speed').click());
    act(() => host.querySelector<HTMLButtonElement>('[data-tier="fast"]')!.click());
    expect(onTier).toHaveBeenCalledWith('fast');
    expect(run).not.toHaveBeenCalled();
    act(() => button('Download & Start').click());
    expect(run).toHaveBeenCalledTimes(1);
    act(() => render(pane(true), host));
    expect(card.textContent).toBe('Download your private tutorDownloading Balanced Tutor · 42%');
    expect(host.querySelector('[role="progressbar"]')!.getAttribute('aria-valuenow')).toBe('42');

    // When onCancel is wired, FirstRunCard exposes a Cancel button during download.
    const onCancel = vi.fn();
    act(() =>
      render(
        <ChatPane
          chat={{ messages: [], attachments: [], draft: '' } as never}
          aiReady={false}
          tutorName="Tutor"
          activeExplainer={null}
          onOpenExplainer={() => {}}
          onSetupAi={() => {}}
          firstRun={{
            models,
            model: models[1]!,
            tier: 'balanced',
            onTier,
            busy: true,
            run,
            onCancel,
            progress: { stage: 'downloading', message: 'org/repo', percent: 42, bytesDone: 42, bytesTotal: 100, done: false, error: null },
          }}
          thinking={false}
          onThinking={() => {}}
        />,
        host,
      ),
    );
    const cancelBtn = host.querySelector<HTMLButtonElement>('[data-action="cancel-download"]');
    expect(cancelBtn?.textContent).toBe('Cancel');
    act(() => cancelBtn!.click());
    expect(onCancel).toHaveBeenCalledTimes(1);
  });

  it('the composer has one Think chip', () => {
    const onThinking = vi.fn();
    const host = document.createElement('div');
    act(() =>
      render(
        <ChatPane
          chat={{ messages: [], attachments: [], draft: '' } as never}
          aiReady
          tutorName="Tutor"
          activeExplainer={null}
          onOpenExplainer={() => {}}
          thinking={false}
          onThinking={onThinking}
        />,
        host,
      ),
    );
    const chips = [...host.querySelectorAll<HTMLButtonElement>('button')].filter((b) => /think|quick|deep/i.test(b.textContent ?? ''));
    expect(chips.map((b) => b.textContent)).toEqual(['Think']);
    act(() => chips[0]!.click());
    expect(onThinking).toHaveBeenCalledWith(true);
  });

  it('suppresses .chat-empty starter chips while FirstReply is showing', () => {
    const onFirstReply = vi.fn();
    const host = document.createElement('div');
    act(() =>
      render(
        <ChatPane
          chat={{ messages: [], attachments: [], draft: '' } as never}
          aiReady
          tutorName="Tutor"
          activeExplainer={null}
          onOpenExplainer={() => {}}
          onFirstReply={onFirstReply}
          tutorArrived
          thinking={false}
          onThinking={() => {}}
        />,
        host,
      ),
    );
    expect(host.querySelector('.first-reply')).not.toBeNull();
    expect(host.querySelector('.chat-empty')).toBeNull();
  });
});
