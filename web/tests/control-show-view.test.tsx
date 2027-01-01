// @vitest-environment jsdom
// MCP `show { view }` switches views via startReview({}) for review, graph filter for graph, and studio without closing a lesson.
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { afterEach, describe, expect, it, vi } from 'vitest';
import type { ControlEventPayload } from '../src/api';
import { stubDom } from './appHarness';

const call = vi.hoisted(() => vi.fn());
let onControl: ((event: ControlEventPayload) => void) | undefined;

vi.mock('../src/api', async (original) => ({
  ...(await original<typeof import('../src/api')>()),
  call,
  subscribeEvents: (h: { control?: (event: ControlEventPayload) => void }) => {
    if (h.control) onControl = h.control;
    return () => {};
  },
  getCastStatus: () => Promise.resolve(null),
}));

import { App } from '../src/app';

const root = document.body.appendChild(document.createElement('div'));
afterEach(() => {
  render(null, root);
  call.mockReset();
  onControl = undefined;
});

const settle = () => act(async () => void (await new Promise((r) => setTimeout(r, 80))));

async function boot(over: Record<string, unknown> = {}) {
  stubDom();
  const store = new Map<string, string>();
  vi.stubGlobal('localStorage', {
    getItem: (k: string) => store.get(k) ?? null,
    setItem: (k: string, v: string) => void store.set(k, v),
  });
  window.matchMedia ??= (() => ({ matches: false, addEventListener() {}, removeEventListener() {} })) as never;

  const answers: Record<string, unknown> = {
    get_settings: { onboardingCompleted: true, offlineMode: true },
    local_engine_status: { installed: false, running: false, loadedModels: [], activeModel: null, offlineMode: true },
    list_subjects_tree: [],
    get_study_stats: { totalExplainers: 1, dueFlashcards: 1 },
    list_conversations: [],
    list_messages: [],
    list_explainers: [],
    list_attachments: [],
    list_pending_arrivals: [],
    profiles_list: { activeProfileId: 'p1', profiles: [{ id: 'p1', name: 'L', color: '#000', createdAt: 1, lastUsedAt: 1 }] },
    app_update_resume: { conversationId: null },
    list_due_flashcards: [{
      id: 'c1', explainerId: 'l1', explainerTitle: 'Wave Optics', front: 'Front 1', back: 'Back 1',
      hint: null, easeFactor: 2.5, intervalDays: 0, repetitions: 0, lapses: 0, dueAt: 0, lastReviewedAt: null,
    }],
    list_concept_graph: { nodes: [], edges: [] },
    list_syllabus_coverage: { subjects: [] },
    open_explainer_showing: {
      token: 'tok', url: 'about:blank',
      explainer: {
        id: 'l1', slug: 'wave-optics', title: 'Wave Optics', kind: 'lesson', difficulty: 'intermediate',
        summary: '', tags: [], versions: [], links: [], flashcards: [], store: {}, currentVersion: 1, masteryScore: 0, dueCards: 1,
      },
    },
    ...over,
  };
  call.mockImplementation(async (cmd: string) => answers[cmd] ?? null);
  await act(() => void render(<App />, root));
  await settle();
}

describe('control show { view }', () => {
  it('review starts a review session and loads due flashcards', async () => {
    await boot();
    await act(async () => onControl?.({ kind: 'show', id: 'r1', level: 'full', op: { view: 'review' } }));
    await settle();

    expect(call).toHaveBeenCalledWith('list_due_flashcards', expect.objectContaining({ limit: 200 }));
    expect(root.textContent).toContain('Front 1');
    expect(call).toHaveBeenCalledWith('control_reply', { id: 'r1', ok: true, outcome: 'opened' });
  });

  it('graph activates the concept map and studio keeps an open lesson', async () => {
    await boot();
    await act(async () => onControl?.({ kind: 'show', id: 'a1', level: 'full', op: { artifact: { id: 'l1', slug: 'wave-optics', version: 1 } } }));
    await settle();

    await act(async () => onControl?.({ kind: 'show', id: 'g1', level: 'full', op: { view: 'graph' } }));
    await settle();
    expect(call).toHaveBeenCalledWith('list_concept_graph');
    const current = Array.from(root.querySelectorAll('nav.rail button')).find((b) => b.getAttribute('aria-current') === 'page');
    expect(current?.textContent).toMatch(/Map|Graph/i);

    await act(async () => onControl?.({ kind: 'show', id: 's1', level: 'full', op: { view: 'studio' } }));
    await settle();
    expect(root.querySelector('section.stage iframe[title="Wave Optics"]')).not.toBeNull();
    expect(call).toHaveBeenCalledWith('control_reply', { id: 's1', ok: true, outcome: 'opened' });
  });

  it.each(['code', 'focus'])('the replayed walkthrough opens in the chat, also from %s', async (from) => {
    await boot({ local_engine_status: { installed: true, running: true, loadedModels: ['m'], activeModel: 'm', offlineMode: true } });
    if (from === 'focus') {
      await act(async () => onControl?.({ kind: 'show', id: 'f1', level: 'full', op: { artifact: { id: 'l1', slug: 'wave-optics', version: 1 } } }));
      await settle();
      await act(() => void document.dispatchEvent(new KeyboardEvent('keydown', { key: 'f', metaKey: true, shiftKey: true })));
      expect(root.querySelector('.app.focused')).not.toBeNull();
    }
    const press = (name: string) => act(() => void [...document.querySelectorAll('button')].find((b) => b.textContent!.trim() === name)!.click());
    if (from === 'code') {
      await press('Code');
      expect(root.querySelector('section.code')).not.toBeNull();
    }
    await act(() => void root.querySelector<HTMLButtonElement>('.studio-anchor')!.click());
    await act(() => void document.querySelector<HTMLButtonElement>('[data-action="settings"]')!.click());
    await settle();
    await press('General');
    await press('Replay walkthrough');
    await settle();
    expect(root.querySelector('.app.focused, section.code')).toBeNull();
    expect([...root.querySelectorAll('.first-run button')].map((b) => b.textContent)).toContain('Next');
  });
});
