import * as BRAND from './brand.generated.js';
import { getByPath } from './utils.js';

export interface BindingController {
  update: (state: Record<string, any>) => void;
  destroy: () => void;
}

export function initBindings(
  getState: () => Record<string, any>,
  onStoreSet?: (key: string, value: any) => void,
): BindingController {
  const BIND_ATTR = `${BRAND.DATA_ATTR_PREFIX}bind`;
  const SHOW_ATTR = `${BRAND.DATA_ATTR_PREFIX}show`;
  const userEdited = new WeakSet<Element>();
  let lastState: Record<string, any> = {};

  function syncElement(el: Element, state: Record<string, any>): void {
    const path = el.getAttribute(BIND_ATTR);
    if (path) {
      const val = getByPath(state, path);
      const str = val != null ? String(val) : '';
      if (el instanceof HTMLInputElement && el.type === 'checkbox') {
        el.checked = Boolean(val);
      } else if (el instanceof HTMLInputElement && el.type === 'radio') {
        el.checked = str === el.value;
      } else if (
        el instanceof HTMLInputElement ||
        el instanceof HTMLTextAreaElement ||
        el instanceof HTMLSelectElement
      ) {
        if (!userEdited.has(el) && (typeof document === 'undefined' || document.activeElement !== el)) {
          el.value = str;
        }
      } else {
        el.textContent = str;
      }
    }

    if (el.hasAttribute(SHOW_ATTR)) {
      const rawPath = el.getAttribute(SHOW_ATTR);
      if (rawPath) {
        const invert = rawPath.startsWith('!');
        const val = getByPath(state, (invert ? rawPath.slice(1) : rawPath).trim());
        const show = invert ? !val : Boolean(val);
        const s = (el as HTMLElement).style;
        if (s && (!show || s.display === 'none')) s.display = show ? '' : 'none';
      }
    }
  }

  function update(state: Record<string, any>): void {
    lastState = state;
    if (typeof document === 'undefined') return;

    try {
      const bound = document.querySelectorAll(`[${BIND_ATTR}], [${SHOW_ATTR}]`);
      for (let i = 0; i < bound.length; i++) {
        syncElement(bound[i], state);
      }
    } catch {
      // Ignore DOM query failures in restricted environments
    }
  }

  function handleInputEvent(e: Event): void {
    const target = e.target as HTMLElement;
    if (!target || typeof target.getAttribute !== 'function') return;
    const path = target.getAttribute(BIND_ATTR);
    if (!path) return;

    userEdited.add(target);

    if (onStoreSet && path.startsWith('store.')) {
      const val =
        target instanceof HTMLInputElement
          ? target.type === 'checkbox'
            ? target.checked
            : target.type === 'number'
              ? target.valueAsNumber
              : target.value
          : (target as HTMLSelectElement).value;
      try {
        onStoreSet(path.slice(6), val);
      } catch {}
    }
  }

  const listen = (add: boolean) => {
    if (typeof document === 'undefined') return;
    for (const ev of ['input', 'change']) {
      try {
        document[add ? 'addEventListener' : 'removeEventListener'](ev, handleInputEvent, true);
      } catch {}
    }
  };
  listen(true);

  let observer: MutationObserver | null = null;
  if (typeof MutationObserver !== 'undefined' && typeof document !== 'undefined') {
    try {
      observer = new MutationObserver((mutations) => {
        const state = getState() || lastState;
        for (const mut of mutations) {
          if (mut.type === 'childList') {
            for (const node of mut.addedNodes) {
              if (node instanceof Element) {
                syncElement(node, state);
                try {
                  for (const child of node.querySelectorAll(`[${BIND_ATTR}], [${SHOW_ATTR}]`)) syncElement(child, state);
                } catch {}
              }
            }
          } else if (mut.type === 'attributes' && mut.target instanceof Element) {
            syncElement(mut.target, state);
          }
        }
      });

      const root = document.body || document.documentElement;
      if (root) {
        observer.observe(root, {
          childList: true,
          subtree: true,
          attributes: true,
          attributeFilter: [BIND_ATTR, SHOW_ATTR],
        });
      }
    } catch {}
  }

  return {
    update,
    destroy() {
      try { observer?.disconnect(); } catch {}
      observer = null;
      listen(false);
    },
  };
}
