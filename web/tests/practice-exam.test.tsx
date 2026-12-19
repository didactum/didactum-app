// @vitest-environment jsdom
// Critical path: an exam reveals nothing until it is handed in, grades what was picked and
// sends a miss to the tutor without the answer.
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
const sent = (name: string) => call.mock.calls.filter(([cmd]) => cmd === name).map(([, args]) => args);

const question = (id: string, options: string[]) => ({
  id,
  explainerId: id,
  explainerTitle: id,
  concept: id,
  prompt: `${id}?`,
  options,
});

describe('Practice exam', () => {
  it('takes every pick before grading and hands a miss to the tutor', async () => {
    call.mockImplementation(async (cmd: string) => {
      if (cmd === 'forge_subject_exam') return [question('q1', ['Moon', 'Wind']), question('q2', ['Lead', 'Gold'])];
      if (cmd === 'submit_subject_exam') {
        return {
          correct: 1,
          total: 2,
          topics: [{ name: 'Tides', correct: 1, total: 2 }],
          misses: [{ id: 'q2', explainerId: 'q2', concept: 'Metals', prompt: 'q2?', picked: 'Lead' }],
        };
      }
      return [];
    });
    const onAskTutor = vi.fn();
    await act(() =>
      void render(
        <ReviewDeck subjectSlug="physics" exam={1} tutorName="Tutor" onExit={() => {}} onOpenExplainer={() => {}} onAskTutor={onAskTutor} onRated={() => {}} />,
        root,
      ),
    );
    await flush();

    await click('Moon');
    expect(root.textContent).not.toContain('Finish exam');
    await click('Lead');
    expect(sent('submit_subject_exam')).toEqual([]);
    await click('Finish exam');
    expect(sent('submit_subject_exam')).toEqual([
      { subjectSlug: 'physics', topicId: undefined, explainerId: undefined, answers: [{ id: 'q1', choice: 'Moon' }, { id: 'q2', choice: 'Lead' }] },
    ]);
    expect(root.textContent).toContain('1 of 2 right');
    expect(root.textContent).toContain('Tides');
    await click('counterexample');
    expect(onAskTutor.mock.calls[0]![1]).toContain('Lead');
    expect(onAskTutor.mock.calls[0]![1]).not.toContain('Gold');
  });

  it('reaches a skipped question from its dot, hands the paper in and drills what was missed', async () => {
    const card = { id: 'missed:q2:metals', explainerId: 'q2', explainerTitle: 'q2', front: 'Metals', back: '', hint: null, easeFactor: 2.5, intervalDays: 0, repetitions: 0, lapses: 0, dueAt: 0, lastReviewedAt: null, missed: true };
    call.mockImplementation(async (cmd: string) => {
      if (cmd === 'forge_subject_exam') return [question('q1', ['Moon', 'Wind']), question('q2', ['Lead', 'Gold'])];
      if (cmd === 'submit_subject_exam') {
        return { correct: 1, total: 2, topics: [], misses: [{ id: 'q2', explainerId: 'q2', concept: 'Metals', prompt: 'q2?', picked: 'Lead' }] };
      }
      // A miss from a lesson this exam did not fault stays out of the drill.
      if (cmd === 'list_practice_candidates') return [card, { ...card, id: 'missed:q1:tides', explainerId: 'q1', front: 'Tides' }];
      return [];
    });
    const onAskTutor = vi.fn();
    await act(() =>
      void render(<ReviewDeck exam={1} tutorName="Tutor" onExit={() => {}} onOpenExplainer={() => {}} onAskTutor={onAskTutor} onRated={() => {}} />, root),
    );
    await flush();

    await click('Next'); // skip the first
    await click('Lead');
    expect(root.textContent).not.toContain('Finish exam');
    await act(() => root.querySelector<HTMLButtonElement>('[aria-label="Question 1, not answered"]')!.click());
    await click('Moon');
    await click('Finish exam');
    expect(sent('submit_subject_exam')).toHaveLength(1);

    await click('Drill 1 missed concept');
    expect(root.querySelector('.flashcard .front')!.textContent).toContain('Metals');

    // Typed recall offers the check in the bar, and again on the answer side.
    await click('Type answer');
    const input = root.querySelector<HTMLInputElement>('.recall-bar input')!;
    await act(() => {
      input.value = 'they conduct';
      input.dispatchEvent(new Event('input', { bubbles: true }));
    });
    await click('Show answer');
    await act(() => root.querySelector<HTMLButtonElement>('.card-check')!.click());
    expect(onAskTutor.mock.calls[0]![1]).toContain('they conduct');
  });

  it('offers to write questions when the paper is empty and a repair lesson from the weakest topics, without answers', async () => {
    const onStartLesson = vi.fn();
    const mount = () =>
      act(() =>
        void render(
          <ReviewDeck subjectSlug="physics" subjectName="Physics" exam={1} tutorName="Tutor" onStartLesson={onStartLesson} onExit={() => {}} onOpenExplainer={() => {}} onAskTutor={() => {}} onRated={() => {}} />,
          root,
        ),
      );
    call.mockImplementation(async (cmd: string) =>
      cmd === 'get_syllabus_coverage' ? { unitCount: 2, coveredCount: 1, subjects: [{ name: 'Physics', units: ['Waves', 'Optics'], uncovered: ['Optics'] }] } : [],
    );
    await mount();
    await flush();
    await flush();
    await click('Optics');
    expect(onStartLesson.mock.calls[0]![0]).toContain('Optics');
    onStartLesson.mockReset();
    await click('Write exam questions');
    expect(onStartLesson).toHaveBeenCalledTimes(1);

    onStartLesson.mockReset();
    render(null, root);
    call.mockImplementation(async (cmd: string) => {
      if (cmd === 'forge_subject_exam') return [question('q1', ['Moon', 'Wind'])];
      if (cmd === 'submit_subject_exam') {
        return {
          correct: 0,
          total: 1,
          topics: [{ name: 'Tides', correct: 0, total: 1 }, { name: 'Light', correct: 1, total: 1 }],
          misses: [{ id: 'q1', explainerId: 'q1', concept: 'Tides', prompt: 'q1?', picked: 'Wind' }],
        };
      }
      return [];
    });
    await mount();
    await flush();
    await click('Wind');
    await click('Finish exam');
    await click('Build repair lesson');
    const prompt = onStartLesson.mock.calls[0]![0] as string;
    expect(prompt).toContain('Tides');
    expect(prompt).not.toContain('Light');
    expect(prompt).not.toContain('Moon');
  });

  it('shows active scope in .review-head and supports ArrowLeft/ArrowRight stepping and Enter submit-when-complete', async () => {
    call.mockImplementation(async (cmd: string) => {
      if (cmd === 'forge_subject_exam') return [question('q1', ['Moon', 'Wind']), question('q2', ['Lead', 'Gold'])];
      if (cmd === 'submit_subject_exam') {
        return { correct: 2, total: 2, topics: [{ name: 'Physics', correct: 2, total: 2 }], misses: [] };
      }
      return [];
    });
    await act(() =>
      void render(
        <ReviewDeck subjectSlug="physics" subjectName="Physics" exam={1} tutorName="Tutor" onExit={() => {}} onOpenExplainer={() => {}} onAskTutor={() => {}} onRated={() => {}} />,
        root,
      ),
    );
    await flush();

    expect(root.querySelector('.review-head .review-scope')?.textContent).toBe('Physics');
    const step = () => [...root.querySelectorAll('.exam-dot')].findIndex((b) => b.getAttribute('aria-current') === 'step');
    expect(step()).toBe(0);

    const press = (k: string) =>
      act(() => void document.dispatchEvent(new KeyboardEvent('keydown', { key: k, bubbles: true, cancelable: true })));

    await press('ArrowRight');
    expect(step()).toBe(1);
    await press('ArrowLeft');
    expect(step()).toBe(0);

    // Enter must not submit before all questions are answered.
    await press('1'); // answers q1 and advances to q2
    await press('Enter');
    expect(sent('submit_subject_exam')).toEqual([]);

    await press('2'); // answers q2 (2/2 complete)
    await press('Enter');
    await flush();
    expect(sent('submit_subject_exam')).toEqual([
      { subjectSlug: 'physics', topicId: undefined, explainerId: undefined, answers: [{ id: 'q1', choice: 'Moon' }, { id: 'q2', choice: 'Gold' }] },
    ]);
    expect(root.textContent).toContain('2 of 2 right');
  });
});
