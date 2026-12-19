// @vitest-environment jsdom
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const call = vi.hoisted(() => vi.fn());

vi.mock('../src/api', () => ({
  call,
  errorText: (e: unknown) => (e instanceof Error ? e.message : String(e)),
  subscribeEvents: () => () => {},
}));

import { LibraryView } from '../src/components/LibraryView';
import { NavRail } from '../src/components/NavRail';
import { OrganizePopover } from '../src/components/OrganizePopover';
import { Toasts } from '../src/components/ui';
import { useChat } from '../src/hooks/useChat';
import { setLocale } from '../src/i18n';
import type { Conversation, DeletedItem, ExplainerDetail } from '../src/types';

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

const flush = () => act(async () => void (await new Promise((r) => setTimeout(r, 60))));

const sampleExplainer: ExplainerDetail = {
  id: 'e1',
  slug: 'waves',
  title: 'Wave Mechanics',
  kind: 'lesson',
  difficulty: 'intermediate',
  summary: 'Standing waves',
  subjectId: 's1',
  subjectName: 'Physics',
  subjectColor: '#6EE7B7',
  topicId: 't1',
  topicName: 'Optics',
  tags: ['waves'],
  pinned: false,
  masteryScore: 0.5,
  currentVersion: 1,
  dueCards: 2,
  createdAt: 1000,
  updatedAt: 1000,
  lastStudiedAt: null,
  state: {},
  stateRevision: 0,
  store: {},
  versions: [{ version: 1, note: 'Initial', createdAt: 1000 }],
  links: [],
  flashcards: [],
};

