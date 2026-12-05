// @vitest-environment jsdom
// The brackets the tutor reads on every turn: what you save is what it gets.
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { LearnerProfileModal } from '../src/components/LearnerProfileModal';
import { bracketPreview } from '../src/lib/profile';
import type { LearnerProfile } from '../src/types';

const call = vi.hoisted(() => vi.fn());
vi.mock('../src/api', () => ({
  call,
  errorText: (e: unknown) => (e instanceof Error ? e.message : String(e)),
}));

const profile: LearnerProfile = {
  configured: false,
  who: 'student, late teen, Chicago',
  location: 'Chicago, IL',
  useCase: 'learning and building deep mastery',
  level: 'beginner',
  answerLength: 'short, 5 lines max',
  sources: 'official sites first',
  hates: 'generic answers, old info',
  risk: 'medium, tell me the odds',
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
  it('previews blank brackets as the default the tutor falls back to', () => {
    const rows = bracketPreview({ ...profile, who: '  ', level: 'advanced' });
    expect(rows.find((r) => r.key === 'who')).toMatchObject({ value: 'student, late teen, Chicago', blank: true });
    expect(rows.find((r) => r.key === 'level')).toMatchObject({ value: 'advanced', blank: false });
  });

  it('saves every edited bracket through update_learner_profile and shows what came back', async () => {
    const saved = { ...profile, configured: true, who: 'nursing student, Dallas' };
    call.mockImplementation(async (cmd: string) => (cmd === 'get_learner_profile' ? profile : saved));
    await act(() => void render(<LearnerProfileModal tutorName="Qwen4" onClose={() => {}} />, root));
    await act(async () => {});

    const who = root.querySelector<HTMLInputElement>('.profile-form input')!;
    who.value = 'nursing student, Dallas';
    await act(() => void who.dispatchEvent(new Event('input', { bubbles: true })));
    expect(root.querySelector('.bracket-preview')!.textContent).toContain('nursing student, Dallas');

    await act(() => void root.querySelector('form')!.dispatchEvent(new Event('submit', { bubbles: true, cancelable: true })));
    await act(() => new Promise((r) => setTimeout(r, 0)));
    expect(call).toHaveBeenCalledWith('update_learner_profile', {
      who: 'nursing student, Dallas',
      location: 'Chicago, IL',
      useCase: 'learning and building deep mastery',
      level: 'beginner',
      answerLength: 'short, 5 lines max',
      sources: 'official sites first',
      hates: 'generic answers, old info',
      risk: 'medium, tell me the odds',
      // The language is stored as one of the twelve codes, whatever name it was saved under.
      language: 'en',
      configured: true,
    });
  });
});
