// @vitest-environment jsdom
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

let root: HTMLDivElement;
let chat: ReturnType<typeof useChat>;

function Probe() {
  chat = useChat('Tutor', true);
  return null;
}

const initialMessages: ChatMessage[] = [
  {
    id: 'm-user-1',
    conversationId: 'c1',
    role: 'user',
    content: 'Teach me quadratic equations',
    reasoning: null,
    toolCalls: [],
    attachments: [],
    createdAt: 100,
  },
  {
    id: 'm-asst-1',
    conversationId: 'c1',
    role: 'assistant',
    content: 'Try this quiz first.',
    reasoning: null,
    toolCalls: [],
    attachments: [],
    createdAt: 101,
  },
];

beforeEach(async () => {
  call.mockReset();
  call.mockImplementation(async (cmd: string) => {
    if (cmd === 'list_messages') return [...initialMessages];
    if (cmd === 'list_conversations') return [];
    return null;
  });
  root = document.createElement('div');
  document.body.append(root);
  await act(() => void render(<Probe />, root));
  await act(() => chat.select('c1'));
});

afterEach(() => {
  render(null, root);
  root.remove();
});

describe('arc continuation', () => {
  it('test_continue_arc_adds_no_learner_message', async () => {
    // 1. Refused continuation (`{ continued: false }`) opens no turn and adds no message.
    call.mockImplementation(async (cmd: string) => {
      if (cmd === 'send_chat_message') return { continued: false };
      if (cmd === 'list_messages') return [...initialMessages];
      return [];
    });

    let refused = true;
    await act(async () => {
      refused = await chat.continueArc('c1', 'exp-quiz');
    });
    expect(refused).toBe(false);
    expect(chat.turn).toBeUndefined();
    expect(chat.messages).toHaveLength(2);
    expect(chat.messages.filter((m) => m.role === 'user')).toHaveLength(1);

    // 2. Accepted continuation (`{ continued: true }`) sends continueArc: true with empty content,
    //    adds zero optimistic learner messages, opens a turn, and settles with only the tutor reply.
    const sendCalls: Array<Record<string, unknown>> = [];
    const persistedMessages: ChatMessage[] = [
      ...initialMessages,
      {
        id: 'm-asst-2',
        conversationId: 'c1',
        role: 'assistant',
        content: 'Next step: flashcards for completing the square.',
        reasoning: null,
        toolCalls: [],
        attachments: [],
        createdAt: 102,
      },
    ];
    call.mockImplementation(async (cmd: string, args: Record<string, unknown> = {}) => {
      if (cmd === 'send_chat_message') {
        sendCalls.push(args);
        return { continued: true };
      }
      if (cmd === 'list_messages') return persistedMessages;
      return [];
    });

    let continued = false;
    await act(async () => {
      continued = await chat.continueArc('c1', 'exp-quiz');
    });
    expect(continued).toBe(true);
    expect(sendCalls).toEqual([
      {
        conversationId: 'c1',
        turnId: expect.any(String),
        content: '',
        continueArc: true,
        activeExplainerId: 'exp-quiz',
      },
    ]);
    expect(chat.turn?.status).toBe('thinking');
    expect(chat.messages).toHaveLength(2);
    expect(chat.messages.filter((m) => m.role === 'user')).toHaveLength(1);

    await act(async () => {
      chat.handleEvent({
        type: 'text_delta',
        conversation_id: 'c1',
        delta: 'Next step: flashcards for completing the square.',
      });
      chat.handleEvent({
        type: 'done',
        conversation_id: 'c1',
        message_id: 'm-asst-2',
      });
      await new Promise((r) => setTimeout(r, 25));
    });

    expect(chat.turn).toBeUndefined();
    expect(chat.messages).toHaveLength(3);
    expect(chat.messages.filter((m) => m.role === 'user')).toHaveLength(1);
    expect(chat.messages[2]).toMatchObject({
      id: 'm-asst-2',
      role: 'assistant',
      content: 'Next step: flashcards for completing the square.',
    });
  });
});
