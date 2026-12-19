// @vitest-environment jsdom
// Fast streams must render once per frame, and never lose or reorder a character.
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { useChat } from '../src/hooks/useChat';

const call = vi.hoisted(() => vi.fn());
vi.mock('../src/api', () => ({
  call,
  errorText: (e: unknown) => (e instanceof Error ? e.message : String(e)),
}));

let root: HTMLDivElement;
let chat: ReturnType<typeof useChat>;
let renders = 0;
let frames: (FrameRequestCallback | null)[] = [];
const cancelAnimationFrame = vi.fn((handle: number) => {
  frames[handle - 1] = null;
});

function Probe() {
  chat = useChat('Tutor');
  renders++;
  return null;
}

/** Runs the pending animation frames, as the browser would. */
const nextFrame = () =>
  act(() => {
    const due = frames;
    frames = [];
    for (const frame of due) frame?.(performance.now());
  });

/** Lets a separate IPC message arrive: anything the last one scheduled renders first. */
const tick = () => new Promise((resolve) => setTimeout(resolve, 0));

const delta = (type: 'text_delta' | 'thinking_delta', delta: string) => ({ type, conversation_id: 'c1', delta });

beforeEach(async () => {
  frames = [];
  vi.stubGlobal('requestAnimationFrame', (frame: FrameRequestCallback) => frames.push(frame));
  vi.stubGlobal('cancelAnimationFrame', cancelAnimationFrame);
  cancelAnimationFrame.mockClear();
  call.mockReset();
  call.mockResolvedValue([]);
  root = document.createElement('div');
  document.body.append(root);
  await act(() => void render(<Probe />, root));
  await act(() => chat.select('c1'));
});

afterEach(() => {
  render(null, root);
  root.remove();
  vi.unstubAllGlobals();
});

describe('streaming deltas', () => {
  it('a burst within one frame renders once, every character in order', async () => {
    let text = '';
    let thinking = '';
    const before = renders;
    for (let i = 0; i < 25; i++) {
      chat.handleEvent(delta('thinking_delta', `t${i} `));
      chat.handleEvent(delta('text_delta', `w${i} `));
      thinking += `t${i} `;
      text += `w${i} `;
      await tick();
    }
    expect(renders).toBe(before);
    expect(frames).toHaveLength(1);

    await nextFrame();
    expect(renders).toBe(before + 1);
    expect(chat.turn).toMatchObject({ text, thinking, status: 'streaming' });
  });

  it.each([
    ['tool_started', { type: 'tool_started', conversation_id: 'c1', tool_id: 't1', name: 'search' }],
    ['done', { type: 'done', conversation_id: 'c1', message_id: 'm1' }],
    ['error', { type: 'error', conversation_id: 'c1', message: 'the model failed' }],
  ])('%s lands every buffered delta before it applies', async (type, event) => {
    // No turn exists yet: only the buffered deltas open it, so `done`/`error` must see them.
    chat.handleEvent(delta('thinking_delta', 'Let me think. '));
    chat.handleEvent(delta('text_delta', 'The answer '));
    chat.handleEvent(delta('text_delta', 'is 42.'));
    await act(() => void chat.handleEvent(event));

    expect(chat.turn?.thinking).toBe('Let me think. ');
    expect(chat.turn?.text).toBe('The answer is 42.');
    expect(chat.turn?.status).toBe({ tool_started: 'streaming', done: 'done', error: 'error' }[type]);
    if (type === 'tool_started') expect(chat.turn?.tools.map((t) => t.name)).toEqual(['search']);
    expect(cancelAnimationFrame).toHaveBeenCalledTimes(1);
    // The cancelled frame finds nothing left to apply.
    const before = renders;
    await nextFrame();
    expect(renders).toBe(before);
  });

  it('a late delta after the turn was dropped never reopens a streaming turn', async () => {
    chat.handleEvent(delta('text_delta', 'partial'));
    await nextFrame();
    expect(chat.turn?.status).toBe('streaming');

    await act(() => chat.remove('c1'));
    chat.handleEvent(delta('text_delta', 'late'));
    chat.handleEvent(delta('thinking_delta', 'late'));
    await nextFrame();
    await act(() => chat.select('c1'));
    expect(chat.turn).toBeUndefined();
  });

  it('unmounting cancels a pending frame', () => {
    chat.handleEvent(delta('text_delta', 'half a sen'));
    render(null, root);
    expect(cancelAnimationFrame).toHaveBeenCalledTimes(1);
  });
});

