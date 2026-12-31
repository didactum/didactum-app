import { afterEach, describe, expect, it, vi } from 'vitest';
import hotBootSource from '../public/hot-boot.js?raw';
import { call, discoverCastPeers, EVENTS, exportSheetMp4, subscribeEvents } from '../src/api';

const invoke = vi.hoisted(() => vi.fn(async () => 'from-tauri'));
vi.mock('@tauri-apps/api/core', () => ({ invoke }));

describe('command transport', () => {
  afterEach(() => vi.unstubAllGlobals());

  it('posts the flat argument object to /api/cmd/<name> in HTTP mode', async () => {
    const fetch = vi.fn(async () => new Response('{"id":"e1"}', { status: 200 }));
    vi.stubGlobal('fetch', fetch);
    await expect(call('get_explainer', { idOrSlug: 'waves' })).resolves.toEqual({ id: 'e1' });
    expect(fetch).toHaveBeenCalledWith('/api/cmd/get_explainer', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: '{"idOrSlug":"waves"}',
    });
    expect(invoke).not.toHaveBeenCalled();
  });

  it('reads the bare peer list an older app answers to a live-updated page', async () => {
    const peer = { name: 'Room Mac', url: 'http://room-mac.local:7788', host: 'room-mac.local', port: 7788, https: false };
    vi.stubGlobal('fetch', async () => new Response(JSON.stringify([peer]), { status: 200 }));
    await expect(discoverCastPeers()).resolves.toMatchObject({ peers: [peer], airplayDisplays: [], localNetworkBlocked: false });
  });

  it('keeps the backend error code and message', async () => {
    vi.stubGlobal('fetch', async () => new Response('{"code":"not_found","message":"gone"}', { status: 404 }));
    await expect(call('get_explainer', { idOrSlug: 'x' })).rejects.toMatchObject({ code: 'not_found', message: 'gone' });
  });

  it('invokes didactum_invoke with cmd and args under Tauri', async () => {
    vi.stubGlobal('window', { __TAURI_INTERNALS__: {} });
    await expect(call('get_explainer', { idOrSlug: 'waves' })).resolves.toBe('from-tauri');
    expect(invoke).toHaveBeenCalledWith('didactum_invoke', {
      cmd: 'get_explainer',
      args: { idOrSlug: 'waves' },
    });
  });

  it('loads a hot bundle over the scheme of the page’s brand, and reports a bad one', async () => {
    const internalsInvoke = vi.fn(async () => ({ rolledBack: false }));
    const win: Record<string, unknown> = { __TAURI_INTERNALS__: { invoke: internalsInvoke } };
    vi.stubGlobal('window', win);
    vi.stubGlobal('document', { currentScript: { dataset: { hot: 'acme-hot' } } });
    const fetched = vi.fn(async () => new Response('{}', { status: 200 }));
    vi.stubGlobal('fetch', fetched);

    new Function(hotBootSource)();
    await expect(win.__DIDACTUM_HOT_READY__).resolves.toBe(false);

    expect(fetched).toHaveBeenCalledWith('acme-hot://localhost/manifest.json', expect.anything());
    expect(internalsInvoke).toHaveBeenCalledWith('didactum_invoke', {
      cmd: 'app_hot_boot_failed',
      args: { reason: 'invalid_manifest' },
    });
  });
});

describe('event bus lag', () => {
  it('reloads through reconnected when the backend reports dropped events', () => {
    const listeners = new Map<string, (e: unknown) => void>();
    class FakeSource {
      onopen: (() => void) | null = null;
      addEventListener(name: string, fn: (e: unknown) => void) {
        listeners.set(name, fn);
      }
      close() {}
    }
    vi.stubGlobal('EventSource', FakeSource);
    const reconnected = vi.fn();
    const stop = subscribeEvents({ reconnected });
    listeners.get(EVENTS.resync)?.({ data: '{}' });
    expect(reconnected).toHaveBeenCalledTimes(1);
    stop();
    vi.unstubAllGlobals();
  });

  it('routes stagePulse events and calls export_sheet_mp4 cleanly', async () => {
    const fetch = vi.fn(async () => new Response('{"path":"/tmp/sheet.mp4","ok":true}', { status: 200 }));
    vi.stubGlobal('fetch', fetch);
    await expect(exportSheetMp4({ sheetId: 'sheet-1', durationMs: 8000 })).resolves.toEqual({
      path: '/tmp/sheet.mp4',
      ok: true,
    });
    expect(fetch).toHaveBeenCalledWith('/api/cmd/export_sheet_mp4', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: '{"sheetId":"sheet-1","durationMs":8000}',
    });

    const listeners = new Map<string, (e: unknown) => void>();
    class FakeSource {
      onopen: (() => void) | null = null;
      addEventListener(name: string, fn: (e: unknown) => void) {
        listeners.set(name, fn);
      }
      close() {}
    }
    vi.stubGlobal('EventSource', FakeSource);
    const stagePulse = vi.fn();
    const stop = subscribeEvents({ stagePulse });
    expect(EVENTS.stagePulse).toBe('didactum:stage-pulse');
    listeners.get(EVENTS.stagePulse)?.({ data: '{"kind":"snap","intensity":0.8,"durationMs":120}' });
    expect(stagePulse).toHaveBeenCalledWith({ kind: 'snap', intensity: 0.8, durationMs: 120 });
    stop();
    vi.unstubAllGlobals();
  });
});
