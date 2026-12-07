import { afterEach, describe, expect, it } from 'vitest';
import { installSandboxHardening } from '../src/hardening.js';
import { BrowserRuntime } from '../src/sdk.js';
import { createMemoryStorage, installStoragePolyfill } from '../src/storage.js';

describe('Sandbox Hardening & Storage Polyfill', () => {
  afterEach(() => {
    document.body.innerHTML = '';
    document.head.querySelectorAll('meta[name="referrer"]').forEach((m) => m.remove());
  });

  it('provides a full in-memory Storage proxy for null-origin environments', () => {
    const storage = createMemoryStorage();
    expect(storage.length).toBe(0);

    storage.setItem('foo', 'bar');
    expect(storage.getItem('foo')).toBe('bar');
    expect((storage as any).foo).toBe('bar');
    expect(storage.length).toBe(1);
    expect(storage.key(0)).toBe('foo');

    (storage as any).count = 100;
    expect(storage.getItem('count')).toBe('100');
    expect(storage.length).toBe(2);

    delete (storage as any).foo;
    expect(storage.getItem('foo')).toBeNull();
    expect(storage.length).toBe(1);

    storage.clear();
    expect(storage.length).toBe(0);
  });

  it('hardens external links with noopener noreferrer and strips ping attribute', () => {
    const a = document.createElement('a');
    a.href = 'https://example.com/external';
    a.setAttribute('ping', 'https://track.example.com');
    document.body.appendChild(a);

    let openedUrl = '';
    const cleanup = installSandboxHardening(
      (url) => {
        openedUrl = url;
      },
      () => {},
    );

    a.dispatchEvent(new MouseEvent('click', { bubbles: true, cancelable: true }));

    expect(a.hasAttribute('ping')).toBe(false);
    expect(a.getAttribute('target')).toBe('_blank');
    expect(a.getAttribute('rel')).toContain('noopener');
    expect(a.getAttribute('rel')).toContain('noreferrer');

    cleanup();
  });

  it('blocks javascript: and data: URLs and routes mailto:/tel: to open', () => {
    const jsLink = document.createElement('a');
    jsLink.href = 'javascript:alert(1)';
    document.body.appendChild(jsLink);

    const mailLink = document.createElement('a');
    mailLink.href = 'mailto:user@example.com';
    document.body.appendChild(mailLink);

    let openedUrl = '';
    const cleanup = installSandboxHardening(
      (url) => {
        openedUrl = url;
      },
      () => {},
    );

    const jsEv = new MouseEvent('click', { bubbles: true, cancelable: true });
    jsLink.dispatchEvent(jsEv);
    expect(jsEv.defaultPrevented).toBe(true);
    expect(openedUrl).toBe('');

    const mailEv = new MouseEvent('click', { bubbles: true, cancelable: true });
    mailLink.dispatchEvent(mailEv);
    expect(mailEv.defaultPrevented).toBe(true);
    expect(openedUrl).toBe('mailto:user@example.com');

    // Test window.open interceptor
    window.open('javascript:void(0)');
    expect(openedUrl).toBe('mailto:user@example.com'); // unchanged, blocked

    window.open('https://example.com/page');
    expect(openedUrl).toBe('https://example.com/page');

    cleanup();
  });

  it('reports up to 3 faults for unhandled errors and rejections', () => {
    const faults: string[] = [];
    const cleanup = installSandboxHardening(
      () => {},
      (msg) => {
        faults.push(msg);
      },
    );

    window.dispatchEvent(new ErrorEvent('error', { message: 'Fault 1' }));
    window.dispatchEvent(new ErrorEvent('error', { message: 'Fault 2' }));
    const rejEvent = new Event('unhandledrejection');
    (rejEvent as any).reason = new Error('Fault 3');
    window.dispatchEvent(rejEvent);
    // 4th fault should be ignored
    window.dispatchEvent(new ErrorEvent('error', { message: 'Fault 4' }));

    expect(faults.length).toBe(3);
    expect(faults[0]).toBe('Fault 1');
    expect(faults[1]).toBe('Fault 2');
    expect(faults[2]).toBe('Fault 3');

    cleanup();
  });

  it('forces no-referrer meta and blocks blob: links and window.open', () => {
    const existing = document.createElement('meta');
    existing.setAttribute('name', 'referrer');
    existing.setAttribute('content', 'unsafe-url');
    document.head.appendChild(existing);

    const blobLink = document.createElement('a');
    blobLink.href = 'blob:https://example.com/123';
    document.body.appendChild(blobLink);

    let openedUrl = '';
    const cleanup = installSandboxHardening(
      (url) => {
        openedUrl = url;
      },
      () => {},
    );

    expect(existing.getAttribute('content')).toBe('no-referrer');

    const ev = new MouseEvent('click', { bubbles: true, cancelable: true });
    blobLink.dispatchEvent(ev);
    expect(ev.defaultPrevented).toBe(true);
    expect(openedUrl).toBe('');

    window.open('blob:null/abc');
    expect(openedUrl).toBe('');

    cleanup();
  });

  it('polyfills localStorage/sessionStorage and boots BrowserRuntime under opaque-origin CSP lockdown', () => {
    const origLocal = Object.getOwnPropertyDescriptor(window, 'localStorage');
    const origSession = Object.getOwnPropertyDescriptor(window, 'sessionStorage');
    const origEval = (window as any).eval;
    const origFetch = (window as any).fetch;
    const deny = () => {
      throw new DOMException('opaque origin sandbox', 'SecurityError');
    };
    Object.defineProperty(window, 'localStorage', { get: deny, configurable: true });
    Object.defineProperty(window, 'sessionStorage', { get: deny, configurable: true });
    (window as any).eval = () => {
      throw new EvalError('CSP blocked eval');
    };
    (window as any).fetch = () => Promise.reject(new DOMException('CSP connect-src none', 'NetworkError'));

    let runtime: BrowserRuntime | undefined;
    try {
      installStoragePolyfill();
      window.localStorage.setItem('k', 'v');
      window.sessionStorage.setItem('s', '1');
      expect(window.localStorage.getItem('k')).toBe('v');
      expect(window.sessionStorage.getItem('s')).toBe('1');

      runtime = new BrowserRuntime({
        protocol: 2,
        appOrigins: ['tauri://localhost'],
        explainerId: 'exp-hardened',
        slug: 'hardened',
        version: 1,
        theme: 'dark',
        state: {},
        store: {},
      });
      expect(runtime.id).toBe('exp-hardened');
      expect(document.querySelector('meta[name="referrer"]')?.getAttribute('content')).toBe('no-referrer');
      expect(() => window.dispatchEvent(new ErrorEvent('error', { message: 'CSP check' }))).not.toThrow();
    } finally {
      runtime?.destroy();
      if (origLocal) Object.defineProperty(window, 'localStorage', origLocal);
      if (origSession) Object.defineProperty(window, 'sessionStorage', origSession);
      (window as any).eval = origEval;
      (window as any).fetch = origFetch;
    }
  });
});
