// @vitest-environment jsdom
// Critical-path guards for the conversation trail bar, transcript tool pills, and stage timeline.
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const call = vi.hoisted(() => vi.fn());

vi.mock('../src/api', () => ({
  call,
  errorText: (e: unknown) => (e instanceof Error ? e.message : String(e)),
  subscribeEvents: () => () => {},
  recordCastTranscript: vi.fn(),
  startPhoneDrop: vi.fn(),
  stopPhoneDrop: vi.fn(),
}));

import { ChatPane } from '../src/components/ChatPane';
import { ExplainerStage } from '../src/components/ExplainerStage';
import { TrailBar } from '../src/components/TrailBar';
import type { Chat } from '../src/hooks/useChat';
import { useTrail } from '../src/hooks/useTrail';
import { setLocale } from '../src/i18n';
import { getStageFocus, setStageFocus, stageFocusLine } from '../src/lib/stageFocus';
import type { ChatMessage, ExplainerDetail, TrailEntry } from '../src/types';

let root: HTMLElement;

beforeEach(() => {
  setLocale('en');
  setStageFocus(null);
  root = document.body.appendChild(document.createElement('div'));
  call.mockReset();
  HTMLDialogElement.prototype.showModal = function () {
    this.setAttribute('open', '');
  };
  HTMLDialogElement.prototype.close = function () {
    this.removeAttribute('open');
  };
});

afterEach(() => {
  render(null, root);
  root.remove();
  setStageFocus(null);
  setLocale('en');
  vi.restoreAllMocks();
});

const flush = () => act(async () => void (await new Promise((r) => setTimeout(r, 40))));

const entry = (over: Partial<TrailEntry> & Pick<TrailEntry, 'id' | 'seq' | 'explainerId' | 'title'>): TrailEntry => ({
  conversationId: 'c1',
  slug: over.explainerId,
  kind: 'lesson',
  version: 1,
  currentVersion: 1,
  origin: 'made',
  messageId: 'm1',
  deleted: false,
  createdAt: 1_700_000_000,
  ...over,
});

function makeChat(messages: ChatMessage[]): Chat {
  return {
    conversations: [{ id: 'c1', title: 'Waves', subjectId: null, activeExplainerId: null, messageCount: messages.length, createdAt: 1, updatedAt: 1 }],
    activeId: 'c1',
    messages,
    turn: undefined,
    liveStageOps: [],
    liveStageSource: '',
    heldBetMessageId: null,
    draft: '',
    setDraft: vi.fn(),
    attachments: [],
    queued: null,
    cancelQueued: vi.fn(),
    addFiles: vi.fn(async () => {}),
    ingestAirDrop: vi.fn(async () => ({}) as never),
    appendAttachment: vi.fn(),
    removeAttachment: vi.fn(),
    focusRequest: 0,
    prefill: vi.fn(),
    revealBetGate: vi.fn(),
    handleStageRpcOps: vi.fn(),
    clearRpcStageOps: vi.fn(),
    select: vi.fn(async () => {}),
    send: vi.fn(async () => {}),
    retry: vi.fn(async () => {}),
    stop: vi.fn(),
    remove: vi.fn(async () => {}),
    handleEvent: vi.fn(),
    refresh: vi.fn(async () => {}),
    resync: vi.fn(async () => {}),
    refreshConversations: vi.fn(async () => {}),
  };
}

