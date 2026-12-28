// @vitest-environment jsdom
// Critical path: with no Start button left, a question must wake a sleeping tutor by itself.
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import type { OmlxStatus } from '../src/types';
import { answerCalls, call, settle, setupApp, teardownApp } from './appHarness';
import { tutorModels } from './tutorModels';

vi.mock('../src/api', async () => (await import('./appHarness')).apiMock);
vi.mock('../src/hooks/useAppUpdate', async () => (await import('./appHarness')).updateMock);
vi.mock('../src/lib/telemetry', async () => (await import('./appHarness')).telemetryMock);

import { App } from '../src/app';

let root: HTMLElement;
let running: boolean;
const status = () =>
  ({
    installed: true, running, loading: false, offlineMode: true, activeModel: 'Mistral-7B-Instruct-v0.3-4bit', loadedModels: [],
    hardware: { arch: 'arm64', isAppleSilicon: true, macosVersion: '26.1', totalRamGb: 24, recommendedRamBudgetGb: 16, freeDiskGb: 100, tier: 'mid' },
  }) as unknown as OmlxStatus;
const sent = (cmd: string) => call.mock.calls.filter(([c]) => c === cmd);

async function ask(installed: boolean, start: () => OmlxStatus) {
  answerCalls({
    omlx_status: status,
    omlx_models: () => tutorModels().map((m) => ({ ...m, installed: installed && m.tier === 'balanced' })),
    omlx_set_active_model: status,
    omlx_start: start,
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
});
afterEach(() => teardownApp(root));

it('starts the model last used and sends the question', async () => {
  await ask(true, () => {
    running = true;
    return status();
  });
  // Not the recommended one: the learner chose this.
  expect(sent('omlx_set_active_model').map(([, args]) => args)).toEqual([{ modelId: 'Mistral-7B-Instruct-v0.3-4bit' }]);
  expect(sent('send_chat_message')).toHaveLength(1);
});

it('tries once when the start fails, and keeps the question', async () => {
  await ask(true, () => {
    throw new Error('no memory');
  });
  expect(sent('omlx_start')).toHaveLength(1);
  expect(sent('send_chat_message')).toHaveLength(0);
  expect(root.querySelector('.queued-chip')!.textContent).toContain('what is a limit?');
});

it('downloads nothing until the learner says so', async () => {
  await ask(false, status);
  expect(root.querySelector('.first-run')).not.toBeNull();
  expect(sent('omlx_download_model')).toHaveLength(0);
  expect(sent('omlx_start')).toHaveLength(0);
});
