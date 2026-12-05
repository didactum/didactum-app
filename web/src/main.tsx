import { render } from 'preact';
import { App } from './app';
import { ErrorBoundary } from './components/ui';
import { applyDocumentLocale } from './i18n';
import { applyTheme, storedTheme } from './lib/prefs';
import './styles/tokens.css';
import './styles/shell.css';
import './styles/views.css';

applyTheme(storedTheme());
// lang and dir are right before the first paint, so an Arabic learner never sees the layout flip.
applyDocumentLocale();

render(
  <ErrorBoundary>
    <App />
  </ErrorBoundary>,
  document.getElementById('root')!,
);
