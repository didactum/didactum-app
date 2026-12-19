// @vitest-environment jsdom
import { h, render } from 'preact';
import { act } from 'preact/test-utils';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const call = vi.hoisted(() => vi.fn());
vi.mock('../src/api', () => ({
  call,
  errorText: (e: unknown) => String(e),
  subscribeEvents: () => () => {},
}));

type Row = { kind: string; scope: string; payload: string };
const rows = new Map<string, Row>();
const card = (id: string) => ({ id, explainerId: 'e1', front: id, back: id });

function database(due: string[]) {
  call.mockImplementation(async (cmd: string, args?: Row) => {
    if (cmd === 'session_checkpoint_save') rows.set(`${args!.kind}|${args!.scope}`, { ...args! });
    else if (cmd === 'session_checkpoint_clear') rows.delete(`${args!.kind}|${args!.scope}`);
    else if (cmd === 'session_checkpoint_list') return [...rows.values()];
    else if (cmd === 'list_due_flashcards') return due.map(card);
    return {};
  });
}

const settle = () =>
  act(async () => {
    for (let i = 0; i < 8; i++) await Promise.resolve();
  });

describe('a killed session comes back as it was left', () => {
  let root: HTMLDivElement;
  beforeEach(() => {
    vi.useFakeTimers();
    rows.clear();
    call.mockReset();
    root = document.createElement('div');
    document.body.append(root);
  });
  afterEach(() => {
    render(null, root);
    root.remove();
    vi.useRealTimers();
    vi.resetModules();
  });

  it('keeps all five kinds across a relaunch', async () => {
    database([]);
    const first = await import('../src/lib/checkpoint');
    first.saveCheckpoint('review_round', 'review', { done: 3 });
    first.saveCheckpoint('recall_draft', 'review', { text: 'mitochondria' });
    first.saveCheckpoint('teachback_draft', 'stage:e1', { text: 'because' });
    first.saveCheckpoint('chat_draft', '', { text: 'why does' });
    first.saveCheckpoint('quiz_progress', 'review', { trap: { at: 2 } });
    // Force-quit: the window's own flush is the last thing that runs.
    await first.flushCheckpoints();
    expect(rows.size).toBe(5);

    vi.resetModules();
    const second = await import('../src/lib/checkpoint');
    await second.loadCheckpoints();
    expect(second.takeRestored('review_round', 'review')).toEqual({ done: 3 });
    expect(second.takeRestored('recall_draft', 'review')).toEqual({ text: 'mitochondria' });
    expect(second.takeRestored('teachback_draft', 'stage:e1')).toEqual({ text: 'because' });
    expect(second.takeRestored('chat_draft')).toEqual({ text: 'why does' });
    expect(second.takeRestored('quiz_progress', 'review')).toEqual({ trap: { at: 2 } });
    expect(second.takeRestored('chat_draft')).toBeNull();
  });

  it('resumes the round on the same card and never recounts one already rated', async () => {
    database(['c1', 'c2', 'c3', 'c4']);
    const scope = { subjectSlug: undefined, topicId: undefined, explainerId: undefined };
    rows.set('review_round|review', {
      kind: 'review_round',
      scope: 'review',
      // c1 was rated after this write landed, so the database no longer has it due.
      payload: JSON.stringify({ scope, queue: ['c3', 'c2', 'c1'], done: 2, lapses: 1, misses: { c9: 1 }, missedCards: [card('c9')], flipped: false, hinted: true }),
    });
    rows.set('recall_draft|review', {
      kind: 'recall_draft',
      scope: 'review',
      payload: JSON.stringify({ scope, id: 'c3', text: 'half typed', mode: 'type' }),
    });
    database(['c2', 'c3', 'c4']);

    const { loadCheckpoints } = await import('../src/lib/checkpoint');
    const { useReviewSession } = await import('../src/components/ReviewDeck');
    await loadCheckpoints();
    let session!: ReturnType<typeof useReviewSession>;
    const Harness = () => {
      session = useReviewSession({}, true, true);
      return h('div', null);
    };
    await act(() => void render(h(Harness, null), root));
    await settle();

    expect(session.queue?.map((c) => c.id)).toEqual(['c3', 'c2']);
    expect(session.done).toBe(2);
    expect(session.lapses).toBe(1);
    expect(session.misses).toEqual({ c9: 1 });
    expect(session.draft).toEqual({ id: 'c3', text: 'half typed', mode: 'type' });

    // Finishing the round clears it, so the next launch starts clean.
    await act(() => {
      session.setQueue([]);
      session.setDraft(null);
    });
    await settle();
    await act(() => void vi.advanceTimersByTime(1000));
    await settle();
    expect([...rows.keys()]).not.toContain('review_round|review');
    expect([...rows.keys()]).not.toContain('recall_draft|review');
  });
});
