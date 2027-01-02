// @vitest-environment jsdom
// The personal window with everything a brand can turn on: first run, Tasks, visuals, licence.
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { EventHandlers } from '../src/api';
import { App } from '../src/app';
import type { FolderTask, InstallProgress, LicenseStatus } from '../src/types';
import { call, emit, stubDom } from './appHarness';

const licensed = vi.hoisted(() => ({ on: true }));
vi.mock('../src/brand.generated', async (original) => {
  const real = await original<typeof import('../src/brand.generated')>();
  return {
    ...real,
    PRODUCT: {
      ...real.PRODUCT,
      profile: 'personal',
      modes: ['chat', 'tasks', 'code'],
      defaultMode: 'chat',
      get licenseEnabled() {
        return licensed.on;
      },
      apiBase: 'https://api.example.test',
      portalUrl: 'https://example.test/account',
      optionalProducers: ['diagrams', 'slides'],
      fastBadgeTokS: 100,
      fastBadgeLabel: 'Rapid',
      fastBadgeIcon: '/fast-icon.svg',
    },
  };
});
vi.mock('../src/api', async () => (await import('./appHarness')).apiMock);
vi.mock('../src/hooks/useAppUpdate', async () => (await import('./appHarness')).updateMock);

const model = {
  id: 'm', repoId: 'o/m', displayName: 'Swift 9B', shortName: 'Swift', family: 'qwen', familyLabel: 'Qwen', sizeGb: 9, minRamGb: 16,
  supportsVision: false, recommendedForHost: true, deepestForHost: false, decodeTokS: 118, shortOfRam: false, fitLabel: '', tier: 'fast',
  intelligenceGrade: 3, speedGrade: 5, isFastBadge: true, speedMeasured: false,
};

let installed: boolean;
let answers: Record<string, (args: Record<string, unknown>) => unknown>;
let root: HTMLDivElement;
let store: Map<string, string>;

const settle = () => act(() => new Promise<void>((resolve) => setTimeout(resolve, 0)));
const tell = async <K extends keyof EventHandlers>(name: K, payload: Parameters<NonNullable<EventHandlers[K]>>[0]) => {
  await act(() => void emit(name, payload));
  await settle();
};
const button = (name: string) =>
  [...root.querySelectorAll<HTMLButtonElement>('button')].find((b) => b.textContent!.trim() === name || b.getAttribute('aria-label') === name);
const press = async (name: string) => {
  const found = button(name);
  if (!found) throw new Error(`no button “${name}” in: ${root.textContent}`);
  await act(() => void found.click());
  await settle();
};
const type = (el: HTMLInputElement | HTMLTextAreaElement, value: string) => {
  el.value = value;
  return act(() => void el.dispatchEvent(new Event('input', { bubbles: true })));
};
const open = async () => {
  await act(() => void render(<App />, root));
  await settle();
};

beforeEach(() => {
  stubDom();
  store = new Map();
  vi.stubGlobal('localStorage', {
    getItem: (k: string) => store.get(k) ?? null,
    setItem: (k: string, v: string) => void store.set(k, v),
    removeItem: (k: string) => void store.delete(k),
  });
  installed = true;
  licensed.on = true;
  answers = {
    local_engine_models: () => [{ ...model, installed, localPath: installed ? '/m' : null }],
    local_engine_status: () => ({ installed: true, running: installed, activeModel: installed ? 'o/m' : null, offlineMode: true, hardware: { totalRamGb: 48 } }),
    get_settings: () => ({ telemetryEnabled: false, customInstructions: null, keepAwake: true }),
    license_status: () => ({ state: 'free', unlocked: false, plan: null }),
    list_conversations: () => [],
    create_conversation: () => ({ id: 'c1', title: 'New' }),
    send_chat_message: () => ({ userMessage: { id: 'u', role: 'user', content: 'hi', attachments: [], toolCalls: [] } }),
  };
  call.mockReset();
  call.mockImplementation(async (cmd: string, args: Record<string, unknown> = {}) => answers[cmd]?.(args) ?? null);
  root = document.body.appendChild(document.createElement('div'));
});
afterEach(() => {
  render(null, root);
  root.remove();
  vi.unstubAllGlobals();
});

