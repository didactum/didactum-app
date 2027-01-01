// @vitest-environment jsdom
// Critical path: with no Start button left, a question must wake a sleeping tutor by itself.
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import type { LocalEngineStatus } from '../src/types';
import { answerCalls, call, settle, setupApp, teardownApp } from './appHarness';
import { tutorModels } from './tutorModels';

vi.mock('../src/api', async () => (await import('./appHarness')).apiMock);
vi.mock('../src/hooks/useAppUpdate', async () => (await import('./appHarness')).updateMock);
vi.mock('../src/lib/telemetry', async () => (await import('./appHarness')).telemetryMock);

import { App } from '../src/app';

let root: HTMLElement;
let running: boolean;
let removed: boolean;
/** What the engine says of itself, if not `status()`. */
let before: LocalEngineStatus | null | undefined;
const status = () =>
  ({
    installed: true, binaryPath: '/opt/didactum/dade-server', running, loading: false, offlineMode: true, activeModel: 'Mistral-7B-Instruct-v0.3-4bit', loadedModels: [],
    hardware: { arch: 'arm64', isAppleSilicon: true, macosVersion: '26.1', totalRamGb: 24, recommendedRamBudgetGb: 16, freeDiskGb: 100, tier: 'mid' },
  }) as unknown as LocalEngineStatus;
const sent = (cmd: string) => call.mock.calls.filter(([c]) => c === cmd);

async function ask(installed: boolean, start: () => LocalEngineStatus) {
  answerCalls({
    local_engine_status: () => (before === undefined ? status() : before),
    local_engine_models: () =>
      tutorModels().map((m) => {
        const here = installed && !removed && m.tier === 'balanced';
        return { ...m, installed: here, localPath: here ? `/models/${m.repoId}` : null };
      }),
    local_engine_delete_all_models: () => {
      removed = true;
      return { removedCount: 2, reclaimedBytes: 10_000_000_000 };
    },
    local_engine_set_active_model: status,
    local_engine_start: start,
    list_explainers: () => [],
    list_conversations: () => [],
    list_conversation_trail: () => [],
    list_messages: () => [],
    create_conversation: () => ({ id: 'c1', title: '', subjectId: null, activeExplainerId: null, messageCount: 0, createdAt: 1, updatedAt: 1 }),
    send_chat_message: () => ({
      userMessage: { id: 'u', conversationId: 'c1', role: 'user', content: 'what is a limit?', reasoning: null, toolCalls: [], attachments: [], createdAt: 1 },
    }),
  });
  await act(() => void render(<App />, root));
  await settle();
  const box = root.querySelector<HTMLTextAreaElement>('.composer textarea')!;
  await act(() => {
    box.value = 'what is a limit?';
    box.dispatchEvent(new Event('input', { bubbles: true }));
  });
  await act(() => void root.querySelector<HTMLButtonElement>('.composer .button.primary')!.click());
  for (let i = 0; i < 4; i++) await settle();
}

beforeEach(() => {
  root = setupApp();
  running = false;
  removed = false;
  before = undefined;
});
afterEach(() => teardownApp(root));

it('starts the model last used and sends the question', async () => {
  await ask(true, () => {
    running = true;
    return status();
  });
  // Not the recommended one: the learner chose this.
  expect(sent('local_engine_set_active_model').map(([, args]) => args)).toEqual([{ modelId: 'Mistral-7B-Instruct-v0.3-4bit' }]);
  expect(sent('send_chat_message')).toHaveLength(1);
});

it.each([
  ['says nothing', null],
  ['runs without a model', { running: true, activeModel: null, loadedModels: [] }],
])('wakes a model when the engine %s, and only then sends the question', async (_, over) => {
  let started!: (value: LocalEngineStatus) => void;
  before = over && ({ ...status(), ...over } as LocalEngineStatus);
  await ask(true, () => new Promise<LocalEngineStatus>((resolve) => (started = resolve)) as never);
  expect(sent('local_engine_start')).toHaveLength(1);
  expect(sent('local_engine_install')).toHaveLength(0);
  expect(sent('send_chat_message')).toHaveLength(0);
  running = true;
  await act(async () => started(status()));
  await settle();
  expect(sent('send_chat_message')).toHaveLength(1);
});

it('tries once when the start fails, and keeps the question', async () => {
  await ask(true, () => {
    throw new Error('no memory');
  });
  expect(sent('local_engine_start')).toHaveLength(1);
  expect(sent('send_chat_message')).toHaveLength(0);
  expect(root.querySelector('.queued-chip')!.textContent).toContain('what is a limit?');
});

it('downloads nothing until the learner says so', async () => {
  await ask(false, status);
  expect(root.querySelector('.first-run')).not.toBeNull();
  expect(sent('local_engine_download_model')).toHaveLength(0);
  expect(sent('local_engine_start')).toHaveLength(0);
});

it('offers a first tutor again once Settings removed every model, instead of waking a deleted one', async () => {
  // The failed start opens Settings, with the question still waiting.
  await ask(true, () => {
    throw new Error('no memory');
  });
  expect(root.querySelector('.first-run')).toBeNull();
  const starts = sent('local_engine_start').length;

  await act(() => void document.querySelector<HTMLButtonElement>('[data-action="delete-all-models"]')!.click());
  await act(() => void document.querySelector<HTMLButtonElement>('[data-action="confirm-delete-all-models"]')!.click());
  for (let i = 0; i < 6; i++) await settle();

  expect(root.querySelector('.first-run')).not.toBeNull();
  expect(sent('local_engine_start')).toHaveLength(starts);
});

it('says why a first download failed even after Cancel came too late', async () => {
  await ask(false, status);
  let fail!: (reason: Error) => void;
  const answer = call.getMockImplementation()!;
  call.mockImplementation(async (cmd: string, args: Record<string, unknown> = {}) => {
    if (cmd === 'local_engine_download_model') return new Promise((_, reject) => (fail = reject));
    if (cmd === 'local_engine_cancel_download') return { cancelled: false };
    return answer(cmd, args);
  });
  await act(() => void root.querySelector<HTMLButtonElement>('.first-run .button.primary')!.click());
  await settle();
  await act(() => void root.querySelector<HTMLButtonElement>('[data-action="cancel-download"]')!.click());
  await settle();
  await act(async () => fail(new Error('integrity check failed')));
  await settle();
  expect(root.querySelector('.toasts')!.textContent).toContain('integrity check failed');
  expect(root.querySelector('.toasts')!.textContent).not.toContain('Download cancelled');
});
