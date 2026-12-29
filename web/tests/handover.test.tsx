// @vitest-environment jsdom
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';
import { decideHandover, type Arrival, type PaneFacts } from '../src/lib/handover';
import type { ChatMessage, Conversation, ExplainerDetail, Showing } from '../src/types';
import {
  answerCalls,
  emitLibraryChanged,
  emitStageRpcOps,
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

// The stage loads its runtime lazily; loaded here, it never arrives after jsdom is gone.
beforeAll(async () => void (await import('../../runtime/src/stage.ts' as string)));

const basePane: PaneFacts = {
  view: 'stage',
  openId: 'exp-1',
  openSlug: 'gravity',
  inUse: false,
  casting: false,
  typing: false,
  followedInTurn: null,
};

const baseArrival: Arrival = {
  id: 'exp-2',
  slug: 'photosynthesis',
  version: 1,
  title: 'Photosynthesis',
  kind: 'lesson',
  fromTurn: true,
};

describe('decideHandover', () => {
  it('what is in use is never replaced', () => {
    const cases: Array<[string, Partial<PaneFacts>, Partial<Arrival>, 'follow' | 'hold']> = [
      ['idle Library', { view: 'library', openId: null, openSlug: null }, {}, 'follow'],
      ['draft page', { view: 'draft', openId: null, openSlug: null }, {}, 'follow'],
      ['concept graph', { view: 'graph', openId: null, openSlug: null }, {}, 'follow'],
      ['living sheet', { view: 'sheet', openId: null, openSlug: null }, {}, 'follow'],
      ['untouched lesson and own turn', { view: 'stage', inUse: false }, { fromTurn: true }, 'follow'],
      ['untouched lesson and outside agent', { view: 'stage', inUse: false }, { fromTurn: false }, 'hold'],
      ['touched lesson (mid-quiz)', { view: 'stage', inUse: true }, { fromTurn: true }, 'hold'],
      ['narration started', { view: 'stage', inUse: true }, { fromTurn: true }, 'hold'],
      ['casting', { view: 'library', openId: null, openSlug: null, casting: true }, { fromTurn: true }, 'hold'],
      ['cast view', { view: 'cast', openId: null, openSlug: null }, { fromTurn: true }, 'hold'],
      ['review', { view: 'review', openId: null, openSlug: null }, { fromTurn: true }, 'hold'],
      ['source', { view: 'source', openId: 'exp-1', openSlug: 'gravity' }, { fromTurn: true }, 'hold'],
      ['typing in pane', { view: 'library', openId: null, openSlug: null, typing: true }, { fromTurn: true }, 'hold'],
      ['this chat’s background build', { view: 'library', conversationId: 'c1' }, { background: true, conversationId: 'c1', fromTurn: false }, 'follow'],
      ['another chat’s background build', { view: 'library', conversationId: 'c2' }, { background: true, conversationId: 'c1', fromTurn: false }, 'hold'],
      ['a build over the live sheet', { view: 'sheet', conversationId: 'c1' }, { background: true, conversationId: 'c1', fromTurn: false }, 'follow'],
      ['a build over an untouched stage board', { view: 'stage', inUse: false, conversationId: 'c1' }, { background: true, conversationId: 'c1', fromTurn: false }, 'follow'],
      ['a build over an answered board', { view: 'stage', inUse: true, board: true, conversationId: 'c1' }, { background: true, conversationId: 'c1', fromTurn: false }, 'follow'],
      ['a build over a lesson in use', { view: 'stage', inUse: true, conversationId: 'c1' }, { background: true, conversationId: 'c1', fromTurn: false }, 'hold'],
      ['a build while typing in a stage input', { view: 'stage', typing: true, conversationId: 'c1' }, { background: true, conversationId: 'c1', fromTurn: false }, 'hold'],
      ['a build while casting', { view: 'sheet', casting: true, conversationId: 'c1' }, { background: true, conversationId: 'c1', fromTurn: false }, 'hold'],
      ['a build while in review', { view: 'review', conversationId: 'c1' }, { background: true, conversationId: 'c1', fromTurn: false }, 'hold'],
      ['a build while viewing a source', { view: 'source', conversationId: 'c1' }, { background: true, conversationId: 'c1', fromTurn: false }, 'hold'],
      ['a build with missing conversationId', { view: 'sheet', conversationId: 'c1' }, { background: true, conversationId: undefined, fromTurn: false }, 'hold'],
      ['second artifact of one turn', { view: 'stage', inUse: false, followedInTurn: 'exp-1' }, { fromTurn: true }, 'hold'],
      ['newer version of an untouched lesson', { view: 'stage', inUse: false }, { id: 'exp-1', slug: 'gravity', version: 2, fromTurn: false }, 'follow'],
      ['newer version of a touched lesson', { view: 'stage', inUse: true }, { id: 'exp-1', slug: 'gravity', version: 2, fromTurn: true }, 'hold'],
    ];

    for (const [label, paneDelta, arrivalDelta, expected] of cases) {
      expect(
        decideHandover({ ...basePane, ...paneDelta }, { ...baseArrival, ...arrivalDelta }),
        label,
      ).toBe(expected);
    }
  });
});

const makeShowing = (detail: ExplainerDetail, version: number): Showing => ({
  token: `tok-${detail.id}-v${version}`,
  url: `http://127.0.0.1:4123/s/tok-${detail.id}-v${version}/v/${version}/`,
  explainer: detail,
});

describe('App handover', () => {
  let root: HTMLDivElement;
  let explainersDb: Map<string, ExplainerDetail>;
  let trailDb: Map<string, unknown[]>;

  const findExplainer = (idOrSlug: unknown) =>
    explainersDb.get(String(idOrSlug)) ?? [...explainersDb.values()].find((e) => e.slug === idOrSlug);

  beforeEach(() => {
    root = setupApp();
    explainersDb = new Map([
      ['exp-1', makeExplainer('exp-1', 'gravity', 'Gravity & Orbits')],
      ['exp-2', makeExplainer('exp-2', 'photosynthesis', 'Photosynthesis')],
    ]);
    const conversations: Conversation[] = [
      { id: 'conv-1', title: 'Physics Study', subjectId: null, activeExplainerId: null, messageCount: 1, createdAt: 1, updatedAt: 2 },
    ];
    const messages: ChatMessage[] = [
      { id: 'm1', conversationId: 'conv-1', role: 'user', content: 'Explain gravity', reasoning: null, toolCalls: [], attachments: [], createdAt: 1 },
    ];
    trailDb = new Map();
    answerCalls({
      list_explainers: () => [...explainersDb.values()],
      list_conversations: () => [...conversations],
      list_conversation_trail: (args) => [...(trailDb.get(String(args.conversationId)) ?? [])],
      list_messages: (args) => (args.conversationId === 'conv-1' ? [...messages] : []),
      get_explainer: (args) => {
        const found = findExplainer(args.idOrSlug);
        if (!found) throw Object.assign(new Error('not found'), { code: 'not_found' });
        return found;
      },
      open_explainer_showing: (args) => {
        const found = findExplainer(args.idOrSlug);
        if (!found) throw new Error(`unknown explainer ${args.idOrSlug}`);
        return makeShowing(found, typeof args.version === 'number' ? args.version : found.currentVersion);
      },
    });
  });

  afterEach(() => teardownApp(root));

  it('filing a lesson leaves the pane alone', async () => {
    await act(() => void render(<App />, root));
    await settle();

    await emitLibraryChanged({
      explainerId: 'exp-2',
      slug: 'photosynthesis',
      version: 1,
      fresh: true,
      title: 'Photosynthesis',
    });
    expect(root.querySelector<HTMLIFrameElement>('iframe')?.src).toBe(
      'http://127.0.0.1:4123/s/tok-exp-2-v1/v/1/',
    );

    // Filing exp-1 emits libraryChanged with version but without fresh.
    await emitLibraryChanged({ explainerId: 'exp-1', slug: 'gravity', version: 1 });
    expect(root.querySelector<HTMLIFrameElement>('iframe')?.src).toBe(
      'http://127.0.0.1:4123/s/tok-exp-2-v1/v/1/',
    );
    expect(root.querySelector('.pane-line')).toBeNull();
  });

  it('a lesson in use stays and the new one is announced', async () => {
    await act(() => void render(<App />, root));
    await settle();

    // Select the conversation so tutor events drive an active turn.
    await openChat(root, 'Physics Study');

    // Open exp-2, then mark it in use by focusing its iframe and blurring window.
    await emitLibraryChanged({
      explainerId: 'exp-2',
      slug: 'photosynthesis',
      version: 1,
      fresh: true,
      title: 'Photosynthesis',
    });
    const frame = root.querySelector<HTMLIFrameElement>('iframe')!;
    expect(frame.src).toBe('http://127.0.0.1:4123/s/tok-exp-2-v1/v/1/');

    await touch(frame);

    // Start an active turn and finish exp-1 during it.
    await emitTutor({
      type: 'tool_started',
      conversation_id: 'conv-1',
      tool_id: 't-create',
      name: 'make',
      kind: 'lesson',
    });
    await emitLibraryChanged({
      explainerId: 'exp-1',
      slug: 'gravity',
      version: 1,
      fresh: true,
      title: 'Gravity & Orbits',
    });
    await emitTutor({
      type: 'tool_finished',
      conversation_id: 'conv-1',
      record: {
        id: 't-create',
        name: 'create_explainer',
        summary: 'Built Gravity & Orbits',
        explainerId: 'exp-1',
        ok: true,
      },
    });

    // The page in use stays; the new one is announced in .pane-line and the status region.
    expect(root.querySelector<HTMLIFrameElement>('iframe')?.src).toBe(
      'http://127.0.0.1:4123/s/tok-exp-2-v1/v/1/',
    );
    const paneLine = root.querySelector('.pane-line');
    expect(paneLine).not.toBeNull();
    expect(root.querySelector('.pane-line-wrap')?.classList.contains('inline')).toBe(false);
    expect(paneLine!.textContent).toContain('Gravity & Orbits');
    expect(root.querySelector('.pane-line-wrap [role="status"]')?.textContent).toContain('Gravity & Orbits');

    // Clicking Open hands over to exp-1 and clears .pane-line.
    const openBtn = paneLine!.querySelector<HTMLButtonElement>('button:not(.icon-button)')!;
    await act(() => void openBtn.click());
    await settle();

    expect(root.querySelector<HTMLIFrameElement>('iframe')?.src).toBe(
      'http://127.0.0.1:4123/s/tok-exp-1-v1/v/1/',
    );
    expect(root.querySelector('.pane-line')).toBeNull();
  });

  it('a held new version is reachable from the timeline', async () => {
    await act(() => void render(<App />, root));
    await settle();
    const card = [...root.querySelectorAll<HTMLButtonElement>('.card .card-open')].find((c) =>
      c.textContent?.includes('Gravity'),
    )!;
    await act(() => void card.click());
    await settle();
    const frame = root.querySelector<HTMLIFrameElement>('iframe')!;
    await touch(frame);

    explainersDb.set('exp-1', makeExplainer('exp-1', 'gravity', 'Gravity & Orbits', 2));
    await emitLibraryChanged({
      explainerId: 'exp-1',
      slug: 'gravity',
      version: 2,
      fresh: true,
      title: 'Gravity & Orbits',
    });
    await act(async () => {
      await new Promise((r) => setTimeout(r, 200));
    });
    await settle();

    expect(root.querySelector('.pane-line')?.textContent).toContain('Gravity & Orbits');
    await act(() => void root.querySelector<HTMLButtonElement>('.pane-line .icon-button')!.click());
    await settle();
    expect(root.querySelector('.pane-line')).toBeNull();

    const slider = root.querySelector<HTMLInputElement>('.timeline input[type="range"]')!;
    expect(slider).not.toBeNull();
    expect(slider.value).toBe('0');
    expect(slider.max).toBe('1');

    await act(() => {
      slider.value = '1';
      slider.dispatchEvent(new Event('input', { bubbles: true }));
    });
    await act(async () => {
      await new Promise((r) => setTimeout(r, 100));
    });
    await settle();
    expect(root.querySelector<HTMLIFrameElement>('iframe')?.src).toBe(
      'http://127.0.0.1:4123/s/tok-exp-1-v2/v/2/',
    );
  });

  it('places arrivals and live work inline in the trail bar row when the trail bar is visible', async () => {
    const nowSec = Math.floor(Date.now() / 1000);
    trailDb.set('conv-1', [
      {
        id: 't1',
        conversationId: 'conv-1',
        seq: 1,
        explainerId: 'exp-2',
        slug: 'photosynthesis',
        title: 'Photosynthesis',
        kind: 'lesson',
        version: 1,
        currentVersion: 1,
        origin: 'made',
        messageId: 'm1',
        deleted: false,
        createdAt: nowSec,
      },
      {
        id: 't2',
        conversationId: 'conv-1',
        seq: 2,
        explainerId: 'exp-1',
        slug: 'gravity',
        title: 'Gravity & Orbits',
        kind: 'quiz',
        version: 1,
        currentVersion: 1,
        origin: 'made',
        messageId: 'm1',
        deleted: false,
        createdAt: nowSec + 1,
      },
    ]);

    await act(() => void render(<App />, root));
    await settle();

    await openChat(root, 'Physics Study');

    await emitLibraryChanged({
      explainerId: 'exp-2',
      slug: 'photosynthesis',
      version: 1,
      fresh: true,
      title: 'Photosynthesis',
    });
    const frame = root.querySelector<HTMLIFrameElement>('iframe')!;
    await touch(frame);

    // Live work streams inline in the same .stage-bar row as .trail-bar.
    await emitTutor({
      type: 'drafting',
      conversation_id: 'conv-1',
      draft_id: 'd-live-1',
      tool: 'create_explainer',
      title: 'Orbital Mechanics',
      outline: ['Kepler laws'],
      items: 0,
    });
    const stageBar = root.querySelector('.stage-bar');
    expect(stageBar).not.toBeNull();
    expect(stageBar!.querySelector('.trail-bar')).not.toBeNull();
    expect(stageBar!.querySelector('.pane-line-wrap.inline:not(.is-empty) .pane-line-work')).not.toBeNull();

    // A held arrival also stays inline in the same .stage-bar row.
    await emitLibraryChanged({
      explainerId: 'exp-1',
      slug: 'gravity',
      version: 1,
      fresh: true,
      title: 'Gravity & Orbits',
    });
    expect(stageBar!.querySelector('.pane-line-wrap.inline:not(.is-empty) .pane-line')).not.toBeNull();
  });

  it('clears a held arrival when the frame reaches that version and re-announces identical arrival text', async () => {
    await act(() => void render(<App />, root));
    await settle();
    const card = [...root.querySelectorAll<HTMLButtonElement>('.card .card-open')].find((c) =>
      c.textContent?.includes('Gravity'),
    )!;
    await act(() => void card.click());
    await settle();
    const frame = root.querySelector<HTMLIFrameElement>('iframe')!;
    await touch(frame);

    explainersDb.set('exp-1', makeExplainer('exp-1', 'gravity', 'Gravity & Orbits', 2));
    await emitLibraryChanged({
      explainerId: 'exp-1',
      slug: 'gravity',
      version: 2,
      fresh: true,
      title: 'Gravity & Orbits',
    });
    await act(async () => {
      await new Promise((r) => setTimeout(r, 150));
    });
    await settle();

    const status = root.querySelector('.pane-line-wrap [role="status"]')!;
    const announced = status.textContent;
    expect(announced).toContain('Gravity & Orbits');
    const firstNode = status.firstElementChild;
    expect(firstNode).not.toBeNull();

    // A second arrival with identical text (v3 of the same lesson) clears and re-announces.
    explainersDb.set('exp-1', makeExplainer('exp-1', 'gravity', 'Gravity & Orbits', 3));
    await emitLibraryChanged({
      explainerId: 'exp-1',
      slug: 'gravity',
      version: 3,
      fresh: true,
      title: 'Gravity & Orbits',
    });
    // Wait a frame for the clear -> re-insert cycle to complete.
    await act(async () => {
      await new Promise((r) => setTimeout(r, 150));
    });
    await settle();

    expect(status.textContent).toBe(announced);
    expect(status.firstElementChild).not.toBe(firstNode);
    expect(root.querySelector('.pane-line')?.textContent).toContain('Gravity & Orbits');

    // Step the frame itself forward to v2 via the timeline (still < v3: line stays), then to v3 (line clears).
    const slider = () => root.querySelector<HTMLInputElement>('.timeline input[type="range"]')!;
    expect(slider()).not.toBeNull();
    await act(() => {
      slider().value = '1';
      slider().dispatchEvent(new Event('input', { bubbles: true }));
    });
    await settle();
    expect(root.querySelector<HTMLIFrameElement>('iframe')?.src).toBe(
      'http://127.0.0.1:4123/s/tok-exp-1-v2/v/2/',
    );
    expect(root.querySelector('.pane-line')).not.toBeNull();

    await act(() => {
      slider().value = '2';
      slider().dispatchEvent(new Event('input', { bubbles: true }));
    });
    await settle();
    expect(root.querySelector<HTMLIFrameElement>('iframe')?.src).toBe(
      'http://127.0.0.1:4123/s/tok-exp-1-v3/v/3/',
    );
    expect(root.querySelector('.pane-line')).toBeNull();
  });

  it('auto-opens a finished background lesson over an active interim board and clears any held button', async () => {
    const assistantMsg: ChatMessage = {
      id: 'm-interim',
      conversationId: 'conv-1',
      role: 'assistant',
      content: 'We will trace the loop. More detail after the board.',
      reasoning: null,
      toolCalls: [],
      attachments: [],
      createdAt: 2,
    };
    answerCalls({
      list_explainers: () => [...explainersDb.values()],
      list_conversations: () => [
        { id: 'conv-1', title: 'Physics Study', subjectId: null, activeExplainerId: null, messageCount: 2, createdAt: 1, updatedAt: 2 },
      ],
      list_conversation_trail: () => [],
      list_messages: (args) => (args.conversationId === 'conv-1' ? [assistantMsg] : []),
      get_explainer: (args) => {
        const found = findExplainer(args.idOrSlug);
        if (!found) throw Object.assign(new Error('not found'), { code: 'not_found' });
        return found;
      },
      open_explainer_showing: (args) => {
        const found = findExplainer(args.idOrSlug);
        if (!found) throw new Error(`unknown explainer ${args.idOrSlug}`);
        return makeShowing(found, typeof args.version === 'number' ? args.version : found.currentVersion);
      },
    });

    await act(() => void render(<App />, root));
    await settle();
    await openChat(root, 'Physics Study');

    // Emit an interim stage board with a wait gate and settle the turn.
    await emitTutor({
      type: 'stage_ops',
      conversation_id: 'conv-1',
      delta: {
        stageId: 's-interim',
        seq: 1,
        ir: 1,
        frame: '',
        ops: [{ op: 'scene', title: 'Hydrogen cycle' }, { op: 'gate', n: 1, wait: 'next' }],
      },
      bet_gate: true,
    });
    await emitTutor({
      type: 'text_delta',
      conversation_id: 'conv-1',
      delta: assistantMsg.content,
    });
    await emitTutor({ type: 'done', conversation_id: 'conv-1', message_id: 'm-interim' });
    await act(async () => {
      await new Promise((r) => setTimeout(r, 40));
    });
    await settle();

    // Hold button is active while the interim board is open and shows non-gambling copy.
    const holdBtn = root.querySelector('button.stage-bet-hold');
    expect(holdBtn).not.toBeNull();
    expect(holdBtn!.textContent).toBe('Skip & show explanation');

    // Background lesson build for the active conversation completes -> opens automatically and clears hold.
    await emitLibraryChanged({
      explainerId: 'exp-2',
      slug: 'photosynthesis',
      version: 1,
      fresh: true,
      title: 'Photosynthesis',
      buildId: 'bld-1',
      conversationId: 'conv-1',
    });
    await settle();

    expect(root.querySelector<HTMLIFrameElement>('iframe')?.src).toBe(
      'http://127.0.0.1:4123/s/tok-exp-2-v1/v/1/',
    );
    expect(root.querySelector('.pane-line')).toBeNull();
    expect(root.querySelector('button.stage-bet-hold')).toBeNull();
    expect(root.textContent).toContain('More detail after the board.');
  });

  it('dismisses an unsettled streaming board when a background lesson auto-opens', async () => {
    await act(() => void render(<App />, root));
    await settle();
    await openChat(root, 'Physics Study');

    await emitTutor({
      type: 'stage_ops',
      conversation_id: 'conv-1',
      delta: {
        stageId: 's-live',
        seq: 1,
        ir: 1,
        frame: '',
        ops: [{ op: 'scene', title: 'Interim Loop' }, { op: 'gate', n: 1, wait: 'next' }],
      },
      bet_gate: true,
    });
    expect(root.querySelector('[data-stage-live="true"]')).not.toBeNull();

    await emitLibraryChanged({
      explainerId: 'exp-2',
      slug: 'photosynthesis',
      version: 1,
      fresh: true,
      title: 'Photosynthesis',
      buildId: 'bld-live',
      conversationId: 'conv-1',
    });
    await settle();

    expect(root.querySelector<HTMLIFrameElement>('iframe')?.src).toBe(
      'http://127.0.0.1:4123/s/tok-exp-2-v1/v/1/',
    );
    // A late delta on the dismissed turn must not take the lesson back over or keep Living Sheet alive.
    await emitTutor({
      type: 'stage_ops',
      conversation_id: 'conv-1',
      delta: {
        stageId: 's-live',
        seq: 2,
        ir: 1,
        frame: '',
        ops: [{ op: 'put', id: 'late', label: 'Late node' }],
      },
    });
    expect(root.querySelector<HTMLIFrameElement>('iframe')?.src).toBe(
      'http://127.0.0.1:4123/s/tok-exp-2-v1/v/1/',
    );
    expect(root.querySelector('button[data-action="return-living-sheet"]')).toBeNull();

    // Closing the finished lesson must NOT resurrect the interim board.
    const closeBtn = root.querySelector<HTMLButtonElement>('.stage-col button[aria-label*="Close"]')!;
    expect(closeBtn).not.toBeNull();
    await act(() => void closeBtn.click());
    await settle();
    expect(root.querySelector('[data-stage-live="true"]')).toBeNull();
  });

  it('dismisses an RPC live board when a background lesson auto-opens', async () => {
    await act(() => void render(<App />, root));
    await settle();
    await openChat(root, 'Physics Study');

    await emitStageRpcOps({
      delta: {
        stageId: 's-rpc',
        seq: 1,
        ir: 1,
        frame: '',
        ops: [{ op: 'scene', title: 'RPC Loop' }, { op: 'put', id: 'r1', label: 'Ocean' }],
      },
    });
    expect(root.querySelector('[data-stage-live="true"]')).not.toBeNull();

    await emitLibraryChanged({
      explainerId: 'exp-1',
      slug: 'gravity',
      version: 1,
      fresh: true,
      title: 'Gravity & Orbits',
      buildId: 'bld-rpc',
      conversationId: 'conv-1',
    });
    await settle();

    expect(root.querySelector<HTMLIFrameElement>('iframe')?.src).toBe(
      'http://127.0.0.1:4123/s/tok-exp-1-v1/v/1/',
    );
    expect(root.querySelector('button[data-action="return-living-sheet"]')).toBeNull();

    const closeBtn = root.querySelector<HTMLButtonElement>('.stage-col button[aria-label*="Close"]')!;
    expect(closeBtn).not.toBeNull();
    await act(() => void closeBtn.click());
    await settle();
    expect(root.querySelector('[data-stage-live="true"]')).toBeNull();
  });
});
