// Whether a chat may also draw and make documents. Off until turned on, for each chat alone.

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

const held = (): string[] => {
  try {
    const list: unknown = JSON.parse(readPref('visuals') ?? '[]');
    return Array.isArray(list) ? list.filter((id) => typeof id === 'string') : [];
  } catch {
    return [];
  }
};

const has = (id: string | null) => OFFERS_VISUALS && held().includes(id ?? NEW);

function keep(id: string | null, on: boolean) {
  const rest = held().filter((other) => other !== (id ?? NEW));
  writePref('visuals', JSON.stringify(on ? [...rest, id ?? NEW].slice(-KEPT) : rest));
}

/** What the next message in `id` may make. */
export const producersFor = (id: string): readonly string[] => (has(id) ? PRODUCT.optionalProducers : []);

/** The new chat got its id: what was chosen before its first message goes with it. */
export function adoptVisuals(id: string): void {
  if (!has(null)) return;
  keep(null, false);
  keep(id, true);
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