describe('1-slot follow-up queue', () => {
  const startStreaming = async () => {
    chat.handleEvent(delta('text_delta', 'Streaming answer'));
    await nextFrame();
    expect(chat.turn?.status).toBe('streaming');
  };

  it('queues (replacing previous), supports cancel, and auto-dispatches on done or stopped', async () => {
    call.mockImplementation(async (cmd: string) => {
      if (cmd === 'send_chat_message') {
        return {
          userMessage: {
            id: 'u-queued',
            conversationId: 'c1',
            role: 'user',
            content: 'final follow-up',
            reasoning: null,
            toolCalls: [],
            attachments: [],
            createdAt: 1,
          },
        };
      }
      if (cmd === 'stop_chat_generation') return { stopped: false };
      return [];
    });

    await startStreaming();
    await act(async () => {
      chat.setDraft('first follow-up');
      await chat.send('first follow-up', { fromComposer: true });
    });
    expect(chat.queued?.text).toBe('first follow-up');
    expect(chat.draft).toBe('');
    expect(call).not.toHaveBeenCalledWith('send_chat_message', expect.anything());

    // Replacing the 1-slot queue keeps only the newest follow-up.
    await act(async () => {
      await chat.send('replaced follow-up', { fromComposer: true });
    });
    expect(chat.queued?.text).toBe('replaced follow-up');

    // Cancelling drops the queued prompt.
    await act(() => chat.cancelQueued());
    expect(chat.queued).toBeNull();

    // Queue a prompt and finish with `done` -> auto-dispatches immediately on c1.
    await act(async () => {
      await chat.send('final follow-up', { activeExplainerId: 'e1', fromComposer: true });
    });
    expect(chat.queued?.text).toBe('final follow-up');

    await act(() => void chat.handleEvent({ type: 'done', conversation_id: 'c1', message_id: 'm1' }));
    expect(chat.queued).toBeNull();
    expect(call).toHaveBeenCalledWith(
      'send_chat_message',
      expect.objectContaining({ conversationId: 'c1', content: 'final follow-up', activeExplainerId: 'e1' }),
    );

    // Stopping a streaming turn also auto-dispatches a queued follow-up.
    call.mockClear();
    await act(async () => {
      await chat.send('after stop', { fromComposer: true });
    });
    expect(chat.queued?.text).toBe('after stop');
    await act(() => chat.stop());
    expect(chat.queued).toBeNull();
    expect(call).toHaveBeenCalledWith(
      'send_chat_message',
      expect.objectContaining({ conversationId: 'c1', content: 'after stop' }),
    );
  });

  it('never auto-dispatches queued follow-up on error, conversation switch, or delete', async () => {
    await startStreaming();
    await act(async () => {
      await chat.send('do not send on error', { fromComposer: true });
    });
    await act(() => void chat.handleEvent({ type: 'error', conversation_id: 'c1', message: 'model crashed' }));
    expect(chat.queued).toBeNull();
    expect(call).not.toHaveBeenCalledWith('send_chat_message', expect.anything());

    // Conversation switch clears queued follow-up.
    await act(async () => {
      await chat.select('c2');
    });
    chat.handleEvent({ type: 'text_delta', conversation_id: 'c2', delta: 'hi' });
    await nextFrame();
    await act(async () => {
      await chat.send('do not leak across chats', { fromComposer: true });
    });
    expect(chat.queued?.text).toBe('do not leak across chats');
    await act(async () => {
      await chat.select('c1');
    });
    expect(chat.queued).toBeNull();
    await act(() => void chat.handleEvent({ type: 'done', conversation_id: 'c2', message_id: 'm2' }));
    expect(call).not.toHaveBeenCalledWith('send_chat_message', expect.anything());

    // Deleting a conversation clears queued follow-up.
    await act(async () => {
      await chat.select('c3');
    });
    chat.handleEvent({ type: 'text_delta', conversation_id: 'c3', delta: 'hi' });
    await nextFrame();
    await act(async () => {
      await chat.send('do not send on delete', { fromComposer: true });
    });
    await act(async () => {
      await chat.remove('c3');
    });
    expect(chat.queued).toBeNull();
    expect(call).not.toHaveBeenCalledWith('send_chat_message', expect.anything());
  });
});

describe('resync after dropped events', () => {
  it('swaps a turn whose reply the backend already persisted for that reply', async () => {
    chat.handleEvent(delta('text_delta', 'partial'));
    await tick();
    await nextFrame();
    expect(chat.turn).toBeDefined();
    const reply = [{ id: 'm', conversationId: 'c1', role: 'assistant', content: 'full', reasoning: null, toolCalls: [], attachments: [], createdAt: 0 }];
    call.mockResolvedValue(reply);
    await act(() => chat.resync());
    expect(chat.turn).toBeUndefined();
    expect(chat.messages).toEqual(reply);
  });
});
