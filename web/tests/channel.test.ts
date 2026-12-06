// @vitest-environment jsdom
// The app-side host against the real page SDK, so drift on either side fails here.
import { afterEach, describe, expect, it, vi } from 'vitest';
import { BrowserRuntime } from '../../runtime/src/sdk';
import { askedByClick, createExplainerHost, type ExplainerHost } from '../src/channel';

const APP = 'tauri://localhost';

function connect(overrides: { explainerId?: string; source?: object } = {}) {
  const deps = {
    patchStore: vi.fn(async () => ({ ok: true })),
    runAction: vi.fn(async (_id: string, name: string) => {
      if (name === 'refused') throw new Error('Not allowed');
      return { ok: true, result: { recorded: true } };
    }),
    onAction: vi.fn(),
    onFault: vi.fn(),
    onDeckState: vi.fn(),
  };
  let host: ExplainerHost;
  // The page's parent is the app; the app posts into the frame. jsdom cannot carry a port
  // through postMessage, so the event fields are defined directly.
  const parent = {
    postMessage: (data: unknown) =>
      host.handleWindowMessage({ source: overrides.source ?? frame, data } as unknown as MessageEvent),
  };
  const frame = {
    postMessage: vi.fn((data: unknown, _target: string, ports: MessagePort[]) => {
      const event = new Event('message');
      Object.defineProperties(event, {
        data: { value: data },
        origin: { value: APP },
        source: { value: parent },
        ports: { value: ports },
      });
      window.dispatchEvent(event);
    }),
  };
  Object.defineProperty(window, 'parent', { value: parent, configurable: true });
  host = createExplainerHost({
    // As the database returns it: store values are the JSON text the page sent.
    explainer: { id: 'exp1', state: { score: 1 }, stateRevision: 4, store: { step: '2', note: '"hi"' } },
    frameWindow: () => frame as unknown as Window,
    theme: () => 'light',
    ...deps,
  });
  const page = new BrowserRuntime({
    appOrigins: [APP],
    explainerId: overrides.explainerId ?? 'exp1',
    version: 1,
  });
  cleanup.push(() => {
    page.destroy();
    host.dispose();
  });
  return { page, host, frame, deps };
}

const cleanup: (() => void)[] = [];

describe('explainer channel host', () => {
  afterEach(() => cleanup.splice(0).forEach((undo) => undo()));

  it('answers hello with the state, theme and decoded store over a port', async () => {
    const { page, frame, host } = connect();
    await vi.waitFor(() => expect(page.revision).toBe(4));
    expect(page.state).toEqual({ score: 1 });
    expect(page.store.all()).toEqual({ step: 2, note: 'hi' });
    expect(page.theme).toBe('light');
    expect(frame.postMessage.mock.calls[0]![1]).toBe('*');
    host.setTheme('dark');
    await vi.waitFor(() => expect(page.theme).toBe('dark'));
  });

  it('persists store writes, runs actions for its own explainer and reports faults', async () => {
    const { page, deps } = connect();
    page.store.set('step', 3);
    await vi.waitFor(() => expect(deps.patchStore).toHaveBeenCalledWith('exp1', [['step', '3']]));

    await expect(page.action('quiz_submit', { score: 1 })).resolves.toMatchObject({ result: { recorded: true } });
    expect(deps.runAction).toHaveBeenCalledWith('exp1', 'quiz_submit', { score: 1 });
    expect(deps.onAction).toHaveBeenCalledWith('quiz_submit', { score: 1 });

    await expect(page.action('refused')).rejects.toThrow('Not allowed');
    expect(deps.onAction).toHaveBeenCalledTimes(1);

    page.reportFault('boom');
    await vi.waitFor(() => expect(deps.onFault).toHaveBeenCalledWith('boom'));
  });

  it('lets a page prompt the tutor unattended only after a click that was not the app\'s', () => {
    expect(askedByClick(true, 60_000)).toBe(true);
    // The click that opened the page still counts as activation for a few seconds.
    expect(askedByClick(true, 1_000)).toBe(false);
    expect(askedByClick(false, 60_000)).toBe(false);
    expect(askedByClick(undefined, 60_000)).toBe(false);
  });

  it('relays live deck state to the host and remote deck commands back into the frame', async () => {
    const { page, host, deps } = connect();
    await vi.waitFor(() => expect(page.revision).toBe(4));

    const deckState = {
      slideIndex: 2,
      slideCount: 8,
      buildStep: 1,
      buildCount: 3,
      title: 'Orbital Mechanics',
      notes: 'Emphasize delta-v.',
    };
    page.reportDeckState(deckState);
    await vi.waitFor(() => expect(deps.onDeckState).toHaveBeenCalledWith(deckState));

    const received: string[] = [];
    const onCmd = (ev: Event) => received.push((ev as CustomEvent<string>).detail);
    window.addEventListener('didactum:deck_cmd', onCmd);
    try {
      host.sendDeckCommand('next');
      host.sendDeckCommand('notes');
      await vi.waitFor(() => expect(received).toEqual(['next', 'notes']));
    } finally {
      window.removeEventListener('didactum:deck_cmd', onCmd);
    }
  });

  it('gives no port to another window or to a page claiming another explainer', () => {
    expect(connect({ source: {} }).frame.postMessage).not.toHaveBeenCalled();
    cleanup.splice(0).forEach((undo) => undo());
    expect(connect({ explainerId: 'someone-else' }).frame.postMessage).not.toHaveBeenCalled();
  });
});
