// @vitest-environment jsdom
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { EventHandlers } from '../src/api';
import { matchQuickActions, SearchPalette } from '../src/components/SearchPalette';
import { App } from '../src/app';

const call = vi.hoisted(() => vi.fn());
const subscribedHandlers = vi.hoisted(() => ({ current: [] as EventHandlers[] }));

vi.mock('../src/api', async (importOriginal) => {
  const actual = await importOriginal<typeof import('../src/api')>();
  return {
    ...actual,
    call,
    exportSheetMp4: (args: Record<string, unknown> = {}) => call('export_sheet_mp4', args),
    subscribeEvents: (handlers: EventHandlers) => {
      subscribedHandlers.current.push(handlers);
      return () => {
        subscribedHandlers.current = subscribedHandlers.current.filter((h) => h !== handlers);
      };
    },
  };
});

let root: HTMLDivElement;

beforeEach(() => {
  HTMLDialogElement.prototype.showModal = function () {
    this.setAttribute('open', '');
  };
  HTMLDialogElement.prototype.close = function () {
    this.removeAttribute('open');
  };
  Element.prototype.scrollTo = vi.fn() as never;
  Element.prototype.scrollIntoView = vi.fn() as never;
  window.matchMedia = (() => ({
    matches: false,
    media: '',
    addEventListener() {},
    removeEventListener() {},
  })) as never;

  subscribedHandlers.current = [];
  call.mockReset();
  call.mockImplementation(async (cmd: string) => {
    if (cmd === 'profiles_list') return { activeProfileId: 'p1', profiles: [{ id: 'p1', name: 'Learner', color: '#000000', createdAt: 1, lastUsedAt: 1 }] };
    if (cmd === 'get_settings') return { theme: 'light', skin: 'classic', onboardingCompleted: true };
    if (cmd === 'omlx_status') return { installed: true, running: true, loadedModels: ['m'], activeModel: 'm', offlineMode: true };
    if (cmd === 'kiosk_status') return { active: false, configured: false };
    if (cmd === 'get_learner_profile') return { language: 'English', who: '', location: '', risk: '' };
    if (cmd === 'cast_status') return { running: false };
    if (cmd === 'list_conversations') return [];
    if (cmd === 'list_subjects_tree') return [];
    if (cmd === 'list_subjects') return [];
    if (cmd === 'list_explainers') return [];
    if (cmd === 'list_due_flashcards') return [];
    if (cmd === 'get_study_stats') return { totalExplainers: 1, dueFlashcards: 0 };
    if (cmd === 'list_pending_arrivals') return [];
    if (cmd === 'list_checkpoints') return [];
    if (cmd === 'app_update_resume') return { conversationId: null };
    if (cmd === 'syllabus_list') return { syllabi: [], pendingUndoBatchId: null };
    if (cmd === 'syllabus_get_active') return null;
    if (cmd === 'search_library') return [];
    if (cmd === 'get_explainer') {
      return {
        id: 'exp-waves',
        slug: 'standing-waves',
        title: 'Standing Waves Legacy Kit',
        kind: 'quiz',
        masteryScore: 0.8,
        dueCards: 2,
        currentVersion: 1,
        versions: [{ version: 1, note: 'Initial' }],
        links: [],
        store: {},
        pinned: false,
        subjectId: null,
        subjectName: 'Physics',
        topicId: null,
        topicName: null,
      };
    }
    if (cmd === 'open_explainer_showing') {
      return {
        url: 'about:blank',
        token: 'tok',
        sources: [],
        explainer: {
          id: 'exp-waves',
          slug: 'standing-waves',
          title: 'Standing Waves Legacy Kit',
          kind: 'quiz',
          masteryScore: 0.8,
          dueCards: 2,
          currentVersion: 1,
          versions: [{ version: 1, note: 'Initial' }],
          links: [],
          store: {},
          pinned: false,
          subjectId: null,
          subjectName: 'Physics',
          topicId: null,
          topicName: null,
        },
      };
    }
    if (cmd === 'export_sheet_mp4') return { filename: 'sheet-optics.mp4', ok: true };
    return null;
  });

  root = document.createElement('div');
  document.body.append(root);
});

