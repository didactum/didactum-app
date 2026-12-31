// @vitest-environment jsdom
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { CodeView } from '../src/components/CodeView';
import { Toasts } from '../src/components/ui';
import type { AgentList } from '../src/types';

const call = vi.hoisted(() => vi.fn());
vi.mock('../src/api', () => ({
  call,
  errorText: (e: unknown) => (e instanceof Error ? e.message : String(e)),
}));

const agent = { effect: 'default' as const, detected: true, enrolled: false, backupPath: null, problem: null };
let list: AgentList;
let root: HTMLElement;

const settle = () => act(() => new Promise<void>((resolve) => setTimeout(resolve, 0)));
const toggle = () => root.querySelector<HTMLButtonElement>('[role="switch"]')!;

beforeEach(() => {
  list = {
    model: 'qwen',
    gatewayUrl: 'http://127.0.0.1:18420',
    problem: null,
    agents: [
      { ...agent, id: 'claude', name: 'Claude Code', configPath: '/h/.claude/settings.json', diff: '+  "x": 1' },
      { ...agent, id: 'zed', name: 'Zed', detected: false, configPath: '/h/z', diff: '' },
    ],
  };
  call.mockReset().mockImplementation(async (cmd: string) => {
    if (cmd === 'agents_list') return structuredClone(list);
    if (cmd === 'agents_traffic') return { localWordsWritten: 12, externalWordsSent: 0, requests: [] };
    if (cmd === 'agents_enroll') list.agents[0]!.enrolled = true;
    if (cmd === 'agents_disenroll') {
      list.agents[0]!.enrolled = false;
      return { restored: 'exact' };
    }
    return {};
  });
  root = document.body.appendChild(document.createElement('div'));
});

afterEach(() => {
  render(null, root);
  root.remove();
});

describe('Code mode', () => {
  it('connects a found agent with one switch, shows the change first, and puts it back', async () => {
    await act(() => void render([<CodeView onGetModel={() => {}} />, <Toasts />], root));
    await settle();
    expect(root.querySelectorAll('[role="switch"]')).toHaveLength(1);
    expect(root.textContent).toContain('Not installed: Zed');
    expect(root.querySelector('[data-testid="words-written"]')!.textContent).toBe('12');
    expect(root.querySelector('[data-testid="words-sent"]')!.textContent).toBe('0');

    await act(() => void root.querySelector<HTMLButtonElement>('[aria-expanded]')!.click());
    expect(root.querySelector('.agent-diff .add')!.textContent).toContain('"x": 1');

    await act(() => void toggle().click());
    await settle();
    expect(call).toHaveBeenCalledWith('agents_enroll', { id: 'claude' });
    expect(toggle().getAttribute('aria-checked')).toBe('true');

    await act(() => void toggle().click());
    await settle();
    expect(call).toHaveBeenCalledWith('agents_disenroll', { id: 'claude' });
    expect(root.textContent).toContain('Settings put back');
  });

  it('offers no connection before a model is downloaded', async () => {
    list.model = null;
    const onGetModel = vi.fn();
    await act(() => void render(<CodeView onGetModel={onGetModel} />, root));
    await settle();
    expect(toggle().disabled).toBe(true);
    [...root.querySelectorAll('button')].find((b) => b.textContent === 'Choose a model')!.click();
    expect(onGetModel).toHaveBeenCalled();
  });

  it('connects every agent it can, one after the other, and leaves the rest of the switches usable', async () => {
    list.agents = ['claude', 'codex', 'aider'].map((id) => ({
      ...agent, id, name: id, configPath: '/h', diff: '', problem: id === 'aider' ? 'unreadable' : null,
    }));
    let release = () => {};
    const asked: string[] = [];
    const answer = call.getMockImplementation()!;
    call.mockImplementation(async (cmd: string, args: { id: string }) => {
      if (cmd !== 'agents_enroll') return answer(cmd, args);
      asked.push(args.id);
      await new Promise<void>((resolve) => (release = resolve));
      list.agents.find((a) => a.id === args.id)!.enrolled = true;
    });
    await act(() => void render(<CodeView onGetModel={() => {}} />, root));
    await settle();

    // One agent being connected holds up only its own switch.
    await act(() => void toggle().click());
    expect([...root.querySelectorAll<HTMLButtonElement>('[role="switch"]')].map((b) => b.disabled)).toEqual([true, false, true]);
    release();
    await settle();

    await act(() => void [...root.querySelectorAll('button')].find((b) => b.textContent === 'Connect all')!.click());
    release();
    await settle();
    expect(asked).toEqual(['claude', 'codex']);
    expect(root.textContent).toContain('2 of 3 connected');
  });
});