describe('conversation trail', () => {
  it('the bar lists what the conversation made, opens one on a click, and moves by arrow keys the right way round in Arabic', async () => {
    setLocale('ar');
    const entries: TrailEntry[] = [
      entry({ id: 't1', seq: 1, explainerId: 'e1', title: 'الموجات الموقوفة', kind: 'lesson' }),
      entry({ id: 't2', seq: 2, explainerId: 'e2', title: 'اختبار الموجات', kind: 'quiz' }),
      entry({ id: 't3', seq: 3, explainerId: 'e3', title: 'بطاقات المراجعة', kind: 'flashcards' }),
      entry({ id: 't4', seq: 4, explainerId: 'e4', title: 'صفحة محذوفة', kind: 'explainer', deleted: true }),
    ];
    call.mockImplementation(async (cmd: string) => (cmd === 'list_conversation_trail' ? entries : []));
    const onOpen = vi.fn();

    function Harness() {
      const trail = useTrail('c1', 0);
      return <TrailBar items={trail.items} currentId="e1" rtl={true} onOpen={onOpen} />;
    }

    await act(() => {
      render(<Harness />, root);
    });
    await flush();

    const buttons = [...root.querySelectorAll<HTMLButtonElement>('.trail-bar .trail-item')];
    expect(buttons.map((b) => b.title)).toEqual(['الموجات الموقوفة', 'اختبار الموجات', 'بطاقات المراجعة']);
    expect(root.textContent).not.toContain('صفحة محذوفة');
    expect(buttons[0]!.getAttribute('aria-current')).toBe('true');
    expect(buttons[0]!.tabIndex).toBe(0);
    expect(buttons[1]!.tabIndex).toBe(-1);

    await act(() => void buttons[1]!.click());
    expect(onOpen).toHaveBeenCalledWith('e2');

    buttons[0]!.focus();
    await act(() => {
      buttons[0]!.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowLeft', bubbles: true, cancelable: true }));
    });
    expect(document.activeElement).toBe(buttons[1]);
    expect(buttons[1]!.tabIndex).toBe(0);
    expect(buttons[0]!.tabIndex).toBe(-1);
  });

  it('a pill opens the state its turn made', async () => {
    const trail: TrailEntry[] = [
      entry({ id: 't1', seq: 1, explainerId: 'e1', title: 'Standing Waves', kind: 'lesson', version: 1, currentVersion: 2, messageId: 'm1' }),
      entry({ id: 't2', seq: 2, explainerId: 'e1', title: 'Standing Waves', kind: 'lesson', version: 2, currentVersion: 2, messageId: 'm2' }),
    ];
    const messages: ChatMessage[] = [
      {
        id: 'm1',
        conversationId: 'c1',
        role: 'assistant',
        content: 'First draft ready.',
        reasoning: null,
        toolCalls: [{ id: 'tc1', name: 'create_explainer', summary: 'Created lesson Standing Waves (v1)', explainerId: 'e1', ok: true }],
        attachments: [],
        createdAt: 100,
      },
      {
        id: 'm2',
        conversationId: 'c1',
        role: 'assistant',
        content: 'Updated with harmonics.',
        reasoning: null,
        toolCalls: [{ id: 'tc2', name: 'patch_explainer', summary: 'Updated lesson Standing Waves (v2)', explainerId: 'e1', ok: true }],
        attachments: [],
        createdAt: 200,
      },
    ];
    const onOpen = vi.fn();

    render(
      <ChatPane
        chat={makeChat(messages)}
        aiReady={true}
        tutorName="Tutor"
        activeExplainer={null}
        trail={trail}
        onOpenExplainer={onOpen}
        thinking={false}
        onThinking={() => {}}
      />,
      root,
    );
    await flush();

    const pills = [...root.querySelectorAll<HTMLButtonElement>('button.tool-pill')];
    expect(pills).toHaveLength(2);
    expect(pills[0]!.textContent).toBe('Made Standing Waves');
    expect(pills[1]!.textContent).toBe('Updated Standing Waves');
    expect(pills.map((p) => p.textContent).join(' ')).not.toMatch(/\bv\d|\bversion\b/i);

    await act(() => void pills[0]!.click());
    expect(onOpen).toHaveBeenNthCalledWith(1, 'e1', 1);

    await act(() => void pills[1]!.click());
    expect(onOpen).toHaveBeenNthCalledWith(2, 'e1', undefined);
  });

  it('the timeline names a date, never a number, and offers to bring an earlier state back only when on one', async () => {
    const v1Time = 1_700_000_000;
    const v2Time = 1_700_086_400;
    const detail: ExplainerDetail = {
      id: 'e1',
      slug: 'standing-waves',
      title: 'Standing Waves',
      kind: 'lesson',
      difficulty: 'intermediate',
      summary: 'Nodes and antinodes',
      subjectId: null,
      subjectName: null,
      subjectColor: null,
      topicId: null,
      topicName: null,
      tags: [],
      pinned: false,
      masteryScore: 0.5,
      currentVersion: 2,
      dueCards: 0,
      createdAt: v1Time,
      updatedAt: v2Time,
      lastStudiedAt: null,
      state: {},
      stateRevision: 0,
      store: {},
      versions: [
        { version: 1, note: 'Initial draft', createdAt: v1Time },
        { version: 2, note: 'Added harmonics', createdAt: v2Time },
      ],
      links: [],
      flashcards: [],
    };
    const broughtBack: ExplainerDetail = {
      ...detail,
      currentVersion: 3,
      versions: [...detail.versions, { version: 3, note: 'Brought back', createdAt: v2Time + 60 }],
    };

    call.mockImplementation(async (cmd: string) => {
      if (cmd === 'open_explainer_showing') return { token: 'tok', explainer: detail, url: 'about:blank', sources: [] };
      if (cmd === 'bring_back_explainer_version') return { explainer: broughtBack, version: 3 };
      return [];
    });

    const onLibraryChanged = vi.fn();
    render(
      <ExplainerStage
        target={{ idOrSlug: 'e1' }}
        theme="light"
        skin="classic"
        subjects={[]}
        libraryRevision={0}
        focus={false}
        tutorName="Tutor"
        onToggleFocus={() => {}}
        onClose={() => {}}
        onLoaded={() => {}}
        onFilter={() => {}}
        onLibraryChanged={onLibraryChanged}
        onAskTutor={() => {}}
        onRepair={() => {}}
        onOpenLink={() => {}}
        onReview={() => {}}
        onShortcut={() => {}}
      />,
      root,
    );
    await flush();

    const timeline = root.querySelector<HTMLElement>('.timeline')!;
    expect(timeline).not.toBeNull();
    expect(timeline.querySelector('.timeline-when')!.textContent).toBe('Now');
    expect(timeline.textContent).not.toMatch(/\bv\d|\bversion\b|\bhistory\b|\brestore\b/i);
    expect(timeline.querySelector('button')).toBeNull();
    expect(getStageFocus()?.earlier).toBeUndefined();

    const slider = timeline.querySelector<HTMLInputElement>('input[type="range"]')!;
    expect(slider.value).toBe('1');
    await act(() => {
      slider.value = '0';
      slider.dispatchEvent(new Event('input', { bubbles: true }));
    });
    await flush();

    const whenText = timeline.querySelector('.timeline-when')!.textContent!;
    expect(whenText).toMatch(/^As it was /);
    expect(whenText).not.toMatch(/\bv\d|\bversion\b|\bhistory\b|\brestore\b/i);
    expect(getStageFocus()?.earlier).toEqual({ shown: 1, latest: 2 });
    expect(stageFocusLine(getStageFocus()!)).toContain('viewing an earlier version (1 of 2), not the latest');

    const bringBackBtn = timeline.querySelector<HTMLButtonElement>('button')!;
    expect(bringBackBtn).not.toBeNull();
    expect(bringBackBtn.textContent).toBe('Bring this back');

    await act(() => void bringBackBtn.click());
    await flush();
    expect(call).toHaveBeenCalledWith(
      'bring_back_explainer_version',
      expect.objectContaining({
        explainerId: 'e1',
        version: 1,
        note: expect.stringMatching(/^Brought back from /),
      }),
    );
    expect(onLibraryChanged).toHaveBeenCalled();
  });
});
