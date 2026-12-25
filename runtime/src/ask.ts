/**
 * Lazy sibling of the Study Kit: select a passage in the app, then "Ask" sends it to the tutor.
 * The kit loads it on the first selection.
 */
import { kitText } from './i18n.js';
import type { DidactumSdk } from './types.js';

const sdk = (): Partial<DidactumSdk> | undefined => (window as any).Didactum;

const ASK_MIN = 4;
const ASK_MAX = 280;
const ASK_DEBOUNCE_MS = 180;
const NOT_PROSE = 'input,textarea,select,button,[contenteditable],svg,canvas,.dkx-option,.dkx-card';

/** The heading a passage sits under: the last one before it in document order. */
function headingBefore(node: Node): string {
  let found = '';
  for (const heading of document.querySelectorAll('h1,h2,h3,h4,h5,h6')) {
    if (!(heading.compareDocumentPosition(node) & Node.DOCUMENT_POSITION_FOLLOWING) && heading !== node) continue;
    found = (heading.textContent ?? '').replace(/\s+/g, ' ').trim().slice(0, 120);
  }
  return found;
}

function installHighlightAsk(): void {
  let pill: HTMLButtonElement | null = null;
  let timer: ReturnType<typeof setTimeout> | null = null;
  let quote = '';
  let heading = '';

  const hide = () => {
    if (timer) clearTimeout(timer);
    timer = null;
    pill?.remove();
    pill = null;
  };

  const consider = () => {
    timer = null;
    const selection = getSelection();
    if (!selection || selection.isCollapsed || !selection.rangeCount || !sdk()?.askTutor) return hide();
    const text = selection.toString().replace(/\s+/g, ' ').trim();
    const range = selection.getRangeAt(0);
    const host = range.commonAncestorContainer;
    const element = host.nodeType === Node.ELEMENT_NODE ? (host as Element) : host.parentElement;
    if (text.length < ASK_MIN || text.length > ASK_MAX || !element || element.closest(NOT_PROSE)) return hide();
    const rect = range.getBoundingClientRect();
    if (!rect.width && !rect.height) return hide();
    quote = text;
    heading = headingBefore(range.startContainer);
    if (!pill) {
      pill = document.createElement('button');
      pill.type = 'button';
      pill.className = 'dkx-ask-pill';
      pill.textContent = kitText('ask');
      pill.addEventListener('click', () => {
        const context: Record<string, unknown> = { quote };
        if (heading) context.heading = heading;
        sdk()?.askTutor?.(heading ? `About “${quote}” (under “${heading}”)` : `About “${quote}”`, context)?.catch?.(() => {});
        hide();
        getSelection()?.removeAllRanges();
      });
      // Pressing the pill must not collapse the selection it quotes.
      pill.addEventListener('mousedown', (e) => e.preventDefault());
      document.body.append(pill);
    }
    const width = pill.offsetWidth || 48;
    pill.style.left = `${Math.min(Math.max(rect.left + rect.width / 2 - width / 2 + scrollX, 4), document.documentElement.scrollWidth - width - 4)}px`;
    pill.style.top = `${Math.max(4, rect.top + scrollY - 34)}px`;
  };

  const changed = () => {
    if (timer) clearTimeout(timer);
    if (getSelection()?.isCollapsed) return hide();
    timer = setTimeout(consider, ASK_DEBOUNCE_MS);
  };
  document.addEventListener('selectionchange', changed);
  window.addEventListener('scroll', hide, { capture: true, passive: true });
  document.addEventListener('keydown', (e) => e.key === 'Escape' && hide());
  // The selection that loaded this file is already there.
  changed();
}

installHighlightAsk();
