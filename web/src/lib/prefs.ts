// Per-device conveniences. The backend settings stay the source of truth for the theme;
// this copy only avoids a flash of the wrong board while they load.

import { BRAND } from '../brand.generated';
import type { Theme } from '../types';

export function readPref(name: string): string | null {
  try {
    return localStorage.getItem(BRAND.STORAGE_KEY_PREFIX + name);
  } catch {
    return null;
  }
}

export function writePref(name: string, value: string): void {
  try {
    localStorage.setItem(BRAND.STORAGE_KEY_PREFIX + name, value);
  } catch {
    // Private mode or a full quota: the preference is simply not kept.
  }
}

export const storedTheme = (): Theme => (readPref('theme') === 'light' ? 'light' : 'dark');

export function applyTheme(theme: Theme): void {
  document.documentElement.dataset.theme = theme;
  writePref('theme', theme);
}