describe('the first run', () => {
  it('measures this Mac, offers its model, downloads it with a pause, and offers a first message', async () => {
    installed = false;
    const mac = { chip: 'Apple M4 Pro', ramGb: 48, macosVersion: '27', measured: null };
    let measured!: (report: unknown) => void;
    answers.hardware_bench = () => mac;
    answers.hardware_tune = () => new Promise((resolve) => (measured = resolve));
    await open();
    expect(root.querySelector('.first-run')!.textContent).toContain('Tuning for your Apple M4 Pro (48 GB)…');
    await act(() => measured({ ...mac, probeWritesBytes: 0 }));
    await settle();
    const card = root.querySelector('.first-run')!;
    expect(card.textContent).toContain('Ready · 0 B SSD writes verified');
    expect(card.textContent).toContain('Swift 9B');
    expect([...card.querySelectorAll('.grade')].map((g) => g.getAttribute('aria-label'))).toEqual([
      'Intelligence: 3 of 5',
      'Speed: 5 of 5, About 118 tok/s on this Mac',
    ]);
    expect(card.querySelector('.fast-badge')!.textContent).toContain('Rapid');
    expect(card.querySelector('.fast-badge img')).toBeNull();
    const badgeIcon = card.querySelector<HTMLElement>('.fast-badge-icon')!;
    expect(badgeIcon).toBeTruthy();
    expect(badgeIcon.style.maskImage || badgeIcon.getAttribute('style')).toContain('/fast-icon.svg');

    let stop!: (reason: unknown) => void;
    let arrive!: (value: unknown) => void;
    answers.local_engine_download_model = () => new Promise((resolve, reject) => ([arrive, stop] = [resolve, reject]));
    const now = vi.spyOn(Date, 'now');
    await press('Download & Start');
    expect(root.querySelectorAll('.spots li')).toHaveLength(3);
    const at = async (ms: number, done: number) => {
      now.mockReturnValue(ms);
      const progress: InstallProgress = { stage: 'downloading', message: '', percent: done / 9e7, bytesDone: done, bytesTotal: 9e9, done: false, error: null };
      await tell('installProgress', progress);
    };
    await at(1_000_000, 3e9);
    await at(1_004_000, 3.2e9);
    now.mockRestore();
    // 200 MB in 4 s, 5.8 GB to go.
    expect(root.querySelector('.install-progress-facts')!.textContent).toMatch(/50 MB\/s · 2 min left/);

    answers.local_engine_pause_download = () => ({ paused: true });
    await press('Pause');
    await tell('installProgress', { stage: 'paused', message: '', percent: null, bytesDone: null, bytesTotal: null, done: true, error: null });
    await act(() => stop(Object.assign(new Error('paused'), { code: 'cancelled' })));
    await settle();
    expect(root.querySelector('.install-progress')!.textContent).toContain('36%');
    expect(root.querySelector('.install-progress-facts')!.textContent).toContain('Paused');

    await press('Resume');
    expect(call.mock.calls.filter(([cmd]) => cmd === 'local_engine_download_model')).toHaveLength(2);
    installed = true;
    answers.local_engine_set_active_model = answers.local_engine_start = answers.local_engine_status!;
    await act(() => arrive({ ...model, installed: true }));
    await settle();
    expect(root.querySelector('.first-run')).toBeNull();
    await press('Plan three days in Lisbon');
    expect(call).toHaveBeenCalledWith('send_chat_message', expect.objectContaining({ content: 'Plan three days in Lisbon' }));
    expect(root.querySelector('.first-reply')).toBeNull();
  });

  it('cancelling a paused download calls backend cancel_download to clean staging', async () => {
    installed = false;
    let stop!: (reason: unknown) => void;
    answers.local_engine_download_model = () => new Promise((_, reject) => (stop = reject));
    answers.local_engine_pause_download = () => ({ paused: true });
    answers.local_engine_cancel_download = () => ({ cancelled: true });
    await open();

    await press('Download & Start');
    await tell('installProgress', { stage: 'downloading', message: '', percent: 35, bytesDone: 3e9, bytesTotal: 9e9, done: false, error: null });
    await press('Pause');
    await tell('installProgress', { stage: 'paused', message: '', percent: null, bytesDone: null, bytesTotal: null, done: true, error: null });
    await act(() => stop(Object.assign(new Error('paused'), { code: 'cancelled' })));
    await settle();

    expect(button('Resume')).toBeTruthy();
    await press('Cancel');
    expect(call).toHaveBeenCalledWith('local_engine_cancel_download', { repoId: 'o/m' });
    expect(button('Resume')).toBeUndefined();
    expect(root.querySelector('.install-progress')).toBeNull();
  });

  it('keeps FirstReply across view switches during download and via Choose another model', async () => {
    installed = false;
    let arrive!: (value: unknown) => void;
    answers.local_engine_download_model = () => new Promise((resolve) => (arrive = resolve));
    answers.local_engine_set_active_model = answers.local_engine_start = () => ({ installed: true, running: true, activeModel: 'o/m', offlineMode: true, hardware: { totalRamGb: 48 } });
    answers.tasks_state = () => ({ folder: null, status: 'ready', kind: null, instruction: '', steps: [], answer: '', changes: [], skipped: [], canUndo: false, error: null });
    await open();

    // Switch away to Tasks while the first model downloads, then return to Chat.
    await press('Download & Start');
    await press('Tasks');
    installed = true;
    await act(() => arrive({ ...model, installed: true }));
    await settle();
    await press('Chat');
    expect(root.querySelector('.first-reply')).toBeTruthy();
    await press('Skip');
    expect(root.querySelector('.first-reply')).toBeNull();

    // Also works when picking an alternate model via "Choose another model".
    render(null, root);
    installed = false;
    const alt = { ...model, id: 'alt', repoId: 'o/alt', displayName: 'Alt 12B', recommendedForHost: false };
    answers.local_engine_models = () => [
      { ...model, installed: false, localPath: null },
      { ...alt, installed, localPath: installed ? '/alt' : null },
    ];
    answers.local_engine_status = () => ({ installed: true, running: installed, loadedModels: [], activeModel: installed ? 'o/alt' : null, offlineMode: true, hardware: { totalRamGb: 48 } });
    answers.local_engine_download_model = () => new Promise((resolve) => (arrive = resolve));
    await open();
    await press('Choose another model');
    const altRow = root.querySelector<HTMLButtonElement>('[data-model="alt"]')!;
    await act(() => void altRow.click());
    await settle();
    installed = true;
    await act(() => arrive({ ...alt, installed: true }));
    await settle();
    expect(root.querySelector('.first-reply')).toBeTruthy();
  });
});

