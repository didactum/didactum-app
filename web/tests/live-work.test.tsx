// @vitest-environment jsdom
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { deriveWork } from '../src/components/PaneLine';
import { setLocale, t } from '../src/i18n';
import { newTurn } from '../src/lib/stream';
import type { ChatMessage, Conversation, ExplainerDetail, Showing } from '../src/types';
import {
  answerCalls,
  call,
  emitLibraryChanged,
  emitTutor,
  makeExplainer,
  openChat,
  profile,
  settle,
  setupApp,
  teardownApp,
} from './appHarness';

vi.mock('../src/api', async () => (await import('./appHarness')).apiMock);
vi.mock('../src/hooks/useAppUpdate', async () => (await import('./appHarness')).updateMock);
vi.mock('../src/lib/telemetry', async () => (await import('./appHarness')).telemetryMock);

import { App } from '../src/app';

const openLesson: ExplainerDetail = makeExplainer('exp-open', 'gravity', 'الجاذبية');

const openShowing: Showing = {
  token: 'tok-open-v1',
  url: 'http://127.0.0.1:4123/s/tok-open-v1/v/1/',
  explainer: openLesson,
};

const conversation: Conversation = {
  id: 'conv-ar',
  title: 'الفيزياء',
  subjectId: null,
  activeExplainerId: null,
  messageCount: 1,
  createdAt: 1,
  updatedAt: 2,
};

const messages: ChatMessage[] = [
  {
    id: 'm-ar-1',
    conversationId: 'conv-ar',
    role: 'user',
    content: 'اشرح لي الموجات المستقرة بدرس تفاعلي',
    reasoning: null,
    toolCalls: [],
    attachments: [],
    createdAt: 1,
  },
];

