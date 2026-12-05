import { BRAND } from './brand.generated.js';

export function installSandboxHardening(
  openUrl: (url: string) => void,
  reportFault: (message: string) => void,
): () => void {
  // 1. Force no-referrer meta
  if (typeof document !== 'undefined') {
    try {
      let meta = document.querySelector('meta[name="referrer"]');
      if (!meta) {
        meta = document.createElement('meta');
        meta.setAttribute('name', 'referrer');
        meta.setAttribute('content', 'no-referrer');
        (document.head || document.documentElement).appendChild(meta);
      } else {
        meta.setAttribute('content', 'no-referrer');
      }
    } catch {
      // Ignore
    }
  }

  // 2. Click interceptor for links
  function handleClick(e: MouseEvent): void {
    const target = e.target as Element;
    if (!target || typeof target.closest !== 'function') return;

    const anchor = target.closest('a');
    if (!anchor) return;

    if (anchor.hasAttribute('ping')) {
      anchor.removeAttribute('ping');
    }

    const href = anchor.getAttribute('href');
    if (!href) return;

    const lower = href.trim().toLowerCase();
    if (lower.startsWith('javascript:') || lower.startsWith('data:') || lower.startsWith('blob:')) {
      e.preventDefault();
      e.stopPropagation();
      return;
    }

    if (lower.startsWith('mailto:') || lower.startsWith('tel:') || lower.startsWith('sms:')) {
      e.preventDefault();
      e.stopPropagation();
      openUrl(href);
      return;
    }

    if (lower.startsWith('http://') || lower.startsWith('https://') || lower.startsWith('//')) {
      anchor.setAttribute('target', '_blank');
      const currentRel = (anchor.getAttribute('rel') || '').toLowerCase();
      const parts = new Set(currentRel.split(/\s+/).filter(Boolean));
      parts.add('noopener');
      parts.add('noreferrer');
      anchor.setAttribute('rel', Array.from(parts).join(' '));
    }
  }

  if (typeof document !== 'undefined') {
    try {
      document.addEventListener('click', handleClick, true);
    } catch {
      // Ignore
    }
  }

  // 3. Patch window.open
  if (typeof window !== 'undefined') {
    try {
      window.open = function (url?: string | URL): Window | null {
        if (!url) return null;
        const urlStr = typeof url === 'string' ? url : url.toString();
        const lower = urlStr.trim().toLowerCase();
        if (lower.startsWith('javascript:') || lower.startsWith('data:') || lower.startsWith('blob:')) {
          return null;
        }
        if (
          lower.startsWith('http://') ||
          lower.startsWith('https://') ||
          lower.startsWith('mailto:') ||
          lower.startsWith('tel:') ||
          lower.startsWith('sms:')
        ) {
          openUrl(urlStr);
          return null;
        }
        return null;
      } as any;
    } catch {
      // Ignore
    }
  }

  // 4. Fault reporting (up to 3 faults <= 300 chars)
  let faultCount = 0;
  const MAX_FAULTS = 3;

  function handleError(event: ErrorEvent): void {
    if (faultCount >= MAX_FAULTS) return;
    faultCount++;
    const text = event.message || String(event.error || 'Error');
    reportFault(text.slice(0, 300));
  }

  function handleRejection(event: PromiseRejectionEvent): void {
    if (faultCount >= MAX_FAULTS) return;
    faultCount++;
    const reason = event.reason;
    const text = reason?.message || String(reason || 'Unhandled rejection');
    reportFault(text.slice(0, 300));
  }

  if (typeof window !== 'undefined') {
    try {
      window.addEventListener('error', handleError);
      window.addEventListener('unhandledrejection', handleRejection);
    } catch {
      // Ignore
    }
  }

  return function cleanup() {
    if (typeof document !== 'undefined') {
      try {
        document.removeEventListener('click', handleClick, true);
      } catch {
        // Ignore
      }
    }
    if (typeof window !== 'undefined') {
      try {
        window.removeEventListener('error', handleError);
        window.removeEventListener('unhandledrejection', handleRejection);
      } catch {
        // Ignore
      }
    }
  };
}