describe('Tasks', () => {
  const task = (over: Partial<FolderTask>): FolderTask => ({
    folder: { name: 'Receipts', path: '/f/Receipts' }, status: 'ready', kind: null, instruction: '', steps: [], answer: '', changes: [], skipped: [], canUndo: false, error: null, ...over,
  });
  const line = { added: 1, removed: 1, applied: false, refused: null, from: null, diff: [{ sign: '-', text: 'old' }, { sign: '+', text: 'new' }] } as const;

  it('works on a picked folder and writes only what was agreed to', async () => {
    answers.tasks_state = () => task({ folder: null });
    answers.tasks_pick_folder = () => task({});
    answers.tasks_run = () => task({ status: 'running', kind: 'transform', instruction: 'fix it', steps: [{ id: 'look', state: 'running', path: null, count: null }] });
    await open();
    expect([...root.querySelectorAll('.work-modes button')].map((b) => b.textContent)).toEqual(['Chat', 'Tasks', 'Code']);
    await press('Tasks');
    await press('Choose a folder');
    await press('Change files');
    expect(button('Start')!.disabled).toBe(true);
    await type(root.querySelector('.task-form textarea')!, 'fix it');
    await press('Start');
    expect(call).toHaveBeenCalledWith('tasks_run', { kind: 'transform', instruction: 'fix it', producers: ['diagrams', 'slides'] });
    expect(root.querySelector('.task-steps [data-state="running"]')!.textContent).toBe('Look through the folder');

    await tell('task', task({
      status: 'review',
      kind: 'transform',
      steps: [{ id: 'look', state: 'done', path: null, count: 3 }],
      changes: [
        { ...line, id: 0, action: 'edit', path: 'a.md', diff: [...line.diff] },
        { ...line, id: 1, action: 'edit', path: 'b.md', diff: [...line.diff] },
        { ...line, id: 2, action: 'edit', path: 'c.md', diff: [...line.diff], refused: 'changed' },
      ],
    }));
    expect(root.querySelector('.task-change .add')!.textContent).toContain('+ new');
    expect(root.textContent).toContain('Changed since it was read');
    expect(call.mock.calls.some(([cmd]) => cmd === 'tasks_apply')).toBe(false);
    await act(() => void root.querySelector<HTMLInputElement>('[aria-label="Include b.md"]')!.click());
    answers.tasks_apply = () => task({ status: 'applied', canUndo: true });
    await press('Apply 1 change');
    expect(call).toHaveBeenCalledWith('tasks_apply', { changes: [0] });
    await press('Undo');
    expect(call).toHaveBeenCalledWith('tasks_undo', {});
  });

  it('does not show Done when all changes are refused during apply', async () => {
    answers.tasks_state = () => task({ status: 'review', kind: 'transform', changes: [{ ...line, id: 0, action: 'edit', path: 'a.md', diff: [...line.diff] }] });
    answers.tasks_apply = () =>
      task({
        status: 'review',
        kind: 'transform',
        changes: [{ ...line, id: 0, action: 'edit', path: 'a.md', diff: [...line.diff], refused: 'changed' }],
      });
    await open();
    await press('Tasks');
    await press('Apply 1 change');
    expect(root.textContent).toContain('Changed since it was read');
    expect(root.textContent).not.toContain('Done');
    expect(button('Apply 0 changes')).toBeUndefined();
    expect(button('New task')).toBeTruthy();
  });

  it('keeps what an event said over an older reply', async () => {
    answers.tasks_state = () => task({});
    let reply!: (view: FolderTask) => void;
    answers.tasks_run = () => new Promise((resolve) => (reply = resolve as never));
    await open();
    await press('Tasks');
    await press('Start');
    await tell('task', task({ status: 'answered', kind: 'summarize', answer: 'All paid.' }));
    await act(() => reply(task({ status: 'running', kind: 'summarize' })));
    await settle();
    expect(root.textContent).toContain('All paid.');
    expect(button('New task')).toBeTruthy();
  });
});

