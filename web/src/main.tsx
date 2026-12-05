import { render } from 'preact';
import { App } from './app';
import { ErrorBoundary } from './components/ui';
import { applyTheme, storedTheme } from './lib/prefs';
import './styles/tokens.css';
import './styles/shell.css';
import './styles/views.css';

applyTheme(storedTheme());

render(
  <ErrorBoundary>
    <App />
  </ErrorBoundary>,
  document.getElementById('root')!,
);
