// @vitest-environment jsdom
// Study preferences: what you save is what the tutor gets, and what the editor hides survives.
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { LearnerProfileModal } from '../src/components/LearnerProfileModal';
import type { LearnerProfile } from '../src/types';

const call = vi.hoisted(() => vi.fn());
vi.mock('../src/api', () => ({
  call,
  errorText: (e: unknown) => (e instanceof Error ? e.message : String(e)),
}));

const profile: LearnerProfile = {
  configured: false,
  who: 'a learner',
  location: 'unspecified',
  useCase: 'learning and building deep mastery',
  level: 'beginner',
  answerLength: 'short, 5 lines max',
  sources: 'official sites first',
  hates: 'generic answers, old info',
  risk: 'medium, balanced',
  language: 'English',
};

let root: HTMLDivElement;
beforeEach(() => {
  HTMLDialogElement.prototype.showModal = function () {
    this.setAttribute('open', '');
  };
  HTMLDialogElement.prototype.close = function () {
    this.removeAttribute('open');
  };
  root = document.createElement('div');
  document.body.append(root);
  call.mockReset();
});
afterEach(() => {
  render(null, root);
  root.remove();
});

describe('learner profile', () => {
  it('saves the edited preference and keeps the fields it does not show', async () => {
    const saved = { ...profile, configured: true, useCase: 'pass the NCLEX' };
    call.mockImplementation(async (cmd: string) => (cmd === 'get_learner_profile' ? profile : saved));
    await act(() => void render(<LearnerProfileModal tutorName="Qwen4" onClose={() => {}} />, root));
    await act(async () => {});

    // Plain preferences only: no prompt template, no risk setting.
    expect(root.textContent).not.toMatch(/[[\]]|risk|bracket/i);

    const goal = root.querySelector<HTMLInputElement>('.profile-form input')!;
    goal.value = 'pass the NCLEX';
    await act(() => void goal.dispatchEvent(new Event('input', { bubbles: true })));

    await act(() => void root.querySelector('form')!.dispatchEvent(new Event('submit', { bubbles: true, cancelable: true })));
    await act(() => new Promise((r) => setTimeout(r, 0)));
    expect(call).toHaveBeenCalledWith('update_learner_profile', {
      who: 'a learner',
      location: 'unspecified',
      useCase: 'pass the NCLEX',
      level: 'beginner',
      answerLength: 'short, 5 lines max',
      sources: 'official sites first',
      hates: 'generic answers, old info',
      risk: 'medium, balanced',
      // The language is stored as one of the twelve codes, whatever name it was saved under.
      language: 'en',
      configured: true,
    });
  });
});
