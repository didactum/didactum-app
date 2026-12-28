// @vitest-environment jsdom
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { ChatMessage, Conversation, LessonBuild } from '../src/types';
import {
  answerCalls,
  call,
  emitLessonBuild,
  emitLibraryChanged,
  emitReconnected,
  emitTutor,
  makeExplainer,
  openChat,
  settle,
  setupApp,
  teardownApp,
  touch,
} from './appHarness';

vi.mock('../src/api', async () => (await import('./appHarness')).apiMock);
vi.mock('../src/hooks/useAppUpdate', async () => (await import('./appHarness')).updateMock);
vi.mock('../src/lib/telemetry', async () => (await import('./appHarness')).telemetryMock);

import { App } from '../src/app';

const view = (over: Partial<LessonBuild> = {}): LessonBuild => ({
  id: 'bld_1',
  conversationId: 'conv-1',
  messageId: 'm2',
  kind: 'lesson',
  title: 'Orbits',
  state: 'queued',
  explainerId: null,
  version: null,
  isUpdate: false,
  summary: null,
  retryable: false,
  startedMs: null,
  phase: null,
  outline: [],
  items: 0,
  rev: 1,
  tick: 1,
  ...over,
});

const message = (id: string, role: 'user' | 'assistant', content: string, build?: string): ChatMessage => ({
  id,
  conversationId: 'conv-1',
  role,
  content,
  reasoning: null,
  toolCalls: build ? [{ id: 'call-1', name: 'make', summary: 'Orbits', explainerId: null, ok: true, build }] : [],
  attachments: [],
  createdAt: 1,
});

const lessons: Record<string, ReturnType<typeof makeExplainer>> = {
  'exp-1': makeExplainer('exp-1', 'gravity', 'Gravity'),
  'exp-9': makeExplainer('exp-9', 'orbits', 'Orbits'),
};