describe('a chat', () => {
  it('draws by default and lets a chat opt out cleanly', async () => {
    const sent = () => call.mock.calls.filter(([cmd]) => cmd === 'send_chat_message').map(([, args]) => args.producers);
    const say = async () => {
      await type(root.querySelector('.work-composer textarea')!, 'hello');
      await press('Send');
      await tell('tutorEvent', { conversationId: call.mock.lastCall![1]?.conversationId ?? 'c1', type: 'done' });
    };
    await open();
    expect(button('Visuals')!.getAttribute('aria-pressed')).toBe('true');
    await say();
    expect(sent()).toEqual([['diagrams', 'slides']]);
    await press('Visuals');
    expect(button('Visuals')!.getAttribute('aria-pressed')).toBe('false');
    await say();
    expect(sent()).toEqual([['diagrams', 'slides'], undefined]);
    answers.create_conversation = () => ({ id: 'c2', title: 'Another' });
    await press('New Chat');
    expect(button('Visuals')!.getAttribute('aria-pressed')).toBe('true');
  });
});

describe('a message on its way', () => {
  const ask = async (text: string) => {
    const box = root.querySelector('.work-composer textarea')!;
    await type(box as HTMLTextAreaElement, text);
    await act(() => void box.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true })));
    await settle();
  };
  const log = () => root.querySelector('.work-log')!.textContent!;

  it('shows at once while another reply runs, and a finished reply stays until the saved one is there', async () => {
    let saved!: (list: unknown[]) => void;
    await open();
    await ask('first');
    const { turnId } = call.mock.calls.find(([cmd]) => cmd === 'send_chat_message')![1]!;
    await ask('second');
    expect(log()).toContain('second');
    await press('Cancel queued follow-up');
    expect(log()).not.toContain('second');

    answers.list_messages = () => new Promise((resolve) => (saved = resolve));
    await tell('tutorEvent', { conversationId: 'c1', turnId, type: 'text_delta', delta: 'The answer.' });
    await tell('tutorEvent', { conversationId: 'c1', turnId, type: 'done' });
    expect(log()).toContain('The answer.');
    await act(() => saved([{ id: 'a', conversationId: 'c1', role: 'assistant', content: 'The answer, saved.', attachments: [], toolCalls: [] }]));
    await settle();
    expect(log()).toContain('The answer, saved.');
  });

  it('wakes a sleeping engine with an installed model when none was last used', async () => {
    answers.local_engine_status = () => ({ installed: true, running: false, activeModel: null, offlineMode: true, hardware: { totalRamGb: 48 } });
    await open();
    await ask('wake up');
    expect(log()).toContain('wake up');
    expect(call).toHaveBeenCalledWith('local_engine_set_active_model', { modelId: 'm' });
  });

  it.each([
    ['does not say what it runs', null],
    ['runs without a model', { installed: true, running: true, activeModel: null, loadedModels: [], offlineMode: true, hardware: { totalRamGb: 48 } }],
  ])('keeps a message while the engine %s, wakes a model, and then sends it', async (_, status) => {
    const up = answers.local_engine_status!;
    let started!: (value: unknown) => void;
    answers.local_engine_status = () => status;
    answers.local_engine_set_active_model = () => status;
    answers.local_engine_start = () => new Promise((resolve) => (started = resolve));
    const sent = () => call.mock.calls.filter(([cmd]) => cmd === 'send_chat_message');
    await open();
    await ask('wake up');
    expect(sent()).toHaveLength(0);
    expect(call).toHaveBeenCalledWith('local_engine_set_active_model', { modelId: 'm' });
    expect(call.mock.calls.some(([cmd]) => cmd === 'local_engine_install')).toBe(false);
    await act(() => started(up({})));
    await settle();
    expect(sent()).toHaveLength(1);
  });

  it('wakes no model before the engine has said which one it runs', async () => {
    const up = answers.local_engine_status!;
    let say!: (value: unknown) => void;
    answers.local_engine_status = () => new Promise((resolve) => (say = resolve));
    await open();
    await ask('hello');
    await act(() => say(up({})));
    await settle();
    expect(call.mock.calls.some(([cmd]) => cmd === 'local_engine_set_active_model')).toBe(false);
    expect(call).toHaveBeenCalledWith('send_chat_message', expect.objectContaining({ content: 'hello' }));
  });
});