describe('Soft delete + Undo toast + Recently Deleted filter view', () => {
  it('OrganizePopover deletes in one click and restores via Undo toast', async () => {
    call.mockImplementation(async (cmd: string) => {
      if (cmd === 'delete_explainer') return { ok: true };
      if (cmd === 'restore_explainer') return sampleExplainer;
      return {};
    });
    const onDeleted = vi.fn();
    const onRestored = vi.fn();
    render(
      <div>
        <OrganizePopover
          explainer={sampleExplainer}
          subjects={[]}
          onSaved={() => {}}
          onDeleted={onDeleted}
          onRestored={onRestored}
          onClose={() => {}}
        />
        <Toasts />
      </div>,
      root,
    );
    await flush();

    const deleteBtn = root.querySelector<HTMLButtonElement>('footer button.danger')!;
    expect(deleteBtn.textContent).toBe('Delete');
    await act(() => void deleteBtn.click());
    await flush();

    expect(call).toHaveBeenCalledWith('delete_explainer', { explainerId: 'e1' });
    expect(onDeleted).toHaveBeenCalledTimes(1);

    const undoBtn = root.querySelector<HTMLButtonElement>('.toast-action');
    expect(undoBtn?.textContent).toBe('Undo');
    await act(() => void undoBtn!.click());
    await flush();

    expect(call).toHaveBeenCalledWith('restore_explainer', { explainerId: 'e1' });
    expect(onRestored).toHaveBeenCalledTimes(1);
  });

  it('NavRail + useChat deletes a chat in one click and restores via Undo toast', async () => {
    let list: Conversation[] = [
      {
        id: 'c1',
        title: 'Quantum Q&A',
        subjectId: null,
        activeExplainerId: null,
        messageCount: 3,
        createdAt: 1000,
        updatedAt: 1000,
      },
    ];
    call.mockImplementation(async (cmd: string, args?: Record<string, unknown>) => {
      if (cmd === 'list_conversations') return list;
      if (cmd === 'delete_conversation') {
        list = list.filter((c) => c.id !== args?.id);
        return { ok: true };
      }
      if (cmd === 'restore_conversation') {
        const restored = {
          id: 'c1',
          title: 'Quantum Q&A',
          subjectId: null,
          activeExplainerId: null,
          messageCount: 3,
          createdAt: 1000,
          updatedAt: 1000,
        };
        list = [restored];
        return restored;
      }
      return {};
    });

    function Harness() {
      const chat = useChat('Tutor', true);
      return (
        <div>
          <NavRail
            collapsed={false}
            filter={{ view: 'all' }}
            libraryActive
            dueCount={0}
            subjects={[]}
            conversations={chat.conversations}
            activeConversationId={chat.activeId}
            onFilter={() => {}}
            onSearch={() => {}}
            onNewChat={() => {}}
            onSelectChat={(id) => void chat.select(id)}
            onDeleteChat={(id) => void chat.remove(id)}
            onLibraryChanged={() => {}}
          />
          <Toasts />
        </div>
      );
    }

    render(<Harness />, root);
    await flush();
    expect(root.textContent).toContain('Quantum Q&A');

    const delBtn = root.querySelector<HTMLButtonElement>('button[aria-label="Delete chat Quantum Q&A"]')!;
    await act(() => void delBtn.click());
    await flush();

    expect(call).toHaveBeenCalledWith('delete_conversation', { id: 'c1' });
    expect(root.querySelector('.chats .rail-item')).toBeNull();

    const undoBtn = root.querySelector<HTMLButtonElement>('.toast-action');
    expect(undoBtn?.textContent).toBe('Undo');
    await act(() => void undoBtn!.click());
    await flush();

    expect(call).toHaveBeenCalledWith('restore_conversation', { id: 'c1' });
    expect(root.textContent).toContain('Quantum Q&A');
  });

  it('LibraryView renders Recently Deleted filter view and restores or purges items', async () => {
    const nowSec = Math.floor(Date.now() / 1000);
    const trash: DeletedItem[] = [
      {
        itemType: 'explainer',
        id: 'e1',
        title: 'Wave Mechanics',
        kind: 'lesson',
        summary: 'Standing waves',
        subjectName: 'Physics',
        subjectColor: '#6EE7B7',
        topicName: 'Optics',
        itemCount: 12,
        deletedAt: nowSec - 60,
        expiresAt: nowSec + 29 * 86_400,
      },
      {
        itemType: 'conversation',
        id: 'c1',
        title: 'Physics Chat',
        kind: null,
        summary: '',
        subjectName: null,
        subjectColor: null,
        topicName: null,
        itemCount: 4,
        deletedAt: nowSec - 120,
        expiresAt: nowSec + 30 * 86_400,
      },
    ];
    call.mockImplementation(async (cmd: string) => {
      if (cmd === 'list_recently_deleted') return trash;
      return { ok: true };
    });

    const onLibraryChanged = vi.fn();
    const onConversationsChanged = vi.fn();
    render(
      <LibraryView
        filter={{ view: 'trash' }}
        subjects={[]}
        revision={0}
        onFilter={() => {}}
        onOpen={() => {}}
        onReview={() => {}}
        onStartLesson={() => {}}
        onLibraryChanged={onLibraryChanged}
        onConversationsChanged={onConversationsChanged}
        tutorName="Tutor"
      />,
      root,
    );
    await flush();

    expect(root.querySelector('h1')?.textContent).toBe('Recently Deleted');
    expect(root.querySelectorAll('.deleted-card').length).toBe(2);
    expect(root.textContent).toContain('Wave Mechanics');
    expect(root.textContent).toContain('Physics Chat');

    const restoreBtns = [...root.querySelectorAll<HTMLButtonElement>('.deleted-card button.primary')];
    await act(() => void restoreBtns[0]!.click());
    await flush();
    expect(call).toHaveBeenCalledWith('restore_explainer', { explainerId: 'e1' });
    expect(onLibraryChanged).toHaveBeenCalledTimes(1);

    const purgeBtn = root.querySelector<HTMLButtonElement>('.deleted-card button.danger')!;
    await act(() => void purgeBtn.click());
    await flush();
    expect(call).toHaveBeenCalledWith('purge_conversation', { id: 'c1' });
    expect(onConversationsChanged).toHaveBeenCalledTimes(1);
    expect(root.querySelectorAll('.deleted-card').length).toBe(0);
  });
});
