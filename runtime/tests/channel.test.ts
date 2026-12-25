import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { BrowserRuntime } from '../src/sdk.js';

const APP = 'tauri://localhost';
const DEV = 'http://localhost:1420';

function fakePort() {
  const sent: any[] = [];
  return {
    sent,
    postMessage: (message: any) => sent.push(message),
    start: () => {},
    close: () => {},
    onmessage: null as null | ((e: { data: any }) => void),
  };
}

/** jsdom cannot carry a port through `MessageEvent`, so the fields are defined directly. */
function deliver(data: unknown, origin: string, ports: unknown[] = [], source: unknown = window.parent) {
  const event = new Event('message');
  Object.defineProperties(event, {
    data: { value: data },
    origin: { value: origin },
    source: { value: source },
    ports: { value: ports },
  });
  window.dispatchEvent(event);
}

describe('explainer channel', () => {
  let posted: [any, string][];
  let runtime: BrowserRuntime;
  const boot = {
    protocol: 2,
    appOrigins: [APP, DEV],
    explainerId: 'exp1',
    slug: 'waves',
    version: 3,
    theme: 'light',
    skin: 'modern',
    state: { score: 1 },
    store: { step: 2 },
  };

  const connect = (extra: Record<string, unknown> = {}) => {
    const port = fakePort();
    deliver({ type: 'didactum:init', ...extra }, APP, [port]);
    return port;
  };
  const reply = (port: ReturnType<typeof fakePort>, data: Record<string, unknown>) =>
    port.onmessage!({ data: { type: 'didactum:result', ...data } });

  beforeEach(() => {
    vi.useFakeTimers();
    posted = [];
    vi.spyOn(window, 'postMessage').mockImplementation(((message: any, origin: string) => {
      posted.push([message, origin]);
    }) as any);
    runtime = new BrowserRuntime(boot);
  });

  afterEach(() => {
    runtime.destroy();
    document.body.innerHTML = '';
    vi.useRealTimers();
    vi.restoreAllMocks();
  });

  it('says hello to each app origin and never to "*"', () => {
    expect(posted.map(([, origin]) => origin)).toEqual([APP, DEV]);
    expect(posted[0][0]).toMatchObject({ type: 'didactum:hello', v: 2, explainerId: 'exp1', version: 3 });
    expect(runtime.theme).toBe('light');
    expect(runtime.skin).toBe('modern');
    expect(document.documentElement.getAttribute('data-theme')).toBe('light');
    expect(document.documentElement.getAttribute('data-skin')).toBe('modern');
  });

  it('propagates { theme, skin } updates and emits didactum:appearance without reload', () => {
    const port = connect();
    const seen: any[] = [];
    const onAppearance = (ev: Event) => seen.push((ev as CustomEvent).detail);
    window.addEventListener('didactum:appearance', onAppearance);
    try {
      port.onmessage!({ data: { type: 'didactum:theme', theme: 'dark', skin: 'minimalist' } });
      expect(runtime.theme).toBe('dark');
      expect(runtime.skin).toBe('minimalist');
      expect(document.documentElement.getAttribute('data-theme')).toBe('dark');
      expect(document.documentElement.getAttribute('data-skin')).toBe('minimalist');
      expect(seen).toEqual([{ theme: 'dark', skin: 'minimalist' }]);
    } finally {
      window.removeEventListener('didactum:appearance', onAppearance);
    }
  });

  it('accepts init only from the parent window at a configured origin', () => {
    const evil = fakePort();
    deliver({ type: 'didactum:init' }, 'http://evil.example', [evil]);
    deliver({ type: 'didactum:init' }, 'null', [evil]);
    deliver({ type: 'didactum:init' }, APP, [evil], {});
    runtime.reportFault('boom');
    expect(evil.sent).toEqual([]);

    const port = connect();
    expect(port.sent).toEqual([{ type: 'didactum:fault', message: 'boom' }]);

    // A later init cannot take the channel over.
    const second = connect();
    runtime.reportFault('again');
    expect(second.sent).toEqual([]);
    expect(port.sent).toHaveLength(2);
  });

  it('rejects every init when no app origin is configured', () => {
    runtime.destroy();
    posted = [];
    runtime = new BrowserRuntime({ ...boot, appOrigins: [] });
    expect(posted.map(([, origin]) => origin)).toEqual(['*']);

    const port = connect();
    runtime.reportFault('x');
    expect(port.sent).toEqual([]);
  });

  it('holds actions until connected and settles them from the app answer', async () => {
    const report = runtime.reportProgress({
      kind: 'quiz_submit',
      score: 0.5,
      correctCount: 1,
      totalCount: 2,
      missedConcepts: ['inertia'],
    });
    const ask = runtime.askTutor('why?', { q: 1 });
    const port = connect({ revision: 7 });

    const [first, second] = port.sent;
    expect(first.envelope).toMatchObject({
      v: 2,
      name: 'quiz_submit',
      contentVersion: 3,
      payload: { kind: 'quiz_submit', score: 0.5, missedConcepts: ['inertia'] },
    });
    expect(second.envelope).toMatchObject({ name: 'ask_tutor', payload: { prompt: 'why?', context: { q: 1 } } });

    reply(port, { requestId: first.requestId, ok: true });
    reply(port, { requestId: second.requestId, ok: false, error: 'no model' });
    await expect(report).resolves.toMatchObject({ ok: true, id: first.envelope.clientActionId });
    await expect(ask).rejects.toThrow('no model');

    const silent = expect(runtime.action('ping')).rejects.toThrow('did not answer');
    vi.advanceTimersByTime(30_000);
    await silent;
    await expect(runtime.action('big', { x: 'y'.repeat(40_000) })).rejects.toThrow('limit');
  });

  it('bridges bounded readable text for non-deck explainers and steppers without scripts or hidden sections', () => {
    document.body.innerHTML =
      '<main><h1>Waves</h1><section id="s1"><p>First   step</p></section><section id="s2" hidden><p>Second step</p></section><script>secret()</script><didactum-deck><didactum-slide>Deck</didactum-slide></didactum-deck><div class="dkx-row"><button>Next</button></div></main>';
    const port = connect();
    expect(port.sent.filter((m) => m.type === 'didactum:readable_text')).toEqual([
      { type: 'didactum:readable_text', text: 'Waves First step' },
    ]);

    // Stepper advances: section 1 hides, section 2 shows, reportStageContext syncs readable text.
    document.getElementById('s1')!.setAttribute('hidden', '');
    document.getElementById('s2')!.removeAttribute('hidden');
    runtime.reportStageContext({ step: 2, stepCount: 2 });
    vi.advanceTimersByTime(150);
    const synced = port.sent.filter((m) => m.type === 'didactum:readable_text');
    expect(synced[synced.length - 1]).toEqual({
      type: 'didactum:readable_text',
      text: 'Waves Second step',
    });

    // Host can request a fresh snapshot, and explicit reportReadableText is bounded to 4000 chars.
    document.body.innerHTML = '';
    runtime.reportReadableText(`  ${'x'.repeat(5000)}  `);
    const bounded = port.sent.filter((m) => m.type === 'didactum:readable_text');
    expect(bounded[bounded.length - 1].text).toHaveLength(4000);
    port.onmessage!({ data: { type: 'didactum:read_text' } });
    const pulled = port.sent.filter((m) => m.type === 'didactum:readable_text');
    expect(pulled[pulled.length - 1].text).toHaveLength(4000);
  });
});
