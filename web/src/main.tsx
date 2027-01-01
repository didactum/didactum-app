import { render } from 'preact';
import { call } from './api';
import { App } from './app';
import { BRAND } from './brand.generated';
import { ErrorBoundary } from './components/ui';
import { applyDocumentLocale } from './i18n';
import { applyBrand, applySkin, applyTheme, storedSkin, storedTheme } from './lib/prefs';
import './styles/tokens.css';
import './styles/shell.css';
import './styles/views.css';
import './styles/code.css';
import './styles/work.css';

declare global {
  interface Window {
    __DIDACTUM_HOT_READY__?: Promise<boolean>;
  }
}

const isHotBundle =
  typeof import.meta !== 'undefined' &&
  typeof import.meta.url === 'string' &&
  (import.meta.url.startsWith(`${BRAND.HOT_SCHEME}:`) || import.meta.url.includes('/__hot/web/'));

async function boot() {
  if (!isHotBundle && typeof window !== 'undefined' && window.__DIDACTUM_HOT_READY__) {
    const hotLoaded = await window.__DIDACTUM_HOT_READY__;
    if (hotLoaded) return;
  }

  applyBrand();
  applyTheme(storedTheme());
  applySkin(storedSkin());
  // lang and dir are right before the first paint, so an Arabic learner never sees the layout flip.
  applyDocumentLocale();

  render(
    <ErrorBoundary>
      <App />
    </ErrorBoundary>,
    document.getElementById('root')!,
  );

  if (isHotBundle) {
    void call('app_hot_boot_ok').catch(() => {});
  }
}

void boot();
