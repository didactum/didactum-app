// Whether a chat may also draw and make interactive artifacts. On by default when the brand
// offers visuals, and opt-out per chat in one tap for plain-text replies.

import { useState } from 'preact/hooks';
import { PRODUCT } from '../brand.generated';
import { readPref, writePref } from './prefs';

const KEPT = 200;
/** A chat that has no id before its first message. */
const NEW = 'new';
/** The Tasks window's own answer. */
export const TASKS = 'tasks';

/** False where the brand offers nothing to turn on. */
export const OFFERS_VISUALS = PRODUCT.optionalProducers.length > 0;

const optedOut = (): string[] => {
  try {
    const list: unknown = JSON.parse(readPref('visuals_off') ?? '[]');
    return Array.isArray(list) ? list.filter((id) => typeof id === 'string') : [];
  } catch {
    return [];
  }
};

const has = (id: string | null) => OFFERS_VISUALS && !optedOut().includes(id ?? NEW);

function keep(id: string | null, on: boolean) {
  const key = id ?? NEW;
  const rest = optedOut().filter((other) => other !== key);
  writePref('visuals_off', JSON.stringify(on ? rest : [...rest, key].slice(-KEPT)));
}

/** What the next message in `id` may make. */
export const producersFor = (id: string): readonly string[] => (has(id) ? PRODUCT.optionalProducers : []);

/** The new chat got its id: carry an explicit opt-out with it, then reset NEW back to default ON. */
export function adoptVisuals(id: string): void {
  if (!OFFERS_VISUALS || has(null)) return;
  keep(null, true);
  keep(id, false);
}

export function useVisuals(id: string | null): [boolean, () => void] {
  const [, redraw] = useState(0);
  const on = has(id);
  return [
    on,
    () => {
      keep(id, !on);
      redraw((n) => n + 1);
    },
  ];
}
