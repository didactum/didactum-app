// Seamless zero-restart hot-update bootloader for Tauri WebView and headless browser mode.
// Runs before the compiled-in module entry while preserving app origin & IPC.
(() => {
  if (typeof window === 'undefined') return;

  const isTauri = '__TAURI_INTERNALS__' in window;
  // The build writes the brand's scheme on the script tag.
  const SCHEME = document.currentScript?.dataset.hot ?? 'didactum-hot';
  const ORIGIN = isTauri ? `${SCHEME}://localhost` : '/__hot';
  const TIMEOUT_MS = 2000;
  const safePath = (p) =>
    typeof p === 'string' &&
    p.length > 0 &&
    !p.startsWith('/') &&
    !p.includes('..') &&
    !p.includes('\\') &&
    !p.includes('://');

  const notifyBootFailed = (reason) => {
    try {
      if (isTauri) {
        const internals = window.__TAURI_INTERNALS__;
        if (internals && typeof internals.invoke === 'function') {
          void Promise.resolve(
            internals.invoke('didactum_invoke', { cmd: 'app_hot_boot_failed', args: { reason } }),
          ).catch(() => {});
        }
      } else {
        void fetch('/api/cmd/app_hot_boot_failed', {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({ reason }),
        }).catch(() => {});
      }
    } catch {
      // Best-effort rollback signal.
    }
  };

  window.__DIDACTUM_HOT_READY__ = (async () => {
    let manifest;
    const ctrl = new AbortController();
    const timer = setTimeout(() => ctrl.abort(), TIMEOUT_MS);
    try {
      const res = await fetch(`${ORIGIN}/manifest.json`, {
        cache: 'no-store',
        signal: ctrl.signal,
      });
      if (!res.ok) return false;
      manifest = await res.json();
    } catch {
      return false;
    } finally {
      clearTimeout(timer);
    }

    if (!manifest || !safePath(manifest.entryJs)) {
      notifyBootFailed('invalid_manifest');
      return false;
    }

    const compiledSheets = Array.from(document.querySelectorAll('link[rel="stylesheet"]'));
    let hotLink = null;

    try {
      if (manifest.entryCss && safePath(manifest.entryCss)) {
        hotLink = document.createElement('link');
        hotLink.rel = 'stylesheet';
        hotLink.setAttribute(`data-${SCHEME}`, 'css');
        hotLink.href = `${ORIGIN}/web/${manifest.entryCss}`;
        await new Promise((resolve) => {
          const done = () => resolve();
          const cssTimer = setTimeout(done, TIMEOUT_MS);
          hotLink.onload = () => {
            clearTimeout(cssTimer);
            done();
          };
          hotLink.onerror = () => {
            clearTimeout(cssTimer);
            done();
          };
          document.head.appendChild(hotLink);
        });
        for (const sheet of compiledSheets) {
          sheet.disabled = true;
        }
      }

      await import(`${ORIGIN}/web/${manifest.entryJs}`);
      return true;
    } catch {
      if (hotLink) hotLink.remove();
      for (const sheet of compiledSheets) {
        sheet.disabled = false;
      }
      const root = document.getElementById('root');
      if (root) root.innerHTML = '';
      notifyBootFailed('bootloader_import_failed');
      return false;
    }
  })();
})();
