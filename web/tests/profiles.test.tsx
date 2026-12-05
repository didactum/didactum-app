// @vitest-environment jsdom
// Several learners share one Mac: one tap switches, adding needs no password, the last learner stays.
import { render } from 'preact';
import { useState } from 'preact/hooks';
import { act } from 'preact/test-utils';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { ProfileSwitcher } from '../src/components/ProfileSwitcher';
import type { ProfilesState, ProfileSummary } from '../src/types';

const call = vi.hoisted(() => vi.fn());
vi.mock('../src/api', () => ({
  call,
  errorText: (e: unknown) => (e instanceof Error ? e.message : String(e)),
}));

const learner = (id: string, name: string, color = '#4f46e5'): ProfileSummary => ({
  id,
  name,
  color,
  createdAt: 1,
  lastUsedAt: 1,
});
const maya = learner('default', 'Maya');
const leo = learner('leo', 'Leo', '#16a34a');
const state = (active: string, ...profiles: ProfileSummary[]): ProfilesState => ({ activeProfileId: active, profiles });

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

const click = async (el: Element | null | undefined) => {
  await act(() => void (el as HTMLElement).click());
  await act(async () => {});
};
const button = (text: RegExp) => [...root.querySelectorAll('button')].find((b) => text.test(b.textContent ?? ''));
const labelled = (text: RegExp) =>
  [...root.querySelectorAll('button')].find((b) => text.test(b.getAttribute('aria-label') ?? ''));

/** Stands in for the Studio menu's Switch / Add: it opens the dialog, which closes itself. */
function Opener(props: { profiles: ProfilesState; locked: boolean; onChange: (next: ProfilesState) => void }) {
  const [open, setOpen] = useState(false);
  return (
    <>
      <button type="button" class="open-learners" onClick={() => setOpen(true)}>
        open
      </button>
      {open && (
        <ProfileSwitcher state={props.profiles} locked={props.locked} onChange={props.onChange} onClose={() => setOpen(false)} />
      )}
    </>
  );
}

const mount = (profiles: ProfilesState, locked = false) => {
  const onChange = vi.fn();
  render(<Opener profiles={profiles} locked={locked} onChange={onChange} />, root);
  return onChange;
};

describe('the learner switcher', () => {
  it('opens without a password, even in Kiosk Mode, and marks the active learner', async () => {
    mount(state('leo', maya, leo), true);
    await click(root.querySelector('.open-learners'));
    expect(root.querySelector('dialog[open]')).not.toBeNull();
    expect(root.querySelector('.profile-choice[aria-current="true"]')!.textContent).toBe('Leo');
    expect(call).not.toHaveBeenCalled();
  });

  it('switches learners with one tap', async () => {
    const onChange = mount(state('default', maya, leo));
    call.mockResolvedValueOnce({ ...state('leo', maya, leo), profile: leo });
    await click(root.querySelector('.open-learners'));
    await click(button(/^Leo$/));
    expect(call).toHaveBeenCalledWith('profiles_switch', { id: 'leo' });
    expect(onChange).toHaveBeenCalledWith(state('leo', maya, leo));
    expect(root.querySelector('dialog[open]')).toBeNull();
  });

  it('adds a learner with a name and colour and switches to them', async () => {
    const onChange = mount(state('default', maya));
    const sam = learner('sam', 'Sam', '#d97706');
    call.mockResolvedValueOnce({ ...state('sam', maya, sam), profile: sam });
    await click(root.querySelector('.open-learners'));
    await click(button(/Add Learner/));
    const name = root.querySelector<HTMLInputElement>('input[aria-label="New learner\'s name"]')!;
    name.value = '  Sam ';
    await act(() => void name.dispatchEvent(new Event('input', { bubbles: true })));
    await click(labelled(/Colour #d97706/));
    await click(button(/Add and switch/));
    expect(call).toHaveBeenCalledWith('profiles_create', { name: 'Sam', color: '#d97706', switchTo: true });
    expect(onChange).toHaveBeenCalledWith(state('sam', maya, sam));
  });

  it('never offers to delete the last learner, nor any learner while Kiosk Mode is on', async () => {
    mount(state('default', maya));
    await click(root.querySelector('.open-learners'));
    expect(labelled(/Delete/)).toBeUndefined();

    render(null, root);
    mount(state('default', maya, leo), true);
    await click(root.querySelector('.open-learners'));
    expect(labelled(/Delete/)).toBeUndefined();
    expect(root.textContent).toContain('Unlock Kiosk Mode to delete a learner.');
  });

  it('deletes another learner only after a second, confirming tap', async () => {
    const onChange = mount(state('default', maya, leo));
    call.mockResolvedValueOnce(state('default', maya));
    await click(root.querySelector('.open-learners'));
    await click(labelled(/Delete Leo/));
    expect(call).not.toHaveBeenCalled();
    await click(labelled(/Confirm: delete Leo/));
    expect(call).toHaveBeenCalledWith('profiles_delete', { id: 'leo' });
    expect(onChange).toHaveBeenCalledWith(state('default', maya));
  });
});
