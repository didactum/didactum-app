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

describe('messages sent while a reply is running', () => {
  const sent = () => call.mock.calls.filter(([cmd]) => cmd === 'send_chat_message').map(([, args]) => args as Record<string, string>);
  const say = (text: string) => act(() => chat.send(text, { fromComposer: true }));
  const end = (id = 'c1') => act(() => void chat.handleEvent({ type: 'done', conversation_id: id, message_id: 'm' }));
  const waiting = () => chat.queue.map((item) => item.text);
  const startStreaming = async (id = 'c1') => {
    chat.handleEvent({ type: 'text_delta', conversation_id: id, delta: 'Streaming answer' });
    await nextFrame();
    expect(chat.turn?.status).toBe('streaming');
  };

  it('wait in order, go out one reply at a time, and can be taken back', async () => {
    call.mockImplementation(async (cmd: string) => (cmd === 'stop_chat_generation' ? { stopped: false } : []));
    await startStreaming();
    for (const text of ['one', 'mistake', 'two', 'three']) await say(text);
    expect(waiting()).toEqual(['one', 'mistake', 'two', 'three']);
    await act(() => chat.cancelQueued(chat.queue[1]!.turnId));
    expect(sent()).toEqual([]);

    await end();
    expect(sent().map((args) => args.content)).toEqual(['one']);
    expect(waiting()).toEqual(['two', 'three']);
    await end();
    expect(sent().map((args) => args.content)).toEqual(['one', 'two']);
    // Stopping a reply moves on to the next message too.
    await act(() => chat.stop());
    expect(sent().map((args) => args.content)).toEqual(['one', 'two', 'three']);
    expect(waiting()).toEqual([]);
  });

  it('stay with their own chat, wait out an error, and go with a deleted chat', async () => {
    await startStreaming();
    await say('after the error');
    await act(() => void chat.handleEvent({ type: 'error', conversation_id: 'c1', message: 'model crashed' }));
    expect(waiting()).toEqual(['after the error']);

    await act(() => chat.select('c2'));
    expect(waiting()).toEqual([]);
    await startStreaming('c2');
    await say('for the second chat');
    await act(() => chat.remove('c2'));
    await act(() => chat.select('c1'));
    expect(waiting()).toEqual(['after the error']);
    expect(sent()).toEqual([]);
  });

  it('are not ended by late news of the turn before', async () => {
    await say('first');
    const [first] = sent();
    chat.handleEvent({ type: 'text_delta', conversation_id: 'c1', turn_id: first!.turnId, delta: 'An answer' });
    await say('second');
    await act(() => void chat.handleEvent({ type: 'done', conversation_id: 'c1', turn_id: first!.turnId, message_id: 'm' }));
    const second = sent()[1]!;
    expect(second.turnId).not.toBe(first!.turnId);

    for (const late of [
      { type: 'text_delta', delta: 'stale' },
      { type: 'done', message_id: 'm' },
      { type: 'error', message: 'stale' },
    ]) {
      await act(() => void chat.handleEvent({ ...late, conversation_id: 'c1', turn_id: first!.turnId }));
    }
    expect(chat.turn).toMatchObject({ turnId: second.turnId, status: 'thinking', text: '', error: null });
  });
});

describe('a model that says nothing', () => {
  afterEach(() => {
    vi.useRealTimers();
  });

  it('is asked once more, then the turn ends in an error that can be retried', async () => {
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout', 'Date'] });
    const file = { id: 'a1', filename: 'notes.pdf' } as never;
    const asked = () => call.mock.calls.filter(([cmd]) => cmd === 'send_chat_message').map(([, args]) => args);
    call.mockImplementation(async (cmd: string, args?: Record<string, unknown>) =>
      cmd === 'send_chat_message'
        ? { userMessage: { id: 'u1', conversationId: 'c1', role: 'user', content: args!.content, reasoning: null, toolCalls: [], attachments: [file], createdAt: 1 } }
        : [],
    );
    const pass = (ms: number) => act(async () => void (await vi.advanceTimersByTimeAsync(ms)));

    await act(() => chat.send('hello?', { attach: [file] }));
    await pass(15_100);
    expect(chat.turn?.status).toBe('retrying');
    expect(asked()).toHaveLength(2);
    // The same question, not a second one.
    expect(asked()[1]).toMatchObject({ content: 'hello?', retryOf: 'u1', attachmentIds: ['a1'] });
    expect(asked()[1]!.turnId).not.toBe(asked()[0]!.turnId);

    await pass(15_100);
    expect(asked()).toHaveLength(2);
    expect(chat.turn).toMatchObject({ status: 'error', error: expect.stringMatching(/.+/) });

    await act(() => chat.retry());
    expect(asked()[2]).toMatchObject({ content: 'hello?', attachmentIds: ['a1'] });
    expect(chat.messages.filter((m) => m.role === 'user')).toHaveLength(1);

    // Cut off partway: what was written stays.
    chat.handleEvent({ type: 'text_delta', conversation_id: 'c1', turn_id: asked()[2]!.turnId, delta: 'Half an ans' });
    await nextFrame();
    await pass(20_100);
    expect(chat.turn).toMatchObject({ status: 'error', text: 'Half an ans' });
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
