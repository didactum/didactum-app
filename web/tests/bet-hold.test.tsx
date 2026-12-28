// @vitest-environment jsdom
// Verifies rendered bet-hold gating both while streaming (`Live`) and after settling (`Message`).
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { ChatPane } from '../src/components/ChatPane';
import { LiveStageView } from '../src/components/ExplainerStage';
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
let predictionOnStage = true;

function Harness() {
  chatApi = useChat('Tutor', true);
  return (
    <ChatPane
      chat={chatApi}
      aiReady={true}
      tutorName="Tutor"
      activeExplainer={null}
      predictionOnStage={predictionOnStage && chatApi.liveStageOps.length > 0}
      onOpenExplainer={() => {}}
      thinking={false}
      onThinking={() => {}}
    />
  );
}

beforeEach(async () => {
  predictionOnStage = true;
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
  it('never cuts a reply short when its board is not on the Stage, or was taken down', async () => {
    const gate = { stageId: 's1', seq: 1, ir: 1, frame: '', ops: [{ op: 'gate', n: 1, wait: 'guess' }] };
    const text = 'Your lesson is on the way. Where does the mass come from?';
    const stageOps = (delta: Record<string, unknown>, bet_gate: boolean) =>
      chatApi.handleEvent({ type: 'stage_ops', conversation_id: 'c1', delta, bet_gate });

    predictionOnStage = false;
    await act(async () => {
      stageOps(gate, true);
      chatApi.handleEvent({ type: 'text_delta', conversation_id: 'c1', delta: text });
      await new Promise((r) => setTimeout(r, 25));
    });
    expect(root.textContent).toContain('Where does the mass come from?');
    expect(root.querySelector('button.stage-bet-hold')).toBeNull();

    predictionOnStage = true;
    await act(() => void stageOps({ stageId: 's1', seq: 0, ops: [{ op: 'clear' }], dropped: true }, false));
    expect(chatApi.liveStageOps).toEqual([]);
    expect(root.textContent).toContain('Where does the mass come from?');
    expect(root.querySelector('button.stage-bet-hold')).toBeNull();
  });

  it('holds prose past sentence 1 during live stream, persists hold across done settle, and releases on revealBetGate', async () => {
    const fullText = 'Make your prediction on the board first. The secret answer is 42.';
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
    expect(root.textContent).toContain('Make your prediction on the board first.');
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
    expect(root.textContent).toContain('Make your prediction on the board first.');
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
    expect(writeText).toHaveBeenCalledWith('Make your prediction on the board first.');
    expect(writeText).not.toHaveBeenCalledWith(fullText);

    const readBtn = root.querySelector('button.read-aloud') as HTMLButtonElement | null;
    expect(readBtn).not.toBeNull();
    await act(async () => {
      readBtn!.click();
    });
    expect(speakText).toHaveBeenCalledTimes(1);
    expect(speakText.mock.calls[0]?.[0]).toBe('Make your prediction on the board first.');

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

  it('clears rpcStageOps on new tutor stage or conversation switch and applies shorter tutor stage in LiveStageView (Defect M)', async () => {
    const rpcDeltas = [1, 2, 3, 4].map((seq) => ({
      stageId: 'rpc-1',
      seq,
      ir: 1,
      frame: '',
      ops: seq === 1
        ? [{ op: 'scene', title: 'RPC Stage' }, { op: 'put', id: 'r1', label: 'RPC 1' }]
        : [{ op: 'put', id: `r${seq}`, label: `RPC ${seq}` }],
    }));

    // 1. Deliver 4 rpc deltas, then switch conversation -> rpcStageOps cleared.
    await act(() => {
      for (const delta of rpcDeltas) chatApi.handleStageRpcOps?.({ delta });
    });
    expect(chatApi.liveStageOps).toHaveLength(4);
    expect(chatApi.liveStageSource).toBe('rpc');

    await act(async () => {
      await chatApi.select('c2');
    });
    expect(chatApi.liveStageOps).toEqual([]);
    expect(chatApi.liveStageSource).toBe('');

    // 2. Deliver 4 rpc deltas again, then start a 2-delta tutor stage -> rpcStageOps cleared even after turn settles.
    const tutorDeltas = [
      {
        stageId: 'tutor-1',
        seq: 1,
        ir: 1,
        frame: '',
        ops: [{ op: 'scene', title: 'Tutor Stage' }, { op: 'put', id: 't1', label: 'Tutor One' }],
      },
      {
        stageId: 'tutor-1',
        seq: 2,
        ir: 1,
        frame: '',
        ops: [{ op: 'put', id: 't2', label: 'Tutor Two' }],
      },
    ];
    const savedAssistant: ChatMessage = {
      id: 'msg-tutor-stage',
      conversationId: 'c2',
      role: 'assistant',
      content: 'Done.',
      reasoning: null,
      toolCalls: [],
      attachments: [],
      createdAt: 2000,
    };
    call.mockImplementation(async (cmd: string) => {
      if (cmd === 'list_messages') return [savedAssistant];
      if (cmd === 'list_conversations') return [];
      return null;
    });

    await act(() => {
      for (const delta of rpcDeltas) chatApi.handleStageRpcOps?.({ delta });
    });
    expect(chatApi.liveStageOps).toHaveLength(4);

    await act(() => {
      for (const delta of tutorDeltas) {
        chatApi.handleEvent({ type: 'stage_ops', conversation_id: 'c2', delta });
      }
    });
    expect(chatApi.liveStageOps).toEqual(tutorDeltas);
    expect(chatApi.liveStageSource).toBe('turn:c2');

    await act(async () => {
      chatApi.handleEvent({ type: 'done', conversation_id: 'c2', message_id: 'msg-tutor-stage' });
      await new Promise((r) => setTimeout(r, 40));
    });
    // The board outlives its turn (the learner is still answering it), and no stale rpc delta returns.
    expect(chatApi.liveStageOps).toEqual(tutorDeltas);
    expect(chatApi.liveStageSource).toBe('turn:c2');

    // Closing it takes it down.
    await act(() => chatApi.dismissLiveStage?.());
    expect(chatApi.liveStageOps).toEqual([]);
    expect(chatApi.liveStageSource).toBe('');

    // 3. Mounting LiveStageView with 4 rpc deltas then switching to a 2-delta tutor stage applies BOTH tutor deltas.
    const stageHost = document.createElement('div');
    document.body.append(stageHost);
    try {
      await act(async () => {
        render(
          <LiveStageView
            deltas={rpcDeltas}
            sourceKey="rpc"
            focus={false}
            onToggleFocus={() => {}}
            onClose={() => {}}
          />,
          stageHost,
        );
      });
      await vi.waitFor(() => {
        expect(stageHost.querySelector('g.ds-node[data-id="r4"]')?.textContent).toBe('RPC 4');
      });

      await act(async () => {
        render(
          <LiveStageView
            deltas={tutorDeltas}
            sourceKey="turn:c2"
            focus={false}
            onToggleFocus={() => {}}
            onClose={() => {}}
          />,
          stageHost,
        );
      });
      await vi.waitFor(() => {
        expect(stageHost.querySelector('g.ds-node[data-id="t1"]')?.textContent).toBe('Tutor One');
        expect(stageHost.querySelector('g.ds-node[data-id="t2"]')?.textContent).toBe('Tutor Two');
      });
      expect(stageHost.querySelector('g.ds-node[data-id="r1"]')).toBeNull();

      // Appending to the same tutor source keeps the mounted stage append-stable and applies only the new delta.
      const t1Node = stageHost.querySelector('g.ds-node[data-id="t1"]');
      const t3 = { stageId: 'tutor-1', seq: 3, ir: 1, frame: '', ops: [{ op: 'put', id: 't3', label: 'Tutor Three' }] };
      await act(async () => {
        render(
          <LiveStageView
            deltas={[...tutorDeltas, t3]}
            sourceKey="turn:c2"
            focus={false}
            onToggleFocus={() => {}}
            onClose={() => {}}
          />,
          stageHost,
        );
      });
      expect(stageHost.querySelector('g.ds-node[data-id="t3"]')?.textContent).toBe('Tutor Three');
      expect(stageHost.querySelector('g.ds-node[data-id="t1"]')).toBe(t1Node);
    } finally {
      render(null, stageHost);
      stageHost.remove();
    }
  });

  it('clears heldBetMessageId when a lesson opens, when the board closes, when switching chats, or when dismissed mid-stream', async () => {
    const saved: ChatMessage = {
      id: 'msg-hold-clear',
      conversationId: 'c1',
      role: 'assistant',
      content: 'Predict first. Explanation follows.',
      reasoning: null,
      toolCalls: [],
      attachments: [],
      createdAt: 3000,
    };
    call.mockImplementation(async (cmd: string) => {
      if (cmd === 'list_messages') return [saved];
      if (cmd === 'list_conversations') return [];
      return null;
    });

    const emitAndSettle = async () => {
      await act(async () => {
        chatApi.handleEvent({
          type: 'stage_ops',
          conversation_id: 'c1',
          delta: { stageId: 's-clear', seq: 1, ir: 1, frame: '', ops: [{ op: 'gate', n: 1, wait: 'next' }] },
          bet_gate: true,
        });
        chatApi.handleEvent({ type: 'text_delta', conversation_id: 'c1', delta: saved.content });
        chatApi.handleEvent({ type: 'done', conversation_id: 'c1', message_id: saved.id });
        await new Promise((r) => setTimeout(r, 40));
      });
    };

    // 1. Opening a lesson releases the settled stage and clears the hold.
    await emitAndSettle();
    expect(chatApi.heldBetMessageId).toBe(saved.id);
    await act(() => chatApi.releaseSettledStage?.());
    expect(chatApi.heldBetMessageId).toBeNull();
    expect(root.querySelector('button.stage-bet-hold')).toBeNull();

    // 2. Dismissing the live stage clears the hold.
    await emitAndSettle();
    expect(chatApi.heldBetMessageId).toBe(saved.id);
    await act(() => chatApi.dismissLiveStage?.());
    expect(chatApi.heldBetMessageId).toBeNull();

    // 3. Switching away and back clears the stale hold since no live board remains.
    await emitAndSettle();
    expect(chatApi.heldBetMessageId).toBe(saved.id);
    await act(async () => {
      await chatApi.select('c2');
      await chatApi.select('c1');
    });
    expect(chatApi.heldBetMessageId).toBeNull();

    // 4. Dismissing mid-stream prevents settle() from re-arming heldBetMessageId.
    await act(async () => {
      chatApi.handleEvent({
        type: 'stage_ops',
        conversation_id: 'c1',
        delta: { stageId: 's-dismiss', seq: 1, ir: 1, frame: '', ops: [{ op: 'gate', n: 1, wait: 'next' }] },
        bet_gate: true,
      });
      chatApi.handleEvent({ type: 'text_delta', conversation_id: 'c1', delta: saved.content });
      await new Promise((r) => setTimeout(r, 25));
    });
    await act(() => chatApi.dismissLiveStage?.());
    await act(async () => {
      chatApi.handleEvent({ type: 'done', conversation_id: 'c1', message_id: saved.id });
      await new Promise((r) => setTimeout(r, 40));
    });
    expect(chatApi.heldBetMessageId).toBeNull();
  });
});
