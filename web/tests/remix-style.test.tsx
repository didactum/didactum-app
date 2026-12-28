// @vitest-environment jsdom
// Critical path: remixing the open lesson from its actions menu asks the tutor for that style.
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { expect, it, vi } from 'vitest';

const call = vi.hoisted(() => vi.fn());
vi.mock('../src/api', async (orig) => ({
  ...(await orig<typeof import('../src/api')>()),
  call,
  getCastStatus: () => Promise.resolve(null),
  subscribeEvents: () => () => {},
}));
vi.mock('../src/lib/telemetry', () => ({ installErrorReporting: () => () => {}, reportExplainer: () => {} }));

import { ExplainerStage } from '../src/components/ExplainerStage';
import { setLocale } from '../src/i18n';

it('asks for the open lesson again in the chosen style, and only where a shape can vary', async () => {
  setLocale('en');
  const root = document.body.appendChild(document.createElement('div'));
  const onAskTutor = vi.fn();
  const none = () => {};
  const open = async (kind: string) => {
    render(null, root);
    const explainer = { id: 'e1', slug: 'optics', title: 'Refraction', kind, tags: [], subjectId: null, topicId: null, pinned: false, stateRevision: 0, currentVersion: 1, versions: [], flashcards: [], links: [], state: {}, store: {} };
    call.mockImplementation(async (cmd: string) =>
      cmd === 'open_explainer_showing' ? { token: 't', explainer, url: 'about:blank' } : cmd.startsWith('list_') ? [] : {},
    );
    await act(async () => {
      render(
        <ExplainerStage
          target={{ idOrSlug: 'e1' }} theme="light" skin="classic" subjects={[]} libraryRevision={0} focus={false}
          tutorName="Qwen" onToggleFocus={none} onClose={none} onLoaded={none} onFilter={none} onLibraryChanged={none}
          onAskTutor={onAskTutor} onRepair={none} onOpenLink={none} onReview={none} onShortcut={none}
        />,
        root,
      );
    });
    await vi.waitFor(() => expect(root.querySelector('.organize-toggle')).not.toBeNull());
    await act(async () => root.querySelector<HTMLButtonElement>('.organize-toggle')!.click());
    return root.querySelector<HTMLButtonElement>('.lesson-remix');
  };

  expect(await open('flashcards')).toBeNull();
  const toggle = (await open('lesson'))!;
  await act(async () => toggle.click());
  const styles = [...root.querySelectorAll<HTMLButtonElement>('.lesson-menu-sub button')];
  expect(styles).toHaveLength(5);
  await act(async () => styles[0]!.click());
  expect(onAskTutor).toHaveBeenCalledWith(
    'Remix this lesson as an Interactive lab using a fresh blend of interactive elements',
    expect.objectContaining({ id: 'e1' }),
  );
  expect(root.querySelector('.lesson-menu')).toBeNull();
  render(null, root);
  root.remove();
});
