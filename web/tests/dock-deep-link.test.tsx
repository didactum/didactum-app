// @vitest-environment jsdom
// Dock menu picks reach the existing study paths: Review opens the due deck, Continue opens the lesson.
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { afterEach, describe, expect, it, vi } from 'vitest';
import type { MenuEvent } from '../src/api';

const call = vi.hoisted(() => vi.fn());
let menu: ((event: MenuEvent) => void) | undefined;

vi.mock('../src/api', async (original) => ({
  ...(await original<typeof import('../src/api')>()),
  call,
  subscribeEvents: (handlers: { menu?: (event: MenuEvent) => void }) => {
    if (handlers.menu) menu = handlers.menu;
    return () => {};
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

const card = (n: number) => ({
  id: `card-${n}`,
  explainerId: 'lesson-1',
  explainerTitle: 'Cells',
  front: `Front ${n}`,
  back: `Back ${n}`,
  hint: null,
  easeFactor: 2.5,
  intervalDays: 0,
  repetitions: 0,
  lapses: 0,
  dueAt: 0,
  lastReviewedAt: null,
});

async function boot() {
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

  const answers: Record<string, unknown> = {
    get_settings: { onboardingCompleted: true, offlineMode: true },
    local_engine_status: { installed: false, running: false, loadedModels: [], activeModel: null, offlineMode: true },
    list_subjects_tree: [],
    get_study_stats: { totalExplainers: 1, dueFlashcards: 6 },
    list_conversations: [],
    list_messages: [],
    list_explainers: [],
    list_attachments: [],
    list_pending_arrivals: [],
    profiles_list: { activeProfileId: 'p1', profiles: [{ id: 'p1', name: 'L', color: '#000000', createdAt: 1, lastUsedAt: 1 }] },
    app_update_resume: { conversationId: null },
    list_due_flashcards: [1, 2, 3, 4, 5, 6].map(card),
    open_explainer_showing: {
      token: 'tok',
      url: 'about:blank',
      explainer: {
        id: 'lesson-1',
        slug: 'cells',
        title: 'Cells',
        kind: 'lesson',
        difficulty: 'intermediate',
        summary: '',
        tags: [],
        versions: [],
        links: [],
        flashcards: [],
        store: {},
        currentVersion: 1,
        masteryScore: 0,
        dueCards: 6,
      },
    },
  };
  call.mockImplementation(async (cmd: string) => answers[cmd] ?? null);
  await act(() => void render(<App />, root));
  await settle();
}

describe('Dock menu deep links', () => {
  it('Review opens a session over every due card', async () => {
    await boot();
    await act(async () => menu?.({ action: 'dock_review' }));
    await settle();

    expect(call).toHaveBeenCalledWith('list_due_flashcards', expect.objectContaining({ limit: 200, explainerId: undefined }));
    expect(root.textContent).toContain('Front 1');
  });

  it('Continue opens the lesson the Dock named', async () => {
    await boot();
    await act(async () => menu?.({ action: 'dock_continue', explainerId: 'lesson-1' }));
    await settle();

    expect(call).toHaveBeenCalledWith('open_explainer_showing', expect.objectContaining({ idOrSlug: 'lesson-1' }));
  });
});
