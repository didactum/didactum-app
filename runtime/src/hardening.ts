import * as BRAND from './brand.generated.js';

const BAD_SCHEME = /^(javascript|data|blob):/;
const EXTERNAL_SCHEME = /^(mailto|tel|sms):/;

export function installSandboxHardening(
  openUrl: (url: string) => void,
  reportFault: (message: string) => void,
): () => void {
  const hasDoc = typeof document !== 'undefined';
  const hasWin = typeof window !== 'undefined';

  // 1. Force no-referrer meta
  if (hasDoc) {
    try {
      let meta = document.querySelector('meta[name="referrer"]');
      if (!meta) {
        meta = document.createElement('meta');
        meta.setAttribute('name', 'referrer');
        (document.head || document.documentElement).appendChild(meta);
      }
      meta.setAttribute('content', 'no-referrer');
    } catch {
      // Ignore
    }
  }

  // 2. Click interceptor for links
  function handleClick(e: MouseEvent): void {
    const anchor = (e.target as Element | null)?.closest?.('a');
    if (!anchor) return;
    anchor.removeAttribute('ping');

    const href = anchor.getAttribute('href');
    if (!href) return;

    const lower = href.trim().toLowerCase();
    if (BAD_SCHEME.test(lower)) {
      e.preventDefault();
      e.stopPropagation();
      return;
    }
    if (EXTERNAL_SCHEME.test(lower)) {
      e.preventDefault();
      e.stopPropagation();
      openUrl(href);
      return;
    }
    if (/^(https?:)?\/\//.test(lower)) {
      anchor.setAttribute('target', '_blank');
      const parts = new Set((anchor.getAttribute('rel') || '').toLowerCase().split(/\s+/).filter(Boolean));
      parts.add('noopener');
      parts.add('noreferrer');
      anchor.setAttribute('rel', [...parts].join(' '));
    }
  }

  // 3. Patch window.open
  if (hasWin) {
    try {
      window.open = function (url?: string | URL): Window | null {
        if (!url) return null;
        const urlStr = typeof url === 'string' ? url : url.toString();
        const lower = urlStr.trim().toLowerCase();
        if (!BAD_SCHEME.test(lower) && (EXTERNAL_SCHEME.test(lower) || /^https?:/.test(lower))) {
          openUrl(urlStr);
        }
        return null;
      } as any;
    } catch {
      // Ignore
    }
  }

  // 4. Fault reporting (up to 3 faults <= 300 chars)
  let faultCount = 0;
  const report = (text: unknown) => {
    if (faultCount < 3) {
      faultCount++;
      reportFault(String(text || 'Error').slice(0, 300));
    }
  };
  const handleError = (e: ErrorEvent) => report(e.message || e.error);
  const handleRejection = (e: PromiseRejectionEvent) =>
    report(e.reason?.message || e.reason || 'Unhandled rejection');

  if (hasDoc) try { document.addEventListener('click', handleClick, true); } catch {}
  if (hasWin) try {
    window.addEventListener('error', handleError);
    window.addEventListener('unhandledrejection', handleRejection);
  } catch {}

  return function cleanup() {
    if (hasDoc) try { document.removeEventListener('click', handleClick, true); } catch {}
    if (hasWin) try {
      window.removeEventListener('error', handleError);
      window.removeEventListener('unhandledrejection', handleRejection);
    } catch {}
  };
}
