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
    const turn = reduceTurn(newTurn(), ev);
    expect(turn.stageOps).toHaveLength(1);
    expect(turn.betGateActive).toBe(true);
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
});