afterEach(() => {
  render(null, root);
  root.remove();
  vi.restoreAllMocks();
});

const flush = () => act(async () => void (await new Promise((r) => setTimeout(r, 25))));

describe('SearchPalette Cmd+K Spotlight Launcher', () => {
  it('filters and executes keyboard-navigable quick actions without adding extra modal clutter', async () => {
    const onClose = vi.fn();
    const onToggleVoice = vi.fn();
    const onOpenKcMap = vi.fn();
    const onTeachBack = vi.fn();
    const onExportMp4 = vi.fn();
    const onOpenEngines = vi.fn();
    const onOpenProfile = vi.fn();
    const onOpenKiosk = vi.fn();

    await act(async () => {
      render(
        <SearchPalette
          subjects={[]}
          tutorName="Tutor"
          onClose={onClose}
          onPick={vi.fn()}
          onAsk={vi.fn()}
          onToggleVoice={onToggleVoice}
          onOpenKcMap={onOpenKcMap}
          onTeachBack={onTeachBack}
          onExportMp4={onExportMp4}
          onOpenEngines={onOpenEngines}
          onOpenProfile={onOpenProfile}
          onOpenKiosk={onOpenKiosk}
        />,
        root,
      );
    });
    await flush();

    // All 7 quick actions visible on empty query.
    const actionIds = [...root.querySelectorAll<HTMLElement>('.palette-action')].map((el) => el.dataset.actionId);
    expect(actionIds).toEqual(['voice', 'kc-map', 'teach-back', 'export-mp4', 'engines', 'profile', 'kiosk']);

    // Typing "mp4" narrows cleanly to Export Sheet MP4 and Enter runs it.
    const input = root.querySelector<HTMLInputElement>('.palette-input input')!;
    await act(async () => {
      input.value = 'mp4';
      input.dispatchEvent(new Event('input', { bubbles: true }));
    });
    await flush();
    expect(root.querySelectorAll('.palette-action')).toHaveLength(1);
    expect(root.querySelector('.palette-action')?.getAttribute('data-action-id')).toBe('export-mp4');

    await act(async () => {
      input.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));
    });
    expect(onClose).toHaveBeenCalledTimes(1);
    expect(onExportMp4).toHaveBeenCalledTimes(1);

    // Arrow navigation selects the second action cleanly on empty query.
    await act(async () => {
      input.value = '';
      input.dispatchEvent(new Event('input', { bubbles: true }));
    });
    await flush();
    await act(async () => {
      input.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowDown', bubbles: true }));
    });
    await act(async () => {
      input.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));
    });
    expect(onOpenKcMap).toHaveBeenCalledTimes(1);
  });

  it('matchQuickActions hides unfiltered actions when facet chips are active with empty text', () => {
    const actions = [
      { id: 'voice', label: 'Speak', meta: 'Voice', icon: 'mic' as const, keywords: 'voice mic', run: () => {} },
    ];
    expect(matchQuickActions(actions, '', false)).toHaveLength(1);
    expect(matchQuickActions(actions, '', true)).toHaveLength(0);
    expect(matchQuickActions(actions, '>voice', true)).toHaveLength(1);
  });
});