it('Tasks shows the model with its speed beside the folder, and no list of files', async () => {
  const fast = { ...model, installed: true, localPath: '/m' };
  answers.tasks_state = () => ({
    folder: { path: '/work/notes', name: 'notes' }, status: 'ready', kind: null, instruction: '', steps: [], text: '', changes: [], error: null, canUndo: false,
  });
  await open();
  await press('Tasks');
  const head = () => root.querySelector('.tasks-head')!;
  expect(head().querySelector('.task-folder')!.textContent).toBe('notes');
  expect(head().querySelector('.throughput')!.textContent).toBe('~118 tok/s');
  expect(root.querySelector('.task-files')).toBeNull();

  answers.local_engine_models = () => [{ ...fast, decodeTokS: 104, speedMeasured: true }];
  await act(() => void emit('reconnected', undefined as never));
  await settle();
  expect(head().querySelector('.throughput')!.textContent).toBe('104 tok/s');
});

it('a link that opened the app is still there once the page is up', async () => {
  answers.license_invite_pending = () => ({ code: 'ACME1.abc.def', error: null });
  await open();
  expect(root.querySelector<HTMLInputElement>('input[aria-label="Licence key"]')!.value).toBe('ACME1.abc.def');
  expect(call.mock.calls.some(([cmd]) => cmd === 'license_activate')).toBe(false);
});

