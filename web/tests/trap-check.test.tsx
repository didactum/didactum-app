// @vitest-environment jsdom
// Critical path: a wrong pick in Trap Check neither clears the misconception nor hands over the answer.
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const call = vi.hoisted(() => vi.fn());

vi.mock('../src/api', async (orig) => ({ ...(await orig<typeof import('../src/api')>()), call }));

import { ReviewDeck } from '../src/components/ReviewDeck';
import { setLocale } from '../src/i18n';

let root: HTMLElement;
beforeEach(() => {
  setLocale('en');
  root = document.body.appendChild(document.createElement('div'));
  call.mockReset();
});
afterEach(() => {
  render(null, root);
  root.remove();
});

const flush = () => act(async () => void (await new Promise((r) => setTimeout(r, 50))));
const click = async (text: string) => {
  await act(() => [...root.querySelectorAll('button')].find((b) => b.textContent?.includes(text))!.click());
  await flush();
};

const question = (id: string, trap: string, right: string) => ({
  misconceptionId: id,
  explainerId: 'e1',
  concept: id,
  options: [
    { text: trap, isTrap: true },
    { text: right, isTrap: false },
  ],
  correctIndex: 1,
});

describe('Trap Check', () => {
  it('opens from a lesson, keeps a trap hit open and resolves only a correct pick', async () => {
    call.mockImplementation(async (cmd: string) => {
      if (cmd === 'forge_trap_exam') {
        return [question('m1', 'Heavy falls faster', 'All fall alike'), question('m2', 'Sun circles us', 'We circle it')];
      }
      return cmd === 'resolve_misconception' ? {} : [];
    });
    const onAskTutor = vi.fn();
    const onExit = vi.fn();
    await act(() =>
      void render(
        <ReviewDeck explainerId="e1" trap={1} tutorName="Tutor" onExit={onExit} onOpenExplainer={() => {}} onAskTutor={onAskTutor} onRated={() => {}} />,
        root,
      ),
    );
    await flush();
    await flush();

    await click('Heavy falls faster');
    await click('counterexample');
    expect(onAskTutor.mock.calls[0]![0]).toMatchObject({ explainerId: 'e1' });
    expect(onAskTutor.mock.calls[0]![1]).toContain('Heavy falls faster');
    expect(onAskTutor.mock.calls[0]![1]).not.toContain('All fall alike');
    expect(root.querySelector('.is-right')).toBeNull();
    expect(call.mock.calls.filter(([cmd]) => cmd === 'resolve_misconception')).toEqual([]);

    await click('Next');
    await click('We circle it');
    expect(call.mock.calls.filter(([cmd]) => cmd === 'resolve_misconception').map(([, args]) => args)).toEqual([{ id: 'm2' }]);
    await click('Next');
    expect(root.textContent).toContain('1 of 2 cleared');
    await click('Done');
    expect(onExit).toHaveBeenCalled();
  });
});
