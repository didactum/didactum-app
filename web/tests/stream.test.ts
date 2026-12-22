import { describe, expect, it } from 'vitest';
import { cleanStagePulse } from '../src/channel';
import { newTurn, normalizeTutorEvent, reduceTurn, splitBetHold } from '../src/lib/stream';

// Captured from serde_json on protocol::TutorStreamEvent: variant names are renamed,
// field names are not. Reading `conversationId` only would drop every reply silently.
const WIRE = [
  '{"type":"text_delta","conversation_id":"c1","delta":"Hi"}',
  '{"type":"tool_started","conversation_id":"c1","tool_id":"t1","name":"make","kind":"quiz"}',
  '{"type":"tool_finished","conversation_id":"c1","record":{"id":"t1","name":"make","summary":"Created quiz","explainerId":"e1","ok":true}}',
  '{"type":"done","conversation_id":"c1","message_id":"m1"}',
];

describe('tutor stream', () => {
  it('builds the live reply from the events the backend serializes', () => {
    const events = WIRE.map((line) => normalizeTutorEvent(JSON.parse(line))!);
    expect(events.map((e) => e.conversationId)).toEqual(['c1', 'c1', 'c1', 'c1']);
    const turn = events.reduce(reduceTurn, newTurn());
    expect(turn).toMatchObject({ text: 'Hi', status: 'done' });
    expect(turn.tools).toEqual([
      { id: 't1', name: 'make', kind: 'quiz', summary: 'Created quiz', explainerId: 'e1', ok: true, running: false },
    ]);
  });

  it('normalizes stage_ops bet_gate, holds prose beyond sentence 1, and filters stage_pulse', () => {
    const ev = normalizeTutorEvent({
      type: 'stage_ops',
      conversation_id: 'c2',
      delta: { stageId: 's1', seq: 1, ir: 1, frame: '', ops: [{ op: 'gate', n: 1, wait: 'bet' }] },
      bet_gate: true,
    })!;
    const turnWithText = reduceTurn(
      reduceTurn(newTurn(), ev),
      normalizeTutorEvent({
        type: 'text_delta',
        conversation_id: 'c2',
        delta: 'Tap the lie on the board.',
      })!,
    );
    expect(turnWithText.stageOps).toHaveLength(1);
    expect(turnWithText.betGateActive).toBe(true);
    expect(turnWithText.text).toBe('Tap the lie on the board.');
    const cleared = reduceTurn(
      turnWithText,
      normalizeTutorEvent({
        type: 'stage_ops',
        conversation_id: 'c2',
        delta: { stageId: 's1', seq: 0, ir: 1, frame: '', ops: [{ op: 'clear' }], refused: true },
        bet_gate: false,
      })!,
    );
    expect(cleared.stageOps).toEqual([]);
    expect(cleared.betGateActive).toBe(false);
    expect(cleared.text).toBe('');
    expect(splitBetHold('Make your guess first. The answer is 50.7%.')).toEqual({
      first: 'Make your guess first.',
      rest: 'The answer is 50.7%.',
    });
    expect(splitBetHold('先猜一下。答案是50.7%。')).toEqual({
      first: '先猜一下。',
      rest: '答案是50.7%。',
    });
    expect(cleanStagePulse({ kind: 'heavy', target: 'bob' })).toEqual({ kind: 'heavy', target: 'bob' });
    expect(cleanStagePulse({ kind: 'vibrate_raw_500ms' })).toBeNull();
  });

  it("a draft becomes the tool's own pill", () => {
    let turn = newTurn();
    turn = reduceTurn(
      turn,
      normalizeTutorEvent({
        type: 'drafting',
        conversation_id: 'c1',
        draft_id: 'd1',
        tool: 'create_explainer',
        title: 'Wave Optics',
        outline: ['Interference'],
        items: 0,
      })!,
    );
    expect(turn.draft).toEqual({
      id: 'd1',
      tool: 'create_explainer',
      kind: undefined,
      title: 'Wave Optics',
      outline: ['Interference'],
      items: 0,
    });
    expect(turn.tools).toEqual([
      { id: 'draft:d1', name: 'create_explainer', running: true, ok: true, summary: '', explainerId: null },
    ]);

    turn = reduceTurn(
      turn,
      normalizeTutorEvent({
        type: 'tool_started',
        conversation_id: 'c1',
        tool_id: 't1',
        name: 'create_explainer',
      })!,
    );
    expect(turn.tools).toEqual([
      { id: 't1', name: 'create_explainer', running: true, ok: true, summary: '', explainerId: null },
    ]);

    turn = reduceTurn(
      turn,
      normalizeTutorEvent({
        type: 'tool_finished',
        conversation_id: 'c1',
        record: { id: 't1', name: 'create_explainer', summary: 'Built Wave Optics', explainerId: 'e1', ok: true },
      })!,
    );
    expect(turn.draft).toBeNull();
    expect(turn.tools).toEqual([
      { id: 't1', name: 'create_explainer', summary: 'Built Wave Optics', explainerId: 'e1', ok: true, running: false },
    ]);

    // A started `make` tool keeps its `kind` and still takes over its draft row.
    let makeTurn = reduceTurn(
      newTurn(),
      normalizeTutorEvent({
        type: 'drafting',
        conversation_id: 'c1',
        draft_id: 'd-nb',
        tool: 'make',
        kind: 'notebook',
        title: 'Completing the Square',
        outline: ['Worked example'],
        items: 1,
      })!,
    );
    expect(makeTurn.tools).toEqual([
      { id: 'draft:d-nb', name: 'make', kind: 'notebook', running: true, ok: true, summary: '', explainerId: null },
    ]);
    makeTurn = reduceTurn(
      makeTurn,
      normalizeTutorEvent({
        type: 'tool_started',
        conversation_id: 'c1',
        tool_id: 't-nb',
        name: 'make',
        kind: 'notebook',
      })!,
    );
    expect(makeTurn.tools).toEqual([
      { id: 't-nb', name: 'make', kind: 'notebook', running: true, ok: true, summary: '', explainerId: null },
    ]);

    // A stray running draft pill is dropped on done/error.
    let abandoned = reduceTurn(
      newTurn(),
      normalizeTutorEvent({
        type: 'drafting',
        conversation_id: 'c1',
        draft_id: 'd2',
        tool: 'make',
        kind: 'quiz',
      })!,
    );
    abandoned = reduceTurn(abandoned, normalizeTutorEvent({ type: 'done', conversation_id: 'c1', message_id: 'm2' })!);
    expect(abandoned.draft).toBeNull();
    expect(abandoned.tools).toEqual([]);
  });

  it('ignores drafts for read-only tools so reading never shows as unfinished work', () => {
    let turn = newTurn();
    for (const [idx, tool] of ['find', 'look', 'read', 'see', 'wait', 'search_library', 'get_explainer', 'load_skill'].entries()) {
      turn = reduceTurn(
        turn,
        normalizeTutorEvent({
          type: 'drafting',
          conversation_id: 'c1',
          draft_id: `ro-${idx}`,
          tool,
        })!,
      );
    }
    expect(turn.tools).toEqual([]);
    expect(turn.draft).toBeNull();

    // A writing tool draft still appears, and a later read-only draft does not add a pill or clobber it.
    turn = reduceTurn(
      turn,
      normalizeTutorEvent({
        type: 'drafting',
        conversation_id: 'c1',
        draft_id: 'w1',
        tool: 'make',
        kind: 'lesson',
        title: 'Wave Optics',
      })!,
    );
    turn = reduceTurn(
      turn,
      normalizeTutorEvent({
        type: 'drafting',
        conversation_id: 'c1',
        draft_id: 'ro-after',
        tool: 'see',
      })!,
    );
    expect(turn.tools).toEqual([
      { id: 'draft:w1', name: 'make', kind: 'lesson', running: true, ok: true, summary: '', explainerId: null },
    ]);
    expect(turn.draft?.title).toBe('Wave Optics');
  });
});
