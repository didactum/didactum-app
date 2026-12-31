// The app's words in the twelve languages Didactum speaks.
// `t` reads the current locale; the App re-renders the tree when it changes (`useLocale`).

import { useEffect, useState } from 'preact/hooks';
import { DISPLAY } from '../brand.generated';
import { readPref, writePref } from '../lib/prefs';
import { en, type MessageKey, type Messages } from './en';
import { ar } from './locales/ar';
import { de } from './locales/de';
import { es } from './locales/es';
import { fr } from './locales/fr';
import { hi } from './locales/hi';
import { id } from './locales/id';
import { ja } from './locales/ja';
import { ko } from './locales/ko';
import { pt } from './locales/pt';
import { ru } from './locales/ru';
import { zhHans } from './locales/zh-Hans';

export type { MessageKey, Messages };

export const LANGUAGES = [
  { code: 'en', native: 'English' },
  { code: 'es', native: 'Español' },
  { code: 'zh-Hans', native: '简体中文' },
  { code: 'hi', native: 'हिन्दी' },
  { code: 'ar', native: 'العربية' },
  { code: 'fr', native: 'Français' },
  { code: 'pt', native: 'Português' },
  { code: 'de', native: 'Deutsch' },
  { code: 'ja', native: '日本語' },
  { code: 'ko', native: '한국어' },
  { code: 'ru', native: 'Русский' },
  { code: 'id', native: 'Bahasa Indonesia' },
] as const;

export type Locale = (typeof LANGUAGES)[number]['code'];

export const DICTIONARIES: Record<Locale, Messages> = {
  en,
  es,
  'zh-Hans': zhHans,
  hi,
  ar,
  fr,
  pt,
  de,
  ja,
  ko,
  ru,
  id,
};

const RTL: ReadonlySet<Locale> = new Set(['ar']);
export const isRtl = (locale: Locale): boolean => RTL.has(locale);

/** English and native names the backend may have stored before languages were a fixed list. */
const NAMES: Record<string, Locale> = {
  english: 'en',
  spanish: 'es',
  chinese: 'zh-Hans',
  mandarin: 'zh-Hans',
  hindi: 'hi',
  arabic: 'ar',
  french: 'fr',
  portuguese: 'pt',
  german: 'de',
  japanese: 'ja',
  korean: 'ko',
  russian: 'ru',
  indonesian: 'id',
  bahasa: 'id',
};

/** The closest of the twelve to any tag or language name (`pt-BR`, `zh-TW`, `Spanish`), else `null`. */
export function matchLocale(raw: string | null | undefined): Locale | null {
  const lower = (raw ?? '').trim().replace(/_/g, '-').toLowerCase();
  if (!lower) return null;
  if (lower.startsWith('zh')) return 'zh-Hans';
  const native = LANGUAGES.find((l) => l.native.toLowerCase() === lower);
  if (native) return native.code;
  if (NAMES[lower]) return NAMES[lower];
  const base = lower.split('-')[0];
  return LANGUAGES.find((l) => l.code === base)?.code ?? null;
}

/** The first of the system's preferred languages Didactum speaks, else English. */
export function detectLocale(preferred: readonly string[] = navigator.languages ?? [navigator.language]): Locale {
  for (const tag of preferred) {
    const found = matchLocale(tag);
    if (found) return found;
  }
  return 'en';
}

let current: Locale = matchLocale(readPref('locale')) ?? detectLocale();
const listeners = new Set<(locale: Locale) => void>();

export const getLocale = (): Locale => current;

/** True once the learner (not the system) has picked a language on this device. */
export const hasChosenLocale = (): boolean => matchLocale(readPref('locale')) !== null;

/** The document follows the locale: `lang` for fonts and screen readers, `dir` for layout. */
export function applyDocumentLocale(locale: Locale = current, doc: Document = document): void {
  doc.documentElement.lang = locale;
  doc.documentElement.dir = isRtl(locale) ? 'rtl' : 'ltr';
}

export function setLocale(locale: Locale): void {
  writePref('locale', locale);
  applyDocumentLocale(locale);
  if (locale === current) return;
  current = locale;
  for (const listener of listeners) listener(locale);
}

/** The current locale; the component re-renders when it changes. */
export function useLocale(): Locale {
  const [locale, set] = useState(current);
  useEffect(() => {
    listeners.add(set);
    set(current);
    return () => void listeners.delete(set);
  }, []);
  return locale;
}

const fill = (template: string, vars: Record<string, string | number>) =>
  template.replace(/\{(\w+)\}/g, (whole, name: string) => (name in vars ? String(vars[name]) : whole));

/** The dictionaries name Didactum; every build says its own name. */
const branded = (text: string): string => text.replaceAll('Didactum', DISPLAY);

/** A UI string in the current language, with `{name}` placeholders filled. */
export function t(key: MessageKey, vars: Record<string, string | number> = {}): string {
  return fill(branded(DICTIONARIES[current][key] || en[key]), vars);
}

type PluralBase = MessageKey extends infer K ? (K extends `${infer B}.one` ? B : never) : never;

/** A counted phrase (`3 cards`) with the plural form the current language uses for `n`. */
export function tn(base: PluralBase, n: number, vars: Record<string, string | number> = {}): string {
  const form = new Intl.PluralRules(current).select(n) === 'one' ? 'one' : 'other';
  return t(`${base}.${form}` as MessageKey, { n, ...vars });
}
