// @vitest-environment jsdom
// Twelve languages, one set of keys: a missing word falls back to English silently,
// and a dropped placeholder loses the number or name it was meant to carry.
import { describe, expect, it } from 'vitest';
import { DICTIONARIES, detectLocale, LANGUAGES, matchLocale, setLocale, t, tn } from '../src/i18n';
import { en, type MessageKey } from '../src/i18n/en';

const placeholders = (text: string) => [...text.matchAll(/\{(\w+)\}/g)].map((m) => m[1]).sort();

describe('dictionaries', () => {
  it('every language says every English key, with the same placeholders', () => {
    const keys = Object.keys(en) as MessageKey[];
    for (const { code } of LANGUAGES) {
      const dict = DICTIONARIES[code];
      expect(Object.keys(dict).sort(), code).toEqual([...keys].sort());
      for (const key of keys) {
        expect(dict[key].trim(), `${code} ${key}`).not.toBe('');
        // A singular may spell the count out ("one card"); every other form keeps its slots.
        if (key.endsWith('.one')) continue;
        expect(placeholders(dict[key]), `${code} ${key}`).toEqual(placeholders(en[key]));
      }
    }
  });
});

describe('learner copy', () => {
  it('names no engine, config file or internal term in any language', () => {
    for (const { code } of LANGUAGES) {
      const copy = Object.values(DICTIONARIES[code]).join('\n');
      expect(copy, code).not.toMatch(/local_?engine|omlx|oxil|\bagy\b|\buv\b|explainer|settings\.json|auth\.api_key/i);
      expect(copy, code).not.toMatch(/\b(bets?|betting|wager|gambl\w*|apuestas?|apostas?)\b/i);
    }
  });
});

describe('locale', () => {
  it('maps system tags and stored names onto the twelve', () => {
    expect(detectLocale(['pt-BR', 'en-US'])).toBe('pt');
    expect(detectLocale(['zh-TW'])).toBe('zh-Hans');
    expect(detectLocale(['nl-NL', 'ar-EG'])).toBe('ar');
    expect(detectLocale(['nl-NL'])).toBe('en');
    expect(matchLocale('Spanish')).toBe('es');
    expect(matchLocale('日本語')).toBe('ja');
  });

  it('switching to Arabic turns the document right-to-left and speaks Arabic', () => {
    setLocale('ar');
    expect(document.documentElement.lang).toBe('ar');
    expect(document.documentElement.dir).toBe('rtl');
    expect(t('nav.library')).toBe('المكتبة');
    expect(tn('count.card', 3)).toBe('البطاقات: 3');

    setLocale('en');
    expect(document.documentElement.dir).toBe('ltr');
    expect(tn('count.card', 1)).toBe('1 card');
    expect(tn('count.card', 2)).toBe('2 cards');
  });
});
