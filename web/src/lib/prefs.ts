// Per-device conveniences. The backend settings stay the source of truth for the theme;
// this copy only avoids a flash of the wrong board while they load.

import { BRAND, PRODUCT } from '../brand.generated';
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

export const storedSkin = (): Skin => parseSkin(readPref('skin')) ?? (PRODUCT.modes.includes('study') ? 'classic' : 'modern');

export function applySkin(skin: Skin): void {
  document.documentElement.dataset.skin = skin;
  writePref('skin', skin);
}

const mix = (color: string, percent: number, other: string) => `color-mix(in srgb, ${color} ${percent}%, ${other})`;

/** One theme from the brand's colours. The skins keep their shapes and fonts. */
const palette = (theme: Theme, ground: string, ink: string, accent: string) => `
:root[data-theme='${theme}'][data-skin] {
  --canvas: ${ground};
  --panel: ${mix(ground, 95, ink)};
  --card: ${mix(ground, 91, ink)};
  --card-hover: ${mix(ground, 86, ink)};
  --ink: ${ink};
  --ink-muted: ${mix(ink, 68, ground)};
  --accent: ${accent};
  --accent-hover: ${mix(accent, 85, ink)};
  --accent-soft: ${mix(accent, 15, 'transparent')};
  --on-accent: ${ground};
  --line: ${mix(ink, 11, 'transparent')};
  --line-strong: ${mix(ink, 22, 'transparent')};
  --wood: ${BRAND.WOOD_COLOR};
  --wood-lit: ${mix(BRAND.WOOD_COLOR, 80, 'white')};
  --wood-shade: ${mix(BRAND.WOOD_COLOR, 75, 'black')};
}`;

/** The brand's name and, without study mode, its colours in place of the classroom ones. */
export function applyBrand(): void {
  document.title = BRAND.DISPLAY;
  if (PRODUCT.modes.includes('study')) return;
  const { ACCENT_COLOR: accent, SURFACE_COLOR: dark, PAPER_COLOR: light } = BRAND;
  const style = document.createElement('style');
  // On paper the accent is darkened until text in it can be read.
  style.textContent = palette('dark', dark, light, accent) + palette('light', light, dark, mix(accent, 50, dark));
  document.head.append(style);
}
