import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { BrowserRuntime } from '../src/sdk.js';

describe('store', () => {
  let runtime: BrowserRuntime;
  let sent: any[];

  const receive = (data: Record<string, unknown>) => (runtime as any)._receive(data);
  const batches = () => sent.filter((m) => m.type === 'didactum:store');
  const answer = (requestId: string, extra: Record<string, unknown>) =>
    receive({ type: 'didactum:result', requestId, ...extra });

  beforeEach(() => {
    vi.useFakeTimers();
    sent = [];
    runtime = new BrowserRuntime({ explainerId: 'exp1', store: { kept: 'yes' } });
  });

  afterEach(() => {
    runtime.destroy();
    vi.useRealTimers();
  });

  const connect = () =>
    (runtime as any)._connect({ postMessage: (m: any) => sent.push(m), close: () => {} }, {});

  it('rejects forbidden keys and oversized values', () => {
    for (const key of ['__proto__', 'constructor', 'prototype', 'has space', 'x'.repeat(65)]) {
      expect(() => runtime.store.set(key, 1), key).toThrow();
    }
    expect(() => runtime.store.set('huge', 'x'.repeat(33 * 1024))).toThrow();
  });

  it('keeps changes made before connecting and sends them as one batch', () => {
    runtime.store.set('step', 1);
    runtime.store.set('step', 2);
    runtime.store.delete('kept');
    vi.advanceTimersByTime(500);
    expect(runtime.store.all()).toEqual({ step: 2 });
    expect(batches()).toHaveLength(0);

    connect();
    expect(batches()).toHaveLength(1);
    expect(batches()[0].changes).toEqual([
      ['step', '2'],
      ['kept', null],
    ]);
    answer(batches()[0].requestId, { ok: true });
    expect(runtime.store.all()).toEqual({ step: 2 });
  });

  it('rolls back a refused batch without losing newer writes', () => {
    connect();
    runtime.store.set('a', 'first');
    runtime.store.set('kept', 'tentative');
    vi.advanceTimersByTime(50);
    runtime.store.set('a', 'second');
    answer(batches()[0].requestId, { ok: false });
    expect(runtime.store.all()).toEqual({ kept: 'yes', a: 'second' });
  });

  it('retries after a backoff but never replays over a newer accepted value', () => {
    connect();
    runtime.store.set('a', 'old');
    runtime.store.set('b', 'only');
    vi.advanceTimersByTime(50);
    runtime.store.set('a', 'new');
    vi.advanceTimersByTime(50);
    const [older, newer] = batches();

    answer(older.requestId, { ok: false, retryAfterMs: 200 });
    answer(newer.requestId, { ok: true });
    vi.advanceTimersByTime(200);

    expect(batches()).toHaveLength(3);
    expect(batches()[2].changes).toEqual([['b', '"only"']]);
    expect(runtime.store.get('a')).toBe('new');
  });
});
