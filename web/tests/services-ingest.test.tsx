// @vitest-environment jsdom
// macOS Services selection captures: offline flashcard drafting, visible truncation count,
// Library Sources shelf with source app name, and guided tutor prompt without handing over answers.
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { afterEach, describe, expect, it, vi } from 'vitest';
import type { AirDropArrival, AttachmentRecord } from '../src/types';

const call = vi.hoisted(() => vi.fn());
let emitAirDrop: ((arrival: AirDropArrival) => void) | undefined;

vi.mock('../src/api', async (original) => ({
  ...(await original<typeof import('../src/api')>()),
  call,
  subscribeEvents: (handlers: { airdropReceived?: (a: AirDropArrival) => void }) => {
    const handler = handlers.airdropReceived;
    if (handler) emitAirDrop = handler;
    return () => {
      if (handler && emitAirDrop === handler) emitAirDrop = undefined;
    };
  },
  getCastStatus: () => Promise.resolve(null),
}));

import { App } from '../src/app';

const root = document.body.appendChild(document.createElement('div'));
afterEach(() => {
  render(null, root);
  call.mockReset();
});

const settle = () => act(async () => void (await new Promise((r) => setTimeout(r, 60))));

function setupMockEnv(overrides: Record<string, unknown> = {}) {
  HTMLDialogElement.prototype.showModal = function () {
    this.setAttribute('open', '');
  };
  HTMLDialogElement.prototype.close = function () {
    this.removeAttribute('open');
  };
  const kept = new Map<string, string>();
  vi.stubGlobal('localStorage', {
    getItem: (k: string) => kept.get(k) ?? null,
    setItem: (k: string, v: string) => void kept.set(k, v),
  });
  Element.prototype.scrollTo = vi.fn() as never;
  window.matchMedia ??= (() => ({ matches: false, addEventListener() {}, removeEventListener() {} })) as never;

  const sourceRecord: AttachmentRecord = {
    id: 'att-srv-1',
    conversationId: 'c1',
    messageId: null,
    filename: 'Preview - Chloroplasts.txt',
    mimeType: 'text/plain',
    byteSize: 420,
    pageCount: null,
    sourceApp: 'Preview',
    extractedText: 'Chloroplasts conduct photosynthesis.\n\n[Truncated: kept 32000 of 45000 characters (13000 omitted)]',
    createdAt: Math.floor(Date.now() / 1000),
  };

  const answers: Record<string, unknown> = {
    get_settings: { onboardingCompleted: true, offlineMode: true },
    local_engine_status: { installed: false, running: false, loadedModels: [], activeModel: null, offlineMode: true },
    list_subjects_tree: [],
    get_study_stats: { totalExplainers: 1, dueFlashcards: 3 },
    list_conversations: [],
    list_messages: [],
    list_explainers: [],
    list_attachments: [sourceRecord],
    list_pending_arrivals: [],
    profiles_list: { activeProfileId: 'p1', profiles: [{ id: 'p1', name: 'L', color: '#000000', createdAt: 1, lastUsedAt: 1 }] },
    app_update_resume: { conversationId: null },
    create_conversation: { id: 'c1', title: 'New Study Session', activeExplainerId: null },
    ingest_airdrop_file: sourceRecord,
    draft_flashcards_from_attachment: { explainerId: 'deck-1', slug: 'cards-chloroplasts', title: 'Cards: Chloroplasts', cardCount: 3 },
    open_explainer_showing: {
      token: 'tok',
      url: 'about:blank',
      explainer: {
        id: 'deck-1',
        slug: 'cards-chloroplasts',
        title: 'Cards: Chloroplasts',
        kind: 'flashcards',
        difficulty: 'intermediate',
        summary: '3 flashcards drafted from Preview.',
        tags: ['flashcards', 'Preview'],
        versions: [],
        links: [],
        flashcards: [],
        store: {},
        currentVersion: 1,
        masteryScore: 0,
        dueCards: 3,
      },
    },
    open_attachment_showing: {
      attachment: sourceRecord,
      kind: 'text',
      pages: [sourceRecord.extractedText],
      pageImageBase: null,
    },
    send_chat_message: {
      userMessage: {
        id: 'm1',
        conversationId: 'c1',
        role: 'user',
        content: 'Guide me',
        reasoning: null,
        toolCalls: [],
        attachments: [sourceRecord],
        createdAt: 0,
      },
    },
    ...overrides,
  };

  call.mockImplementation(async (cmd: string) => answers[cmd] ?? null);
  return { sourceRecord, answers };
}

describe('macOS Services selection ingest', () => {
  it('shows truncated count, lists sourceApp in Library Sources shelf, and opens drafted flashcards offline', async () => {
    setupMockEnv();
    await act(() => void render(<App />, root));
    await settle();

    // Library Sources shelf displays the passage with its sourceApp badge ("Preview").
    expect(root.textContent).toContain('Sources');
    expect(root.textContent).toContain('Preview');
    expect(root.textContent).toContain('Chloroplasts');

    // Emit a truncated Make flashcards service arrival while offline.
    await act(async () => {
      emitAirDrop?.({
        id: 'srv-1',
        path: '/tmp/service-inbox/preview.txt',
        filename: 'Preview - Chloroplasts.txt',
        sizeBytes: 420,
        kind: 'text',
        sourceApp: 'Preview',
        serviceAction: 'flashcards',
        originalChars: 45000,
        keptChars: 32000,
      });
    });
    await settle();
    await settle();

    expect(call).toHaveBeenCalledWith('ingest_airdrop_file', expect.objectContaining({ path: '/tmp/service-inbox/preview.txt' }));
    expect(call).toHaveBeenCalledWith('draft_flashcards_from_attachment', { attachmentId: 'att-srv-1' });
    expect(call).toHaveBeenCalledWith('open_explainer_showing', expect.objectContaining({ idOrSlug: 'deck-1' }));
    expect(root.textContent).toContain('Selection truncated to 32,000 of 45,000 characters.');
  });

  it('sends Ask Didactum through guided tutor mode when engine is ready', async () => {
    setupMockEnv({
      get_settings: { onboardingCompleted: true, offlineMode: true },
      local_engine_status: { installed: true, running: true, loadedModels: ['local-model'], activeModel: 'local-model', offlineMode: true },
    });
    await act(() => void render(<App />, root));
    await settle();

    await act(async () => {
      emitAirDrop?.({
        id: 'srv-ask-1',
        path: '/tmp/service-inbox/safari.txt',
        filename: 'Safari - Problem.txt',
        sizeBytes: 120,
        kind: 'text',
        sourceApp: 'Safari',
        serviceAction: 'ask',
        originalChars: 120,
        keptChars: 120,
      });
    });
    await settle();
    await settle();

    expect(call).toHaveBeenCalledWith(
      'send_chat_message',
      expect.objectContaining({
        attachmentIds: ['att-srv-1'],
        serviceGuided: true,
        content: expect.stringContaining('without giving away the answer'),
      }),
    );
  });
});
