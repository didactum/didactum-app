import { afterEach, describe, expect, it, vi } from 'vitest';
import { call } from '../src/api';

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

  it('keeps the backend error code and message', async () => {
    vi.stubGlobal('fetch', async () => new Response('{"code":"not_found","message":"gone"}', { status: 404 }));
    await expect(call('get_explainer', { idOrSlug: 'x' })).rejects.toMatchObject({ code: 'not_found', message: 'gone' });
  });

  it('invokes the command by name with the same flat object under Tauri', async () => {
    vi.stubGlobal('window', { __TAURI_INTERNALS__: {} });
    await expect(call('get_explainer', { idOrSlug: 'waves' })).resolves.toBe('from-tauri');
    expect(invoke).toHaveBeenCalledWith('get_explainer', { idOrSlug: 'waves' });
  });
});
