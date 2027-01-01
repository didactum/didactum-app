// @vitest-environment jsdom
// Which turn an event, a Stop or a saved reply belongs to, and in what order messages go out.
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { useChat } from '../src/hooks/useChat';
import type { ChatMessage } from '../src/types';

const call = vi.hoisted(() => vi.fn());
vi.mock('../src/api', () => ({
  call,
  errorText: (e: unknown) => (e instanceof Error ? e.message : String(e)),
}));

const message = (id: string, role: string, content: string): ChatMessage => ({
  id, conversationId: 'c1', role, content, reasoning: null, toolCalls: [], attachments: [], createdAt: 1,
});

let root: HTMLDivElement;
let chat: ReturnType<typeof useChat>;
let ready: boolean;
let saved: ChatMessage[];
let answers: Record<string, (args: Record<string, unknown>) => unknown>;

function Probe() {
  chat = useChat('Tutor', ready);
  return null;
}
const draw = () => act(() => void render(<Probe />, root));
const asked = (cmd = 'send_chat_message') => call.mock.calls.filter(([c]) => c === cmd).map(([, args]) => args as Record<string, string>);
const say = (text: string) => act(() => chat.send(text));
const hear = (event: Record<string, unknown>) => act(async () => void chat.handleEvent({ conversation_id: 'c1', ...event }));
const settle = () => act(() => new Promise<void>((resolve) => setTimeout(resolve, 0)));
const waiting = () => chat.queue.map((item) => item.text);

beforeEach(async () => {
  ready = true;
  saved = [message('u0', 'user', 'Teach me waves'), message('a0', 'assistant', 'The reply before.')];
  answers = {
    list_messages: () => [...saved],
    list_conversations: () => [],
    chat_turn_active: () => ({ active: true }),
    stop_chat_generation: () => ({ stopped: false }),
    send_chat_message: ({ content, continueArc }) => {
      if (continueArc) return { continued: true };
      const question = message(`u${saved.length}`, 'user', String(content));
      saved.push(question);
      return { userMessage: question };
    },
  };
  call.mockReset();
  call.mockImplementation(async (cmd: string, args: Record<string, unknown> = {}) => answers[cmd]?.(args) ?? null);
  root = document.body.appendChild(document.createElement('div'));
  await draw();
  await act(() => chat.select('c1'));
});
afterEach(() => {
  render(null, root);
  root.remove();
  vi.useRealTimers();
});

describe('a step the tutor takes by itself', () => {
  // It adds no question, so the conversation still ends in the reply before.
  const begin = async () => {
    await act(async () => void (await chat.continueArc('c1')));
    expect(chat.turn?.status).toBe('thinking');
  };

  it('outlives a resync while the host works on it, and gives way to its own reply', async () => {
    await begin();
    await act(() => chat.resync());
    expect(chat.turn?.status).toBe('thinking');

    // Even a newer reply is not this one's while the host still works.
    saved.push(message('a1', 'assistant', 'The next step.'));
    await act(() => chat.resync());
    expect(chat.turn?.status).toBe('thinking');

    answers.chat_turn_active = () => ({ active: false });
    await act(() => chat.resync());
    expect(chat.turn).toBeUndefined();
    expect(chat.messages.at(-1)?.content).toBe('The next step.');
  });

  it('ends in an error, not in the reply before, when it is gone from the host', async () => {
    await begin();
    answers.chat_turn_active = () => ({ active: false });
    await act(() => chat.resync());
    expect(chat.turn).toMatchObject({ status: 'error', error: expect.stringMatching(/.+/) });
  });

  it.each(['stop', 'error'])('keeps what it wrote after a %s that saved nothing', async (ending) => {
    await begin();
    const { turnId } = chat.turn!;
    await hear({ type: 'text_delta', turn_id: turnId, delta: 'Half a st' });
    if (ending === 'stop') await act(() => chat.stop());
    else await hear({ type: 'error', turn_id: turnId, message: 'model crashed' });
    await settle();
    expect(chat.turn).toMatchObject({ turnId, text: 'Half a st', status: ending === 'stop' ? 'stopped' : 'error' });
  });
});

it('a question whose failure was lost on the way shows the part of the reply that was saved', async () => {
  await say('And light?');
  saved.push(message('a1', 'assistant', 'Light is'));
  answers.chat_turn_active = () => ({ active: false });
  await act(() => chat.resync());
  expect(chat.turn).toBeUndefined();
  expect(chat.messages.map((m) => m.content).slice(-2)).toEqual(['And light?', 'Light is']);
});

