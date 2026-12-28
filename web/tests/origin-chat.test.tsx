// @vitest-environment jsdom
// Critical path: a lesson opened from a new chat leads back to the turn that made it, and back again.
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { ChatMessage, Conversation, ExplainerDetail } from '../src/types';
import {
  answerCalls,
  emitLibraryChanged,
  makeExplainer,
  openChat,
  settle,
  setupApp,
  teardownApp,
} from './appHarness';

vi.mock('../src/api', async () => (await import('./appHarness')).apiMock);
vi.mock('../src/hooks/useAppUpdate', async () => (await import('./appHarness')).updateMock);
vi.mock('../src/lib/telemetry', async () => (await import('./appHarness')).telemetryMock);

import { App } from '../src/app';

let root: HTMLElement;
const scrolled: (string | undefined)[] = [];

const chat = (id: string, title: string): Conversation => ({
  id,
  title,
  subjectId: null,
  activeExplainerId: null,
  messageCount: 1,
  createdAt: 1,
  updatedAt: 1,
});

const said = (id: string, conversationId: string, role: string, content: string): ChatMessage => ({
  id,
  conversationId,
  role,
  content,
  reasoning: null,
  toolCalls: [],
  attachments: [],
  createdAt: 1,
});

beforeEach(() => {
  root = setupApp();
  scrolled.length = 0;
  Element.prototype.scrollIntoView = function (this: HTMLElement) {
    scrolled.push(this.dataset.messageId);
  };
  const lesson: ExplainerDetail = {
    ...makeExplainer('exp-1', 'tides', 'Tides'),
    originChat: { conversationId: 'then', conversationTitle: 'Why tides?', messageId: 'm-made' },
  };
  answerCalls({
    list_explainers: () => [lesson],
    list_conversations: () => [chat('now', 'Exam prep'), chat('then', 'Why tides?')],
    list_conversation_trail: () => [],
    list_messages: (args) =>
      args.conversationId === 'then'
        ? [said('m-ask', 'then', 'user', 'teach me tides'), said('m-made', 'then', 'assistant', 'Here it is.')]
        : [said('m-now', 'now', 'user', 'hello')],
    get_explainer: () => lesson,
    open_explainer_showing: () => ({
      token: 'tok',
      url: 'http://127.0.0.1:4123/s/tok/v/1/',
      explainer: lesson,
    }),
  });
});

afterEach(() => teardownApp(root));

const click = async (selector: string) => {
  await act(() => void root.querySelector<HTMLButtonElement>(selector)!.click());
  await settle();
};
const context = () => root.querySelector('.composer-context')?.textContent;

describe('original chat', () => {
  it('jumps to the turn that made the open lesson, keeps the lesson up, and comes back', async () => {
    await act(() => void render(<App />, root));
    await settle();
    await openChat(root, 'Exam prep');
    await emitLibraryChanged({ explainerId: 'exp-1', slug: 'tides', version: 1, fresh: true, title: 'Tides' });
    expect(context()).toBe('Viewing “Tides” · from earlier chat');

    await click('.origin-chat');
    expect(scrolled).toContain('m-made');
    expect(root.querySelector('[data-message-id="m-made"]')?.classList).toContain('msg-flash');
    expect(root.querySelector('iframe')).not.toBeNull();
    expect(root.querySelector('.origin-chat')).toBeNull();
    expect(context()).toBe('Asking about “Tides”');
    expect(root.querySelector('.chat-return-back')?.textContent).toContain('Back to Exam prep');

    await click('.chat-return-back');
    expect(root.querySelector('[data-message-id="m-now"]')).not.toBeNull();
    expect(root.querySelector('.chat-return')).toBeNull();
    expect(root.querySelector('.origin-chat')).not.toBeNull();

    // Picking a chat by hand ends the detour.
    await click('.origin-chat');
    await openChat(root, 'Exam prep');
    expect(root.querySelector('.chat-return')).toBeNull();
  });
});