describe('live work progress', () => {
  let root: HTMLDivElement;

  beforeEach(() => {
    setLocale('ar');
    root = setupApp();
    answerCalls({
      get_learner_profile: () => ({ ...profile, language: 'ar' }),
      list_explainers: () => [openLesson],
      list_conversations: () => [conversation],
      list_messages: () => messages,
      get_explainer: () => openLesson,
      open_explainer_showing: () => openShowing,
    });
  });

  afterEach(() => {
    vi.useRealTimers();
    teardownApp(root);
    setLocale('en');
  });

  it('shows elapsed time on a single-event draft turn and resets it on a later turn', async () => {
    vi.useFakeTimers();
    vi.setSystemTime(1_000);
    setLocale('en');

    let turnDone = false;
    const base = call.getMockImplementation()!;
    call.mockImplementation(async (cmd: string, args: Record<string, unknown> = {}) => {
      if (cmd === 'list_messages' && turnDone) {
        return [
          ...messages,
          {
            id: 'm-timer-1',
            conversationId: conversation.id,
            role: 'assistant',
            content: 'Done.',
            reasoning: null,
            toolCalls: [],
            attachments: [],
            createdAt: 2,
          },
        ];
      }
      return base(cmd, args);
    });

    await act(() => void render(<App />, root));
    await settle();

    await openChat(root, 'الفيزياء');

    // Advance past t=0 so performance.now() > 0 before Turn 1 starts.
    await act(async () => {
      await vi.advanceTimersByTimeAsync(1_000);
    });

    // Turn 1: a single drafting event opens DraftPage with no further render events.
    await emitTutor({
      type: 'drafting',
      conversation_id: conversation.id,
      draft_id: 'd-timer-1',
      tool: 'create_explainer',
      title: 'Waves',
      outline: [],
      items: 0,
    });

    expect(root.querySelector('.draft-page')).not.toBeNull();
    expect(root.querySelector('.draft-page .pane-line-elapsed')).toBeNull();

    await act(async () => {
      await vi.advanceTimersByTimeAsync(12_000);
    });
    expect(root.querySelector('.draft-page .pane-line-elapsed')?.textContent).toBe('0:12');

    turnDone = true;
    await emitTutor({
      type: 'done',
      conversation_id: conversation.id,
      message_id: 'm-timer-1',
    });
    expect(root.querySelector('.draft-page')).toBeNull();

    await act(async () => {
      await vi.advanceTimersByTimeAsync(20_000);
    });

    // Turn 2: starts fresh at 0:00 (must not show Turn 1's 0:32) and reaches 0:12 after 12 s.
    await emitTutor({
      type: 'drafting',
      conversation_id: conversation.id,
      draft_id: 'd-timer-2',
      tool: 'create_explainer',
      title: 'Optics',
      outline: [],
      items: 0,
    });

    expect(root.querySelector('.draft-page')).not.toBeNull();
    expect(root.querySelector('.draft-page .pane-line-elapsed')).toBeNull();

    await act(async () => {
      await vi.advanceTimersByTimeAsync(12_000);
    });
    expect(root.querySelector('.draft-page .pane-line-elapsed')?.textContent).toBe('0:12');
  });

  it('deriveWork shows work while load_skill is running and after it ends until a build finishes', () => {
    setLocale('en');
    const runningSkill = {
      ...newTurn(),
      tools: [{ id: 's1', name: 'load_skill', running: true, ok: true, summary: '', explainerId: null }],
    };
    expect(deriveWork({ turn: runningSkill, chatHidden: false, since: 1000 })).toEqual({
      label: t('chat.toolRunning'),
      items: 0,
      since: 1000,
    });

    const finishedSkill = {
      ...newTurn(),
      tools: [{ id: 's1', name: 'load_skill', running: false, ok: true, summary: '', explainerId: null }],
    };
    expect(deriveWork({ turn: finishedSkill, chatHidden: false, since: 1000 })).toEqual({
      label: t('chat.toolRunning'),
      items: 0,
      since: 1000,
    });

    const builtAfterSkill = {
      ...newTurn(),
      tools: [
        { id: 's1', name: 'load_skill', running: false, ok: true, summary: '', explainerId: null },
        { id: 'b1', name: 'create_explainer', running: false, ok: true, summary: '', explainerId: 'e1' },
      ],
    };
    expect(deriveWork({ turn: builtAfterSkill, chatHidden: false, since: 1000 })).toBeNull();
  });

  it('a lesson being written shows on the pane in any language', async () => {
    await act(() => void render(<App />, root));
    await settle();

    // Select the Arabic conversation and open an existing lesson on the stage.
    await openChat(root, 'الفيزياء');

    await emitLibraryChanged({
      explainerId: openLesson.id,
      slug: openLesson.slug,
      version: 1,
      fresh: true,
      title: openLesson.title,
    });
    expect(root.querySelector<HTMLIFrameElement>('iframe')?.src).toBe(openShowing.url);

    // Emit a live drafting update with a title and two headings.
    await emitTutor({
      type: 'drafting',
      conversation_id: conversation.id,
      draft_id: 'd-ar-1',
      tool: 'make',
      kind: 'lesson',
      title: 'الموجات المستقرة',
      outline: ['مقدمة في التراكب', 'العقد والبطون'],
      items: 0,
    });

    const paneLine = root.querySelector('.pane-line');
    expect(paneLine).not.toBeNull();
    expect(paneLine!.textContent).toContain(t('chat.tool.make.lesson'));
    expect(paneLine!.textContent).toContain('الموجات المستقرة');
    expect(paneLine!.textContent).toContain('العقد والبطون');

    const status = root.querySelector('.pane-line-wrap [role="status"]');
    expect(status?.textContent).toContain('الموجات المستقرة');
    expect(status?.textContent).not.toContain('العقد والبطون');

    // The open lesson frame stays untouched while the new draft streams.
    expect(root.querySelector<HTMLIFrameElement>('iframe')?.src).toBe(openShowing.url);

    // Keying on `kind` works equally for RANGE R2's `make` tool, and the sign ends when the work ends.
    await emitTutor({
      type: 'drafting',
      conversation_id: conversation.id,
      draft_id: 'd-ar-2',
      tool: 'make',
      kind: 'quiz',
      title: 'اختبار الموجات',
      outline: [],
      items: 3,
    });
    expect(root.querySelector('.pane-line')?.textContent).toContain(t('chat.tool.make.quiz'));
    expect(root.querySelector('.pane-line')?.textContent).toContain(t('live.count.questions', { n: 3 }));

    // Claude's allowlisted MCP tools `express` and `record` carry localized labels without needing `kind`.
    await emitTutor({
      type: 'drafting',
      conversation_id: conversation.id,
      draft_id: 'cl-1',
      tool: 'express',
      title: 'لوحة التداخل',
      outline: [],
      items: 0,
    });
    expect(root.querySelector('.pane-line')?.textContent).toContain(t('chat.tool.express'));
    expect(root.querySelector('.pane-line')?.textContent).toContain('لوحة التداخل');

    await emitTutor({
      type: 'drafting',
      conversation_id: conversation.id,
      draft_id: 'cl-2',
      tool: 'record',
      title: 'ملخص الموجات',
      outline: [],
      items: 0,
    });
    expect(root.querySelector('.pane-line')?.textContent).toContain(t('chat.tool.record'));
    expect(root.querySelector('.pane-line')?.textContent).toContain('ملخص الموجات');

    await emitTutor({
      type: 'done',
      conversation_id: conversation.id,
      message_id: 'm-ar-2',
    });
    expect(root.querySelector('.pane-line')).toBeNull();
  });
});