describe('<App /> LivingSheet coexistence & stage-pulse subscription', () => {
  it('surfaces incoming stageRpcOps on <LivingSheet> even while a legacy ExplainerStage is open, with non-destructive toggle and stage-pulse handling', async () => {
    await act(async () => {
      render(<App />, root);
    });
    await flush();

    // Deliver incoming external stageRpcOps with a WGSL shader + bet handle + live op.
    await act(async () => {
      for (const h of subscribedHandlers.current) {
        h.stageRpcOps?.({
          delta: {
            stageId: 'sheet-live-optics',
            seq: 1,
            ops: [
              { op: 'scene', title: 'Live Optics Sheet' },
              { op: 'stage.add', id: 'ray-1', label: 'Refracted Beam', body: 'Bends toward normal', truthClass: 'class_a' },
              { op: 'field', id: 'wave-shader', wgsl: '@fragment fn fs_main() -> @location(0) vec4<f32> { return vec4<f32>(1.0); }' },
              { op: 'handle', id: 'angle', param: 'angle', label: 'Angle', min: 0, max: 90, step: 5, value: 30 },
              { op: 'bet_gate', betId: 'bet-angle', targetControlId: 'angle', prompt: 'Predict critical angle', hiddenTruth: 45 },
            ],
          },
          betGate: true,
        });
      }
    });
    await flush();

    // LivingSheet mounts immediately with live op + real shader canvas + bet handle!
    const sheet = root.querySelector<HTMLElement>('section.living-sheet');
    expect(sheet).not.toBeNull();
    expect(sheet?.getAttribute('data-sheet-id')).toBe('sheet-live-optics');
    expect(sheet?.textContent).toContain('Live Optics Sheet');
    expect(sheet?.textContent).toContain('Refracted Beam');
    expect(sheet?.querySelector('canvas.ls-field-canvas')).not.toBeNull();

    // Open a legacy explainer via library/menu event while live ops exist -> toggle to legacy, then new stageRpcOps surfaces LivingSheet with pinned artifact!
    await act(async () => {
      for (const h of subscribedHandlers.current) {
        h.menu?.({ action: 'dock_continue', explainerId: 'standing-waves' });
      }
    });
    await flush();
    expect(root.querySelector('section.stage')).not.toBeNull();
    const returnBtn = root.querySelector<HTMLButtonElement>('button[data-action="return-living-sheet"]');
    expect(returnBtn).not.toBeNull();

    // Incoming stageRpcOps surfaces LivingSheet immediately with the legacy explainer pinned read-only alongside!
    await act(async () => {
      for (const h of subscribedHandlers.current) {
        h.stageRpcOps?.({
          delta: {
            stageId: 'sheet-live-optics',
            seq: 2,
            ops: [{ op: 'stage.add', id: 'ray-2', label: 'Total Internal Reflection' }],
          },
        });
      }
    });
    await flush();

    const coexistentSheet = root.querySelector<HTMLElement>('section.living-sheet');
    expect(coexistentSheet).not.toBeNull();
    expect(coexistentSheet?.textContent).toContain('Total Internal Reflection');
    const pinned = coexistentSheet?.querySelector<HTMLElement>('[data-artifact-id="legacy-explainer:exp-waves"]');
    expect(pinned).not.toBeNull();
    expect(pinned?.getAttribute('data-readonly')).toBe('true');
    expect(pinned?.textContent).toContain('Standing Waves Legacy Kit');

    // Clicking "Open full lesson" on the pinned card switches non-destructively back to ExplainerStage.
    await act(async () => {
      pinned?.querySelector<HTMLButtonElement>('button[data-action="open-pinned-artifact"]')?.click();
    });
    await flush();
    expect(root.querySelector('section.stage')).not.toBeNull();

    // Clicking "Living Sheet" pill in ExplainerStage switches right back to LivingSheet!
    await act(async () => {
      root.querySelector<HTMLButtonElement>('button[data-action="return-living-sheet"]')?.click();
    });
    await flush();
    expect(root.querySelector('section.living-sheet')).not.toBeNull();

    // `didactum:stage-pulse` sets visual pulse cue on `.app` and `<LivingSheet>`.
    await act(async () => {
      for (const h of subscribedHandlers.current) {
        h.stagePulse?.({ kind: 'snap', intensity: 0.9, durationMs: 250 });
      }
    });
    expect(root.querySelector('.app')?.getAttribute('data-stage-pulse')).toBe('snap');
    expect(root.querySelector('section.living-sheet')?.getAttribute('data-pulse-kind')).toBe('snap');

    // Clicking "Teach back" on LivingSheet prefills composer cleanly.
    await act(async () => {
      root.querySelector<HTMLButtonElement>('button[data-action="teach-back"]')?.click();
    });
    const composer = root.querySelector<HTMLTextAreaElement>('textarea');
    expect(composer?.value).toContain('Live Optics Sheet');

    // Committing a bet gate on LivingSheet fires `stage_pulse` feedback (`snap`).
    const angleInput = root.querySelector<HTMLInputElement>('[data-control-id="angle"] input[type="range"]')!;
    expect(angleInput).not.toBeNull();
    await act(async () => {
      angleInput.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowRight', bubbles: true }));
    });
    await act(async () => {
      angleInput.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));
    });
    expect(call).toHaveBeenCalledWith('stage_pulse', { kind: 'snap' });

    // Cmd+K opens unified Spotlight launcher and triggers `export_sheet_mp4`.
    await act(async () => {
      document.dispatchEvent(new KeyboardEvent('keydown', { key: 'k', metaKey: true, bubbles: true }));
    });
    await flush();
    const exportRow = root.querySelector<HTMLElement>('.palette-action[data-action-id="export-mp4"]');
    expect(exportRow).not.toBeNull();
    await act(async () => {
      exportRow!.click();
    });
    await flush();
    expect(call).toHaveBeenCalledWith(
      'export_sheet_mp4',
      expect.objectContaining({ sheetId: 'sheet-live-optics', title: 'Live Optics Sheet' }),
    );

    // Clicking "Open KC Map" transitions to ConceptGraph zoom-out lens.
    await act(async () => {
      root.querySelector<HTMLButtonElement>('button[data-action="open-kc-map"]')?.click();
    });
    await flush();
    expect(root.querySelector('.titlebar-title')?.textContent?.toLowerCase()).toContain('concept graph');
  });

  it('respects prefers-reduced-motion on didactum:stage-pulse', async () => {
    vi.stubGlobal('matchMedia', (query: string) => ({
      matches: query.includes('prefers-reduced-motion'),
      media: query,
      addEventListener: () => {},
      removeEventListener: () => {},
    }));

    await act(async () => {
      render(<App />, root);
    });
    await flush();

    await act(async () => {
      for (const h of subscribedHandlers.current) {
        h.stagePulse?.({ kind: 'thud', durationMs: 200 });
      }
    });
    expect(root.querySelector('.app')?.getAttribute('data-stage-pulse')).toBeNull();
    vi.unstubAllGlobals();
  });

  it('renders Op::Svg items on LivingSheet as isolated <img class="ls-op-svg" src="data:image/svg+xml,..."> without innerHTML', async () => {
    const svgMarkup = '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><circle cx="50" cy="50" r="24" fill="#38bdf8"/></svg>';
    await act(async () => {
      render(<App />, root);
    });
    await vi.waitFor(() => {
      expect(subscribedHandlers.current.length).toBeGreaterThan(0);
    });
    await flush();

    await act(async () => {
      for (const h of subscribedHandlers.current) {
        h.stageRpcOps?.({
          delta: {
            stageId: 'sheet-svg-view',
            seq: 1,
            ops: [
              { op: 'scene', title: 'Vector Proof' },
              { op: 'svg', id: 'svg-circle', label: 'Circle Proof', svg: svgMarkup, width: 100, height: 100 },
            ],
          },
        });
      }
    });
    await vi.waitFor(() => {
      expect(root.querySelector('img.ls-op-svg')).not.toBeNull();
    });

    const img = root.querySelector<HTMLImageElement>('img.ls-op-svg');
    expect(img).not.toBeNull();
    expect(img?.getAttribute('alt')).toBe('Circle Proof');
    expect(img?.getAttribute('src')?.startsWith('data:image/svg+xml;charset=utf-8,')).toBe(true);
    expect(img?.getAttribute('width')).toBe('100');
    expect(img?.getAttribute('height')).toBe('100');
  });
});
