import { BRAND } from './brand.generated.js';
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
    if (el.hasAttribute(BIND_ATTR)) {
      const path = el.getAttribute(BIND_ATTR);
      if (path) {
        const val = getByPath(state, path);
        if (el instanceof HTMLInputElement) {
          if (el.type === 'checkbox') {
            el.checked = Boolean(val);
          } else if (el.type === 'radio') {
            el.checked = String(val) === el.value;
          } else {
            if (!userEdited.has(el) && (typeof document === 'undefined' || document.activeElement !== el)) {
              el.value = val !== undefined && val !== null ? String(val) : '';
            }
          }
        } else if (el instanceof HTMLTextAreaElement || el instanceof HTMLSelectElement) {
          if (!userEdited.has(el) && (typeof document === 'undefined' || document.activeElement !== el)) {
            el.value = val !== undefined && val !== null ? String(val) : '';
          }
        } else {
          el.textContent = val !== undefined && val !== null ? String(val) : '';
        }
      }
    }

    if (el.hasAttribute(SHOW_ATTR)) {
      const rawPath = el.getAttribute(SHOW_ATTR);
      if (rawPath) {
        const invert = rawPath.startsWith('!');
        const path = invert ? rawPath.slice(1).trim() : rawPath.trim();
        const val = getByPath(state, path);
        const shouldShow = invert ? !val : Boolean(val);
        const htmlEl = el as HTMLElement;
        if (htmlEl.style) {
          if (shouldShow) {
            if (htmlEl.style.display === 'none') {
              htmlEl.style.display = '';
            }
          } else {
            htmlEl.style.display = 'none';
          }
        }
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

    if (onStoreSet) {
      const prefix = 'store.';
      if (path.startsWith(prefix)) {
        const storeKey = path.slice(prefix.length);
        let val: any;
        if (target instanceof HTMLInputElement) {
          if (target.type === 'checkbox') val = target.checked;
          else if (target.type === 'number') val = target.valueAsNumber;
          else val = target.value;
        } else if (target instanceof HTMLTextAreaElement || target instanceof HTMLSelectElement) {
          val = target.value;
        }
        try {
          onStoreSet(storeKey, val);
        } catch {
          // Ignore store errors from direct typing
        }
      }
    }
  }

  if (typeof document !== 'undefined') {
    try {
      document.addEventListener('input', handleInputEvent, true);
      document.addEventListener('change', handleInputEvent, true);
    } catch {
      // Ignore
    }
  }

  let observer: MutationObserver | null = null;
  if (typeof MutationObserver !== 'undefined' && typeof document !== 'undefined') {
    try {
      observer = new MutationObserver((mutations) => {
        const state = getState() || lastState;
        for (const mut of mutations) {
          if (mut.type === 'childList') {
            for (let i = 0; i < mut.addedNodes.length; i++) {
              const node = mut.addedNodes[i];
              if (node instanceof Element) {
                syncElement(node, state);
                try {
                  const children = node.querySelectorAll(`[${BIND_ATTR}], [${SHOW_ATTR}]`);
                  for (let j = 0; j < children.length; j++) {
                    syncElement(children[j], state);
                  }
                } catch {
                  // Ignore
                }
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
    } catch {
      // Observer failed to initialize, ignore
    }
  }

  return {
    update,
    destroy() {
      if (observer) {
        try {
          observer.disconnect();
        } catch {
          // Ignore
        }
        observer = null;
      }
      if (typeof document !== 'undefined') {
        try {
          document.removeEventListener('input', handleInputEvent, true);
          document.removeEventListener('change', handleInputEvent, true);
        } catch {
          // Ignore
        }
      }
    },
  };
}
