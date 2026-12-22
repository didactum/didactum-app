// @vitest-environment jsdom
// MCP `show { view }` switches views through the same paths as the app's own controls:
// review loads due flashcards via startReview({}), graph loads the concept map, and studio returns cleanly.
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { afterEach, describe, expect, it, vi } from 'vitest';
import type { ControlEventPayload } from '../src/api';

const call = vi.hoisted(() => vi.fn());
let controlHandler: ((event: ControlEventPayload) => void) | undefined;

vi.mock('../src/api', async (original) => ({
  ...(await original<typeof import('../src/api')>()),
  call,
  subscribeEvents: (handlers: { control?: (event: ControlEventPayload) => void }) => {
    if (handlers.control) controlHandler = handlers.control;
    return () => {};
  },
  getCastStatus: () => Promise.resolve(null),
}));

import { App } from '../src/app';

const root = document.body.appendChild(document.createElement('div'));
afterEach(() => {
  render(null, root);
  call.mockReset();
  controlHandler = undefined;
});

const settle = () => act(async () => void (await new Promise((r) => setTimeout(r, 80))));

const card = (n: number) => ({
  id: `card-${n}`,
  explainerId: 'lesson-1',
  explainerTitle: 'Wave Optics',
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
    omlx_status: { installed: false, running: false, loadedModels: [], activeModel: null, offlineMode: true },
    list_subjects_tree: [],
    get_study_stats: { totalExplainers: 1, dueFlashcards: 2 },
    list_conversations: [],
    list_messages: [],
    list_explainers: [],
    list_attachments: [],
    list_pending_arrivals: [],
    profiles_list: { activeProfileId: 'p1', profiles: [{ id: 'p1', name: 'L', color: '#000000', createdAt: 1, lastUsedAt: 1 }] },
    app_update_resume: { conversationId: null },
    list_due_flashcards: [1, 2].map(card),
    list_concept_graph: {
      nodes: [
        {
          id: 'lesson-1',
          slug: 'wave-optics',
          title: 'Wave Optics',
          kind: 'lesson',
          subjectId: null,
          subjectName: null,
          subjectColor: null,
          topicId: null,
          topicName: null,
          summary: '',
          masteryScore: 0.4,
          dueCards: 2,
          pinned: false,
          createdAt: 1,
          lastStudiedAt: null,
        },
      ],
      edges: [],
    },
    list_syllabus_coverage: { subjects: [] },
    open_explainer_showing: {
      token: 'tok',
      url: 'about:blank',
      explainer: {
        id: 'lesson-1',
        slug: 'wave-optics',
        title: 'Wave Optics',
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
        dueCards: 2,
      },
    },
  };
  call.mockImplementation(async (cmd: string) => answers[cmd] ?? null);
  await act(() => void render(<App />, root));
  await settle();
}

describe('control show { view }', () => {
  it('review starts a review session and loads due flashcards', async () => {
    await boot();
    await act(async () => {
      controlHandler?.({ kind: 'show', id: 'req-review', level: 'full', op: { view: 'review' } });
    });
    await settle();

    expect(call).toHaveBeenCalledWith('list_due_flashcards', expect.objectContaining({ limit: 200 }));
    expect(root.textContent).toContain('Front 1');
    expect(call).toHaveBeenCalledWith('control_reply', { id: 'req-review', ok: true, outcome: 'opened' });
  });

  it('graph opens the concept map and studio returns cleanly without closing an open lesson', async () => {
    await boot();
    await act(async () => {
      controlHandler?.({
        kind: 'show',
        id: 'req-art',
        level: 'full',
        op: { artifact: { id: 'lesson-1', slug: 'wave-optics', version: 1 } },
      });
    });
    await settle();

    await act(async () => {
      controlHandler?.({ kind: 'show', id: 'req-graph', level: 'full', op: { view: 'graph' } });
    });
    await settle();

    expect(call).toHaveBeenCalledWith('list_concept_graph');
    const graphBtn = Array.from(root.querySelectorAll('nav.rail button')).find((b) =>
      b.getAttribute('aria-current') === 'page',
    );
    expect(graphBtn?.textContent).toMatch(/Map|Graph/i);

    await act(async () => {
      controlHandler?.({ kind: 'show', id: 'req-studio', level: 'full', op: { view: 'studio' } });
    });
    await settle();

    // Still showing the opened explainer when returning to Studio, and nav leaves Graph.
    expect(root.querySelector('section.stage iframe[title="Wave Optics"]')).not.toBeNull();
    const afterGraphBtn = Array.from(root.querySelectorAll('nav.rail button')).find((b) =>
      b.getAttribute('aria-current') === 'page',
    );
    expect(afterGraphBtn?.textContent ?? '').not.toMatch(/Map|Graph/i);
    expect(call).toHaveBeenCalledWith('control_reply', { id: 'req-studio', ok: true, outcome: 'opened' });
  });
});
