import { describe, expect, it } from 'vitest';
import { newTurn, normalizeTutorEvent, reduceTurn } from '../src/lib/stream';

// Captured from serde_json on protocol::TutorStreamEvent: variant names are renamed,
// field names are not. Reading `conversationId` only would drop every reply silently.
const WIRE = [
  '{"type":"text_delta","conversation_id":"c1","delta":"Hi"}',
  '{"type":"tool_started","conversation_id":"c1","tool_id":"t1","name":"create_quiz"}',
  '{"type":"tool_finished","conversation_id":"c1","record":{"id":"t1","name":"create_quiz","summary":"Created quiz","explainerId":"e1","ok":true}}',
  '{"type":"done","conversation_id":"c1","message_id":"m1"}',
];

describe('tutor stream', () => {
  it('builds the live reply from the events the backend serializes', () => {
    const events = WIRE.map((line) => normalizeTutorEvent(JSON.parse(line))!);
    expect(events.map((e) => e.conversationId)).toEqual(['c1', 'c1', 'c1', 'c1']);
    const turn = events.reduce(reduceTurn, newTurn());
    expect(turn).toMatchObject({ text: 'Hi', status: 'done' });
    expect(turn.tools).toEqual([
      { id: 't1', name: 'create_quiz', summary: 'Created quiz', explainerId: 'e1', ok: true, running: false },
    ]);
  });
});
