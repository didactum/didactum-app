import { afterEach, describe, expect, it } from 'vitest';
import { BrowserRuntime } from '../src/sdk.js';

describe('exported page', () => {
  let runtime: BrowserRuntime;
  const open = () =>
    (runtime = new BrowserRuntime({
      offline: true,
      slug: 'waves',
      explainerId: 'e1',
      store: { step: 1, note: 'exported' },
    }));

  afterEach(() => {
    runtime.destroy();
    localStorage.clear();
    document.body.innerHTML = '';
  });

  it('binds the store, keeps changes and deletes across reloads, and needs no app', async () => {
    document.body.innerHTML = '<b data-didactum-bind="store.step"></b>';
    open();
    const bound = () => document.querySelector('b')!.textContent;
    expect(bound()).toBe('1');
    runtime.store.set('step', 3);
    runtime.store.delete('note');
    expect(bound()).toBe('3');
    await expect(runtime.reportProgress({ kind: 'step_complete', step: 1, total: 2 })).resolves.toMatchObject({ ok: true });
    await expect(runtime.askTutor('hi')).rejects.toThrow('not available');

    runtime.destroy();
    open();
    expect(runtime.store.all()).toEqual({ step: 3 });
  });
});
