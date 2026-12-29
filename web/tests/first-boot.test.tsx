// @vitest-environment jsdom
// First boot with no model: no setup wall, a lesson on stage, and the offline study flows one
// click from the empty chat.
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { afterEach, describe, expect, it, vi } from 'vitest';

const call = vi.hoisted(() => vi.fn());

vi.mock('../src/api', async (original) => ({
  ...(await original<typeof import('../src/api')>()),
  call,
  subscribeEvents: () => () => {},
  getCastStatus: () => Promise.resolve(null),
}));

import { App } from '../src/app';
import { slashMatches } from '../src/components/ChatPane';

const root = document.body.appendChild(document.createElement('div'));
afterEach(() => render(null, root));

const settle = () => act(async () => void (await new Promise((r) => setTimeout(r, 50))));

describe('first boot without a model', () => {
  it('opens a lesson without a setup wall and launches each offline flow in one click', async () => {
    HTMLDialogElement.prototype.showModal = function () { this.setAttribute('open', ''); };
    HTMLDialogElement.prototype.close = function () { this.removeAttribute('open'); };
    Element.prototype.scrollTo = vi.fn() as never;
    window.matchMedia ??= (() => ({ matches: false, addEventListener() {}, removeEventListener() {} })) as never;
    const answers: Record<string, unknown> = {
      get_settings: { onboardingCompleted: false },
      local_engine_status: { installed: false, running: false, loadedModels: [], activeModel: null, offlineMode: true },
      list_subjects_tree: [],
      get_study_stats: { totalExplainers: 3, dueFlashcards: 12 },
      list_conversations: [],
      list_messages: [],
      list_due_flashcards: [],
      list_explainers: [],
      profiles_list: { activeProfileId: 'p1', profiles: [{ id: 'p1', name: 'L', color: '#000000', createdAt: 1, lastUsedAt: 1 }] },
      syllabus_list: { syllabi: [], pendingUndoBatchId: null },
      syllabus_get_active: null,
      app_update_resume: { conversationId: null },
    };
    call.mockImplementation(async (cmd: string, args: { idOrSlug?: string } = {}) => {
      const slug = args.idOrSlug!;
      const lesson = { id: slug, slug, title: slug, kind: 'lesson', difficulty: 'introductory', summary: '', masteryScore: 0, currentVersion: 1, tags: [], versions: [], links: [], flashcards: [], recentQuizzes: [], store: {}, state: null };
      if (cmd === 'open_explainer_showing') return { token: 't', url: 'about:blank', explainer: lesson };
      if (cmd === 'get_explainer') return lesson;
      return answers[cmd] ?? null;
    });
    const opened = () => call.mock.calls.filter(([cmd]) => cmd === 'open_explainer_showing').map(([, args]) => args.idOrSlug);
    const starter = (label: string) =>
      [...root.querySelectorAll<HTMLButtonElement>('.chat-empty button')].find((b) => b.textContent === label)!;
    const click = async (label: string) => {
      await act(() => void starter(label).click());
      await settle();
    };

    await act(() => void render(<App />, root));
    await settle();

    expect(root.querySelector('dialog[open]')).toBeNull();
    expect(call).toHaveBeenCalledWith('update_settings', { onboardingCompleted: true });
    expect(opened()).toContain('waves-and-superposition');
    expect([...root.querySelectorAll('.chat-empty button')].map((b) => b.textContent)).toEqual([
      'Fix a broken lab',
      'Play a learning game',
      'Step through a slide deck',
      'Solve a problem by hand',
      'Review my due flashcards',
      'Import a syllabus',
    ]);

    for (const [label, slug] of [
      ['Fix a broken lab', 'balancing-chemical-equations'],
      ['Play a learning game', 'binary-and-logic-arcade'],
      ['Step through a slide deck', 'printing-press-revolution'],
      ['Solve a problem by hand', 'slope-and-derivatives'],
    ]) {
      call.mock.calls.length = 0;
      await click(label);
      expect(opened()).toContain(slug);
    }
    await click('Import a syllabus');
    expect(root.querySelector('dialog[open].syllabus')).not.toBeNull();
    await act(() => void root.querySelector<HTMLButtonElement>('dialog[open] .drawer-head button')!.click());
    await click('Review my due flashcards');
    expect(call.mock.calls.some(([cmd]) => cmd === 'list_due_flashcards')).toBe(true);
    expect(call.mock.calls.some(([cmd]) => cmd === 'send_chat_message')).toBe(false);

    expect(slashMatches('/teach').map((c) => c.draft)).toEqual(['/teach-back ']);
  });
});

describe('cold launch', () => {
  it('mounts the studio from one snapshot without asking for its parts again', async () => {
    call.mockReset();
    call.mockImplementation(async (cmd: string) => {
      if (cmd === 'get_app_info') {
        return {
          settings: { onboardingCompleted: true, claudeModel: null },
          subjects: [],
          studyStats: { totalExplainers: 3, dueFlashcards: 0 },
          conversations: [],
          foundSlugs: [],
          localEngineStatus: { installed: true, running: true, loadedModels: ['m'], activeModel: 'm', offlineMode: true },
          localEnginePending: false,
          engines: { provider: 'local_engine', offlineMode: true, agy: null, claude: null },
          castStatus: { running: false },
          kioskStatus: { active: false },
          learnerProfile: { language: 'en', configured: true },
          // A learner of its own: the test above leaves `p1` a lesson to reopen.
          profiles: { activeProfileId: 'p2', profiles: [{ id: 'p2', name: 'L', color: '#000000', createdAt: 1, lastUsedAt: 1 }] },
        };
      }
      return cmd === 'app_update_resume' ? { conversationId: null } : null;
    });

    await act(() => void render(<App />, root));
    await settle();

    const asked = call.mock.calls.map(([cmd]) => cmd);
    expect(asked.filter((cmd) => cmd === 'get_app_info')).toHaveLength(1);
    for (const part of ['get_settings', 'local_engine_status', 'kiosk_status', 'get_learner_profile', 'list_subjects_tree', 'get_study_stats', 'profiles_list', 'list_conversations', 'engines_status', 'agy_status', 'get_explainer']) {
      expect(asked).not.toContain(part);
    }
  });
});
