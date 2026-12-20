// Per-device conveniences. The backend settings stay the source of truth for the theme;
// this copy only avoids a flash of the wrong board while they load.

import { BRAND } from '../brand.generated';
import type { Skin, Theme } from '../types';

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

export function removePref(name: string): void {
  try {
    localStorage.removeItem?.(BRAND.STORAGE_KEY_PREFIX + name);
  } catch {
    // Private mode or minimal test stubs without removeItem.
  }
}

export const storedTheme = (): Theme => (readPref('theme') === 'light' ? 'light' : 'dark');

export function applyTheme(theme: Theme): void {
  document.documentElement.dataset.theme = theme;
  writePref('theme', theme);
}

export function parseSkin(value: unknown): Skin | null {
  return value === 'classic' || value === 'modern' || value === 'minimalist' ? value : null;
}

export const storedSkin = (): Skin => parseSkin(readPref('skin')) ?? 'classic';

export function applySkin(skin: Skin): void {
  document.documentElement.dataset.skin = skin;
  writePref('skin', skin);
}
