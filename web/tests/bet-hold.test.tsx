// @vitest-environment jsdom
// Verifies rendered bet-hold gating both while streaming (`Live`) and after settling (`Message`).
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { ChatPane } from '../src/components/ChatPane';
import { useChat } from '../src/hooks/useChat';
import type { ChatMessage } from '../src/types';

const call = vi.hoisted(() => vi.fn());
vi.mock('../src/api', () => ({
  call,
  errorText: (e: unknown) => (e instanceof Error ? e.message : String(e)),
}));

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

    // 3. Learner commits on the board (or clicks reveal) -> `revealBetGate` lifts the hold.
    await act(() => {
      settledBtn!.click();
    });

    expect(chatApi.heldBetMessageId).toBeNull();
    expect(root.textContent).toContain('The secret answer is 42.');
    expect(root.querySelector('button.stage-bet-hold')).toBeNull();
  });
});