it('a build without licences opens no page for an invite', async () => {
  licensed.on = false;
  await open();
  await tell('licenseInvite', { code: 'ABC', error: null } as never);
  expect(root.querySelector('.work-settings')).toBeNull();
});

describe('the walkthrough', () => {
  const settings = () => call.mock.calls.filter(([cmd]) => cmd === 'update_settings').map(([, args]) => args);

  it('leads to a first message, is seen once, and can be shown again', async () => {
    answers.get_settings = () => ({ walkthroughCompleted: false });
    await open();
    for (let i = 0; i < 2; i++) await press('Next');
    await press('Plan three days in Lisbon');
    expect(call).toHaveBeenCalledWith('send_chat_message', expect.objectContaining({ content: 'Plan three days in Lisbon' }));
    expect(settings()).toEqual([{ walkthroughCompleted: true }]);

    render(null, root);
    answers.get_settings = () => ({ walkthroughCompleted: true });
    await open();
    expect(button('Next')).toBeUndefined();
    await press('Settings');
    await press('General');
    await press('Replay walkthrough');
    expect(button('Next')).toBeTruthy();
    await press('Skip');
    expect(button('Next')).toBeUndefined();
    expect(settings().at(-1)).toEqual({ walkthroughCompleted: true });
  });
});

describe('what did not work', () => {
  it('a model that did not arrive, and a task that did not start, can each be tried again in place', async () => {
    const other = { ...model, id: 'n', repoId: 'o/n', displayName: 'Other 9B', recommendedForHost: false, installed: false, localPath: null };
    answers.local_engine_models = () => [{ ...model, installed: true, localPath: '/m' }, other];
    answers.local_engine_download_model = () => Promise.reject(new Error('no route to the internet'));
    await open();
    await press('Settings');
    await act(() => void root.querySelector<HTMLButtonElement>('[data-model="n"]')!.click());
    await settle();
    expect(root.querySelector('.model-failed')!.textContent).toContain('no route to the internet');
    await press('Try again');
    expect(call.mock.calls.filter(([cmd]) => cmd === 'local_engine_download_model')).toHaveLength(2);

    answers.tasks_state = () => ({ folder: { name: 'F', path: '/f' }, status: 'ready', kind: null, instruction: '', steps: [], answer: '', changes: [], skipped: [], canUndo: false, error: null });
    answers.tasks_run = () => Promise.reject(new Error('the folder is gone'));
    await press('Tasks');
    await press('Start');
    expect(root.querySelector('.tasks [role="alert"]')!.textContent).toContain('the folder is gone');
    await press('Try again');
    expect(call.mock.calls.filter(([cmd]) => cmd === 'tasks_run')).toHaveLength(2);
  });
});