describe('events of another turn', () => {
  it('never turn a failure into a success', async () => {
    await say('First');
    const { turnId } = asked()[0]!;
    await hear({ type: 'error', turn_id: turnId, message: 'model crashed' });
    await hear({ type: 'done', turn_id: 'someone-else', message_id: 'x' });
    await hear({ type: 'tool_finished', turn_id: 'someone-else', record: { id: 't', name: 'make', ok: true, summary: '', explainerId: null } });
    // Nor does late work of its own bring it back.
    await hear({ type: 'tool_started', turn_id: turnId, tool_id: 't', name: 'make' });
    expect(chat.turn).toMatchObject({ turnId, status: 'error', error: 'model crashed', tools: [] });
    // Its own, late, still does.
    await hear({ type: 'done', turn_id: turnId, message_id: 'x' });
    expect(chat.turn?.status).not.toBe('error');
  });

  it('open the next turn once this one is over, without its words', async () => {
    await say('First');
    await hear({ type: 'text_delta', turn_id: asked()[0]!.turnId, delta: 'Half' });
    await hear({ type: 'error', turn_id: asked()[0]!.turnId, message: 'model crashed' });
    await hear({ type: 'tool_started', turn_id: 'from-the-phone', tool_id: 't', name: 'make' });
    expect(chat.turn).toMatchObject({ turnId: 'from-the-phone', status: 'streaming', text: '', error: null });
    expect(chat.messages.at(-1)?.content).toBe('Half');
  });

  it('change nothing after a Stop', async () => {
    await say('First');
    const { turnId } = asked()[0]!;
    await act(() => chat.stop());
    expect(asked('stop_chat_generation')).toEqual([{ conversationId: 'c1', turnId }]);
    for (const late of [
      { type: 'tool_started', tool_id: 't', name: 'make' },
      { type: 'drafting', draft_id: 'd', tool: 'make' },
      { type: 'stage_ops', delta: { stageId: 's', ops: [] } },
      { type: 'done', message_id: 'x' },
    ]) {
      await hear({ ...late, turn_id: turnId });
    }
    expect(chat.turn).toMatchObject({ turnId, status: 'stopped', tools: [], stageOps: [] });
    expect(chat.liveStageOps).toEqual([]);
  });
});

it('a turn stopped while the host waits for a model is stopped, not failed, and the next one goes out', async () => {
  let refuse!: (reason: Error) => void;
  answers.stop_chat_generation = () => ({ stopped: true });
  answers.send_chat_message = () => new Promise((_, reject) => (refuse = reject));
  await act(() => void chat.send('First'));
  await say('Second');
  await act(() => void chat.stop());
  await act(async () => refuse(new Error('The reply was stopped.')));
  await settle();
  expect(asked().map((args) => args.content)).toEqual(['First', 'Second']);
  expect(chat.turn).toMatchObject({ turnId: asked()[1]!.turnId, error: null });
});

it('a Stop while a silent turn is about to be asked again asks no model', async () => {
  vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout', 'Date'] });
  await say('First');
  let list!: (messages: ChatMessage[]) => void;
  answers.list_messages = () => new Promise((resolve) => (list = resolve));
  await act(async () => void (await vi.advanceTimersByTimeAsync(15_100)));
  expect(chat.turn?.status).toBe('retrying');
  const answer = list;
  await act(() => void chat.stop());
  await act(async () => {
    answer([...saved]);
    await vi.advanceTimersByTimeAsync(0);
  });
  expect(chat.turn?.status).toBe('stopped');
  expect(asked()).toHaveLength(1);
  // The host knows the silent turn by its first name.
  expect(asked('stop_chat_generation').map((args) => args.turnId)).toContain(asked()[0]!.turnId);
});

describe('messages that wait', () => {
  it('go out in the order they were written after a failure', async () => {
    await say('First');
    await say('Second');
    await hear({ type: 'error', turn_id: asked()[0]!.turnId, message: 'model crashed' });
    expect(waiting()).toEqual(['Second']);
    await say('Third');
    expect(asked().map((args) => args.content)).toEqual(['First', 'Second']);
    expect(waiting()).toEqual(['Third']);
    await hear({ type: 'done', turn_id: asked()[1]!.turnId, message_id: 'x' });
    expect(asked().map((args) => args.content)).toEqual(['First', 'Second', 'Third']);
    expect(waiting()).toEqual([]);
  });

  it('let the failed one be asked again first', async () => {
    answers.send_chat_message = () => Promise.reject(new Error('no model'));
    await act(() => void chat.send('First'));
    await say('Second');
    await settle();
    expect(waiting()).toEqual(['Second']);
    await act(() => chat.retry());
    expect(asked().map((args) => args.content)).toEqual(['First', 'First']);
    expect(waiting()).toEqual(['Second']);
  });

  it('are known from any chat, so that a tutor is woken for them', async () => {
    ready = false;
    await draw();
    await say('Wake up');
    const { turnId } = chat.queue[0]!;
    await act(() => chat.select('c2'));
    expect(chat.queued).toBeNull();
    expect(chat.anyQueuedTurnId).toBe(turnId);

    ready = true;
    await draw();
    expect(asked()[0]).toMatchObject({ conversationId: 'c1', content: 'Wake up' });
    expect(chat.anyQueuedTurnId).toBeNull();
  });
});
