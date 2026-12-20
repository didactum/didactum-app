// @vitest-environment jsdom
// Verifies rendered bet-hold gating both while streaming (`Live`) and after settling (`Message`).
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { ChatPane } from '../src/components/ChatPane';
import { useChat } from '../src/hooks/useChat';
import type { ChatMessage } from '../src/types';

const call = vi.hoisted(() => vi.fn());
const speakText = vi.hoisted(() => vi.fn(async (_text: string, _opts?: unknown) => true));
vi.mock('../src/api', () => ({
  call,
  errorText: (e: unknown) => (e instanceof Error ? e.message : String(e)),
}));
vi.mock('../src/lib/speech', async (importOriginal) => {
  const actual = await importOriginal<typeof import('../src/lib/speech')>();
  return {
    ...actual,
    speakText,
  };
});

let root: HTMLDivElement;
let chatApi: ReturnType<typeof useChat>;

function Harness() {
  chatApi = useChat('Tutor', true);
  return (
    <ChatPane
      chat={chatApi}
      aiReady={true}
      tutorName="Tutor"
      activeExplainer={null}
      onOpenExplainer={() => {}}
      thinking={false}
      onThinking={() => {}}
    />
  );
}

beforeEach(async () => {
  call.mockReset();
  speakText.mockReset();
  speakText.mockResolvedValue(true);
  call.mockResolvedValue([]);
  root = document.createElement('div');
  document.body.append(root);
  await act(() => void render(<Harness />, root));
  await act(() => chatApi.select('c1'));
});

afterEach(() => {
  render(null, root);
  root.remove();
});

describe('ChatPane bet-hold gating', () => {
  it('holds prose past sentence 1 during live stream, persists hold across done settle, and releases on revealBetGate', async () => {
    const fullText = 'Make your bet on the board first. The secret answer is 42.';
    const savedAssistant: ChatMessage = {
      id: 'msg-assistant-1',
      conversationId: 'c1',
      role: 'assistant',
      content: fullText,
      reasoning: null,
      toolCalls: [],
      attachments: [],
      createdAt: 1000,
    };

    call.mockImplementation(async (cmd: string) => {
      if (cmd === 'list_messages') return [savedAssistant];
      if (cmd === 'list_conversations') return [];
      return null;
    });

    // 1. Live turn receives betGate stage_ops + multi-sentence text.
    //    Kills mutant `holdActive = false` in `ChatPane.tsx` `Live`!
    await act(async () => {
      chatApi.handleEvent({
        type: 'stage_ops',
        conversation_id: 'c1',
        delta: { stageId: 's1', seq: 1, ir: 1, frame: '', ops: [{ op: 'gate', n: 1, wait: 'bet' }] },
        bet_gate: true,
      });
      chatApi.handleEvent({
        type: 'text_delta',
        conversation_id: 'c1',
        delta: fullText,
      });
      await new Promise((r) => setTimeout(r, 25));
    });

    expect(chatApi.turn?.status).toBe('streaming');
    expect(root.textContent).toContain('Make your bet on the board first.');
    expect(root.textContent).not.toContain('The secret answer is 42.');
    const liveBtn = root.querySelector('button.stage-bet-hold');
    expect(liveBtn).not.toBeNull();

    // 2. Stream ends (`done`) and `settle()` drops `turn` and renders the saved `Message`.
    //    Hold MUST persist on the settled message until `revealBetGate` fires (Defect #3)!
    await act(async () => {
      chatApi.handleEvent({
        type: 'done',
        conversation_id: 'c1',
        message_id: 'msg-assistant-1',
      });
      await new Promise((r) => setTimeout(r, 40));
    });

    expect(chatApi.turn).toBeUndefined();
    expect(chatApi.messages).toHaveLength(1);
    expect(chatApi.heldBetMessageId).toBe('msg-assistant-1');
    expect(root.textContent).toContain('Make your bet on the board first.');
    expect(root.textContent).not.toContain('The secret answer is 42.');
    const settledBtn = root.querySelector('button.stage-bet-hold') as HTMLButtonElement | null;
    expect(settledBtn).not.toBeNull();

    // 2b. Copy & Read-Aloud on the held settled message MUST be scoped to visible prose only
    //     (kills both Mutant #3 survivors in `ChatPane.tsx:287-288`).
    const writeText = vi.fn(async () => {});
    Object.defineProperty(navigator, 'clipboard', {
      configurable: true,
      value: { writeText },
    });
    const copyBtn = root.querySelector('button.msg-copy') as HTMLButtonElement | null;
    expect(copyBtn).not.toBeNull();
    await act(async () => {
      copyBtn!.click();
    });
    expect(writeText).toHaveBeenCalledWith('Make your bet on the board first.');
    expect(writeText).not.toHaveBeenCalledWith(fullText);

    const readBtn = root.querySelector('button.read-aloud') as HTMLButtonElement | null;
    expect(readBtn).not.toBeNull();
    await act(async () => {
      readBtn!.click();
    });
    expect(speakText).toHaveBeenCalledTimes(1);
    expect(speakText.mock.calls[0]?.[0]).toBe('Make your bet on the board first.');

    // 3. Learner commits on the board (or clicks reveal) -> `revealBetGate` lifts the hold.
    await act(() => {
      settledBtn!.click();
    });

    expect(chatApi.heldBetMessageId).toBeNull();
    expect(root.textContent).toContain('The secret answer is 42.');
    expect(root.querySelector('button.stage-bet-hold')).toBeNull();
  });

  it('delivers attached stage_rpc ops without opening a streaming chat turn so send() dispatches immediately (Defect B)', async () => {
    const rpcDelta = {
      stageId: 's1',
      seq: 1,
      ir: 1,
      frame: '',
      ops: [{ op: 'scene', title: 'Pendulum' }, { op: 'put', id: 'bob', label: 'Bob' }],
    };

    call.mockImplementation(async (cmd: string) => {
      if (cmd === 'send_chat_message') return { ok: true };
      if (cmd === 'list_messages') return [];
      if (cmd === 'list_conversations') return [];
      return null;
    });

    // External `stage_rpc` ops arrive via dedicated non-turn path.
    await act(() => {
      chatApi.handleStageRpcOps?.({ delta: rpcDelta, betGate: true });
    });

    // Stage viewer receives the delta, while chat turn stays completely idle (NOT aria-busy).
    expect(chatApi.liveStageOps).toEqual([rpcDelta]);
    expect(chatApi.turn).toBeUndefined();
    expect(root.querySelector('[aria-busy="true"]')).toBeNull();

    // Next user message dispatches immediately to backend instead of being parked in `queued`.
    await act(async () => {
      await chatApi.send('What is a pendulum?');
    });

    expect(chatApi.queued).toBeNull();
    expect(call).toHaveBeenCalledWith(
      'send_chat_message',
      expect.objectContaining({ conversationId: 'c1', content: 'What is a pendulum?' }),
    );
  });
});