describe('Settings', () => {
  const held = (account: Partial<NonNullable<LicenseStatus['account']>>): LicenseStatus =>
    ({
      state: 'licensed', unlocked: true, plan: 'pro', expires: null, daysLeft: null, fallbackVersion: null,
      account: { paidMonths: null, monthsToOwn: null, pausedUntil: null, org: null, devices: [], addons: [], portalUrl: null, ...account },
    }) as LicenseStatus;

  it('shows the way to ownership and unlinks another Mac', async () => {
    const macs = [
      { id: 'd1', name: 'Studio', lastSeenAt: null, current: true },
      { id: 'd2', name: 'Travel', lastSeenAt: '2026-12-01T00:00:00Z', current: false },
    ];
    answers.license_status = answers.license_refresh = () => held({ paidMonths: 7, monthsToOwn: 12, devices: macs });
    answers.license_unlink = () => held({ paidMonths: 7, monthsToOwn: 12, devices: macs.slice(0, 1) });
    await open();
    await press('Settings');
    await press('Licence');
    const bar = root.querySelector('.ownership [role="progressbar"]')!;
    expect([bar.getAttribute('aria-valuenow'), bar.getAttribute('aria-valuetext')]).toEqual(['7', 'Month 7 of 12']);
    expect(button('Unlink Studio')).toBeUndefined();
    await press('Unlink Travel');
    expect(call).toHaveBeenCalledWith('license_unlink', { deviceId: 'd2' });
    expect(root.querySelectorAll('.account-macs li')).toHaveLength(1);
    await press('Manage billing & devices ↗');
    expect(call).toHaveBeenCalledWith('license_portal');
  });

  it('shows a team, seat progress bar, and leaves an invite for the person to take up', async () => {
    answers.license_status = answers.license_refresh = () => held({ org: { name: 'Ada & Co', seatsUsed: 4, seatLimit: 10 } });
    await open();
    answers.license_invite_pending = () => ({ code: 'join-me', error: null });
    await tell('licenseInvite', { code: 'join-me', error: null });
    expect(root.querySelector('.account')!.textContent).toMatch(/Ada & Co.*4 \/ 10 seats/);
    const seatBar = root.querySelector('.account-team [role="progressbar"]')!;
    expect([seatBar.getAttribute('aria-valuenow'), seatBar.getAttribute('aria-valuemax'), seatBar.getAttribute('aria-valuetext')]).toEqual([
      '4',
      '10',
      '4 / 10 seats',
    ]);
    expect(button('Manage team & seats ↗')).toBeTruthy();
    const input = root.querySelector<HTMLInputElement>('input[aria-label="Licence key"]')!;
    expect(input.value).toBe('join-me');
    expect(call.mock.calls.some(([cmd]) => cmd === 'license_activate')).toBe(false);

    // Consuming the link clears Workstation state so leaving and returning to Licence never re-exposes the key,
    // and clicking the same link again still re-fills it.
    await type(input, '');
    await press('General');
    await press('Licence');
    expect(root.querySelector<HTMLInputElement>('input[aria-label="Licence key"]')!.value).toBe('');
    answers.license_invite_pending = () => ({ code: 'join-me', error: null });
    await tell('licenseInvite', { code: 'join-me', error: null });
    expect(root.querySelector<HTMLInputElement>('input[aria-label="Licence key"]')!.value).toBe('join-me');
  });

  it('formats numeric Unix-second timestamps as human dates, keeps portal when account is null, and never leaks 0', async () => {
    answers.license_status = answers.license_refresh = () =>
      held({
        paidMonths: 0,
        monthsToOwn: 0,
        pausedUntil: '1767225600',
        devices: [{ id: 'd2', name: 'Travel', lastSeenAt: '1767225600', current: false }],
      });
    answers.local_engine_models = () => [{ ...model, installed: true, localPath: '/m', decodeTokS: 0, isFastBadge: false }];
    await open();
    expect(root.querySelector('.work-active')!.textContent).not.toContain('0');
    await press('Settings');
    await press('Licence');
    const accountText = root.querySelector('.account')!.textContent!;
    expect(accountText).not.toContain('1767225600');
    expect(accountText).toMatch(/Dec 31, 2025|Jan 1, 2026/);
    expect(root.querySelector('.ownership')).toBeNull();

    // Portal button stays visible even when account is null if PRODUCT.portalUrl is set.
    render(null, root);
    answers.license_status = answers.license_refresh = () => ({
      state: 'licensed', unlocked: true, plan: 'pro', expires: null, daysLeft: null, fallbackVersion: null, account: null,
    });
    await open();
    await press('Settings');
    await press('Licence');
    expect(button('Manage billing & devices ↗')).toBeTruthy();
    await press('Manage billing & devices ↗');
    expect(call).toHaveBeenCalledWith('license_portal');
  });

  it('saves the custom instructions and whether the Mac stays awake', async () => {
    await open();
    await press('Settings');
    await press('General');
    const words = root.querySelector<HTMLTextAreaElement>('.instructions textarea')!;
    await type(words, 'Answer in French.');
    await act(() => void words.dispatchEvent(new Event('blur')));
    expect(call).toHaveBeenCalledWith('update_settings', { customInstructions: 'Answer in French.' });
    const awake = [...root.querySelectorAll('label')].find((l) => l.textContent!.includes('Keep Mac awake'))!.querySelector('input')!;
    expect(awake.checked).toBe(true);
    await act(() => void awake.click());
    expect(call).toHaveBeenCalledWith('update_settings', { keepAwake: false });
  });
});
