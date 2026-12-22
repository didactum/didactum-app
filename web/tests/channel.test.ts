// @vitest-environment jsdom
// The app-side host against the real page SDK, so drift on either side fails here.
import { afterEach, describe, expect, it, vi } from 'vitest';
import { BrowserRuntime } from '../../runtime/src/sdk';
import { askedByClick, createExplainerHost, type ExplainerHost, shortcutOf } from '../src/channel';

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
    onStageContext: vi.fn(),
    onStagePulse: vi.fn(),
    onReadableText: vi.fn(),
    onShortcut: vi.fn(),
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
    skin: () => 'modern',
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
    expect(page.skin).toBe('modern');
    expect(document.documentElement.getAttribute('data-skin')).toBe('modern');
    expect(frame.postMessage.mock.calls[0]![1]).toBe('*');

    // Backward-compatible string theme call still works.
    host.setTheme('dark');
    await vi.waitFor(() => expect(page.theme).toBe('dark'));
    expect(page.skin).toBe('modern');

    // Combined { theme, skin } update propagates without reloading the frame.
    host.setTheme({ theme: 'light', skin: 'minimalist' });
    await vi.waitFor(() => expect(page.skin).toBe('minimalist'));
    expect(page.theme).toBe('light');
    expect(document.documentElement.getAttribute('data-theme')).toBe('light');
    expect(document.documentElement.getAttribute('data-skin')).toBe('minimalist');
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

  it('hands the host a bounded, re-checked stage context', async () => {
    const { page, deps } = connect();
    const { onStageContext } = deps;
    await vi.waitFor(() => expect(page.revision).toBe(4));
    page.reportStageContext({ step: 9, stepCount: 3, params: { a: 1.23456789, 'bad name': 2 }, missedConcepts: ['  waves ', 5 as any] });
    await vi.waitFor(() =>
      expect(onStageContext).toHaveBeenCalledWith({ step: 3, stepCount: 3, params: { a: 1.235 }, missedConcepts: ['waves'] }),
    );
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

  it('bridges bounded readable text for non-deck lessons on report and host request', async () => {
    const { page, host, deps } = connect();
    await vi.waitFor(() => expect(page.revision).toBe(4));

    page.reportReadableText(`  Section   1  ${'z'.repeat(4500)} `);
    await vi.waitFor(() => {
      const last = deps.onReadableText.mock.calls.at(-1)?.[0] as string;
      expect(last).toBeDefined();
      expect(last.startsWith('Section 1 zzz')).toBe(true);
      expect(last).toHaveLength(4000);
    });

    deps.onReadableText.mockClear();
    document.body.innerHTML = '<article><h2>Step 2</h2><p>Energy conservation</p></article>';
    host.requestReadableText();
    await vi.waitFor(() => expect(deps.onReadableText).toHaveBeenCalledWith('Step 2 Energy conservation'));
    document.body.innerHTML = '';
  });

  it('gives no port to another window or to a page claiming another explainer', () => {
    expect(connect({ source: {} }).frame.postMessage).not.toHaveBeenCalled();
    cleanup.splice(0).forEach((undo) => undo());
    expect(connect({ explainerId: 'someone-else' }).frame.postMessage).not.toHaveBeenCalled();
  });

  it('rate-limits didactum:stage_pulse to >= 40 ms and filters non-semantic kinds', async () => {
    let nowMs = 10_000;
    const nowSpy = vi.spyOn(performance, 'now').mockImplementation(() => nowMs);
    try {
      const { page, frame, deps } = connect();
      await vi.waitFor(() => expect(page.revision).toBe(4));
      const port = frame.postMessage.mock.calls[0]?.[2]?.[0] as MessagePort | undefined;
      expect(port).toBeDefined();

      // 1. First semantic pulse fires.
      port!.postMessage({ type: 'didactum:stage_pulse', kind: 'tick' });
      await vi.waitFor(() => expect(deps.onStagePulse).toHaveBeenCalledTimes(1));
      expect(deps.onStagePulse).toHaveBeenLastCalledWith({ kind: 'tick' });

      // 2. Second pulse within 40 ms cooldown is dropped (kills `< STAGE_PULSE_MIN_INTERVAL_MS * 0`).
      nowMs += 15;
      port!.postMessage({ type: 'didactum:stage_pulse', kind: 'snap' });
      await new Promise((r) => setTimeout(r, 15));
      expect(deps.onStagePulse).toHaveBeenCalledTimes(1);

      // 3. Invalid non-semantic pulse kind is dropped even after cooldown.
      nowMs += 50;
      port!.postMessage({ type: 'didactum:stage_pulse', kind: 'raw_vibrate_500ms' });
      await new Promise((r) => setTimeout(r, 15));
      expect(deps.onStagePulse).toHaveBeenCalledTimes(1);

      // 4. Semantic pulse at/after 40 ms cooldown fires cleanly with target.
      port!.postMessage({ type: 'didactum:stage_pulse', kind: 'detent', target: 'bob' });
      await vi.waitFor(() => expect(deps.onStagePulse).toHaveBeenCalledTimes(2));
      expect(deps.onStagePulse).toHaveBeenLastCalledWith({ kind: 'detent', target: 'bob' });
    } finally {
      nowSpy.mockRestore();
    }
  });
});

describe('shortcuts typed inside a lesson', () => {
  afterEach(() => cleanup.splice(0).forEach((undo) => undo()));

  const type = (init: KeyboardEventInit) => window.dispatchEvent(new KeyboardEvent('keydown', init));

  it('hand back only the allowlisted app shortcuts, never an arbitrary key', async () => {
    const { page, deps } = connect();
    await vi.waitFor(() => expect(page.revision).toBe(4));
    type({ key: 'Escape' });
    type({ key: 'k', metaKey: true });
    type({ key: 'n', ctrlKey: true });
    type({ key: '\\', metaKey: true });
    type({ key: 'F', metaKey: true, shiftKey: true });
    type({ key: '[', metaKey: true });
    type({ key: ']', metaKey: true });
    type({ key: 'Tab', ctrlKey: true });
    type({ key: 'Tab', ctrlKey: true, shiftKey: true });
    await vi.waitFor(() =>
      expect(deps.onShortcut.mock.calls.map((c) => c[0])).toEqual([
        'escape',
        'search',
        'newChat',
        'sidebar',
        'focus',
        'trailBack',
        'trailNext',
        'trailNext',
        'trailBack',
      ]),
    );

    // Ordinary typing, other chords and a key the page already used never reach the app.
    deps.onShortcut.mockClear();
    type({ key: 'k' });
    type({ key: 'c', metaKey: true });
    type({ key: 'q', metaKey: true, shiftKey: true });
    type({ key: 'Escape', shiftKey: true });
    type({ key: 'Escape', cancelable: true });
    await new Promise((r) => setTimeout(r, 30));
    expect(deps.onShortcut.mock.calls.map((c) => c[0])).toEqual(['escape']);
    expect(shortcutOf('Delete', true, false)).toBeNull();
  });

  it('delivers didactum:print to BrowserRuntime when host.print() is called', async () => {
    const printSpy = vi.spyOn(window, 'print').mockImplementation(() => {});
    const { page, host } = connect();
    await vi.waitFor(() => expect(page.revision).toBe(4));
    expect(host.print()).toBe(true);
    await vi.waitFor(() => expect(printSpy).toHaveBeenCalledTimes(1));
    printSpy.mockRestore();
  });
});