describe('background lesson builds', () => {
  let root: HTMLDivElement;
  let rows: LessonBuild[];

  const card = () => root.querySelector<HTMLElement>('[data-build-id="bld_1"]')!;
  const press = async (label: string) => {
    const button = [...card().querySelectorAll('button')].find((b) => b.textContent === label)!;
    await act(() => void button.click());
    await settle();
  };

  beforeEach(async () => {
    root = setupApp();
    rows = [view()];
    const conversation: Conversation = {
      id: 'conv-1',
      title: 'Physics Study',
      subjectId: null,
      activeExplainerId: null,
      messageCount: 2,
      createdAt: 1,
      updatedAt: 2,
    };
    answerCalls({
      list_explainers: () => [],
      get_explainer: (args) => lessons[String(args.idOrSlug)],
      open_explainer_showing: (args) => {
        const explainer = lessons[String(args.idOrSlug)]!;
        return { token: explainer.id, url: `http://127.0.0.1:4123/s/${explainer.id}/`, explainer };
      },
      list_conversation_trail: () => [],
      list_conversations: () => [conversation, { ...conversation, id: 'conv-2', title: 'Astronomy' }],
      list_messages: () => {
        const asked = message('m2', 'assistant', 'Guess first.', 'bld_1');
        // What a `make` leaves when it only changes a build that already has a card.
        asked.toolCalls.push({ id: 'call-2', name: 'make', summary: '', explainerId: null, ok: true });
        return [message('m1', 'user', 'Teach me orbits'), asked];
      },
      list_lesson_builds: () => rows,
      cancel_lesson_build: () => view({ state: 'cancelled', rev: 5 }),
      retry_lesson_build: () => view({ rev: 7 }),
      send_chat_message: (args) => ({ userMessage: message('m3', 'user', String(args.content)) }),
    });
    await act(() => void render(<App />, root));
    await settle();
    await openChat(root, 'Physics Study');
  });

  afterEach(() => teardownApp(root));

  const ask = async (text: string) => {
    const composer = root.querySelector('textarea')!;
    await act(() => {
      composer.value = text;
      composer.dispatchEvent(new Event('input', { bubbles: true }));
    });
    await act(() => void composer.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true })));
    await settle();
  };
  const browseLibrary = () => [...root.querySelectorAll('button')].find((b) => b.textContent === 'Browse Library');

  it('the next question goes straight out while a lesson is being built', async () => {
    await emitLessonBuild(view({ state: 'building', phase: 'drafting', rev: 2 }));
    await ask('And why ellipses?');
    expect(call).toHaveBeenCalledWith('send_chat_message', expect.objectContaining({ content: 'And why ellipses?' }));
    await emitTutor({ type: 'done', conversation_id: 'conv-1', message_id: 'm4' });
  });

  it('a change folded into a build leaves no pill of its own', () => {
    expect(card()).not.toBeNull();
    expect(root.querySelector('.msg-tutor')!.textContent).not.toContain('Working…');
  });

  it('a draft page the learner left stays left while they keep chatting', async () => {
    await emitLessonBuild(view({ state: 'building', phase: 'drafting', rev: 2 }));
    await act(() => void browseLibrary()!.click());
    await ask('And why ellipses?');
    expect(browseLibrary()).toBeUndefined();
    // The build steps aside for the reply, then starts over.
    await emitLessonBuild(view({ rev: 3 }));
    await emitTutor({ type: 'done', conversation_id: 'conv-1', message_id: 'm4' });
    await emitLessonBuild(view({ state: 'building', phase: 'drafting', rev: 4 }));
    expect(browseLibrary()).toBeUndefined();
  });

  it('one card moves through every state in place and ignores late news', async () => {
    const node = card();
    const step = () => node.querySelector('[role="progressbar"]')?.getAttribute('aria-valuenow');
    expect(step()).toBe('0');
    await emitLessonBuild(view({ state: 'building', phase: 'drafting', outline: ['Kepler laws'], rev: 2, tick: 2 }));
    expect(step()).toBe('1');
    await emitLessonBuild(view({ state: 'saving', phase: 'checking', rev: 3 }));
    expect(step()).toBe('2');
    await emitLessonBuild(view({ state: 'done', explainerId: 'exp-9', version: 1, rev: 4 }));
    await emitLessonBuild(view({ state: 'building', phase: 'drafting', rev: 2, tick: 9 }));
    expect(step()).toBeUndefined();
    expect(node.textContent).toContain('Open');
    expect(card()).toBe(node);
  });

  it('cancel and retry go to the backend, and a reconnect reloads the list', async () => {
    await press('Cancel');
    expect(call).toHaveBeenCalledWith('cancel_lesson_build', { id: 'bld_1' });
    expect(card().textContent).toContain('“Orbits” was cancelled.');

    await emitLessonBuild(view({ state: 'failed', retryable: true, rev: 6 }));
    expect(card().textContent).toContain('“Orbits” didn’t finish.');
    await press('Try again');
    expect(call).toHaveBeenCalledWith('retry_lesson_build', { id: 'bld_1' });
    expect(card().querySelector('[role="progressbar"]')).not.toBeNull();

    rows = [view({ state: 'done', explainerId: 'exp-9', isUpdate: true, rev: 8 })];
    await emitReconnected();
    expect(card().querySelector('.lesson-card-open')).not.toBeNull();
  });

  it('a lesson built for another chat waits to be opened', async () => {
    await emitLibraryChanged({
      explainerId: 'exp-9',
      slug: 'orbits',
      version: 1,
      fresh: true,
      title: 'Orbits',
      conversationId: 'conv-2',
      buildId: 'bld_9',
    });
    expect(root.querySelector('iframe')).toBeNull();
    expect(root.querySelector('.pane-line')?.textContent).toContain('Orbits');
    expect(root.querySelector('.rail-ready')?.closest('.rail-row')?.textContent).toContain('Astronomy');
    await openChat(root, 'Astronomy');
    expect(root.querySelector('.rail-ready')).toBeNull();
  });

  describe('over a lesson that is already open', () => {
    const canvas = () => root.querySelector<HTMLElement>('.crafting-layer:not(.leaving)');
    const src = () => root.querySelector('iframe')?.getAttribute('src');
    const tap = (action: string) => act(() => void root.querySelector<HTMLButtonElement>(`[data-action="${action}"]`)!.click());
    const next = (over: Partial<LessonBuild> = {}) => view({ id: 'bld_2', title: 'Ellipses', ...over });
    const done = async () => {
      await emitLessonBuild(next({ state: 'done', explainerId: 'exp-9', version: 1, rev: 8 }));
      await emitLibraryChanged({
        explainerId: 'exp-9',
        slug: 'orbits',
        version: 1,
        fresh: true,
        title: 'Orbits',
        conversationId: 'conv-1',
        buildId: 'bld_2',
      });
    };

    beforeEach(async () => {
      await emitLessonBuild(view({ state: 'cancelled', rev: 2 }));
      await emitLibraryChanged({ explainerId: 'exp-1', slug: 'gravity', version: 1, fresh: true, title: 'Gravity' });
      expect(src()).toContain('exp-1');
    });

    it('the canvas covers an untouched lesson as soon as the build is queued, then gives way to the new one', async () => {
      await emitLessonBuild(next());
      expect(canvas()?.textContent).toContain('Ellipses');
      await emitLessonBuild(next({ state: 'building', phase: 'researching', rev: 2 }));
      expect(canvas()?.querySelector('[aria-current="step"]')?.textContent).toContain('Planning');
      expect(src()).toContain('exp-1');
      await done();
      expect(canvas()).toBeNull();
      expect(src()).toContain('exp-9');
    });

    it('choosing to stay keeps the lesson, and the finished one waits', async () => {
      await emitLessonBuild(next({ state: 'building', phase: 'researching' }));
      await tap('stay');
      expect(canvas()).toBeNull();
      await done();
      expect(src()).toContain('exp-1');
      expect(root.querySelector('.pane-line')?.textContent).toContain('Orbits');
    });

    it('a lesson in use is never covered: a dock reports the build and Watch shows it', async () => {
      await touch(root.querySelector('iframe')!);
      await emitLessonBuild(next({ state: 'building', phase: 'researching' }));
      expect(canvas()).toBeNull();
      expect(root.querySelector('.pane-line')?.textContent).toContain('Ellipses');
      await tap('watch-build');
      expect(canvas()).not.toBeNull();
      await tap('stay');
      await done();
      expect(src()).toContain('exp-1');
    });
  });
});
