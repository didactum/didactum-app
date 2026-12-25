import { afterEach, beforeAll, describe, expect, it } from 'vitest';
import { applyDocumentLocale, KIT_STRINGS, LOCALES, matchLocale } from '../src/i18n.js';

const placeholders = (s: string) => [...s.matchAll(/\{(\w+)\}/g)].map((m) => m[1]).sort();

describe('study kit languages', () => {
  beforeAll(async () => {
    await import('../src/kit.js');
  });

  afterEach(() => {
    document.body.innerHTML = '';
    document.documentElement.removeAttribute('lang');
    document.documentElement.removeAttribute('dir');
  });

  it('every locale says every kit string, with the same placeholders as English', () => {
    expect(LOCALES).toHaveLength(12);
    for (const locale of LOCALES) {
      for (const [key, english] of Object.entries(KIT_STRINGS.en)) {
        const said = (KIT_STRINGS[locale] as unknown as Record<string, string>)[key];
        expect(said?.trim(), `${locale}.${key}`).toBeTruthy();
        expect(placeholders(said), `${locale}.${key}`).toEqual(placeholders(english));
      }
    }
  });

  it('maps any tag to the closest supported locale', () => {
    expect(matchLocale('pt-BR')).toBe('pt');
    expect(matchLocale('zh-CN')).toBe('zh-Hans');
    expect(matchLocale('zh_TW')).toBe('zh-Hans');
    expect(matchLocale('AR-eg')).toBe('ar');
    expect(matchLocale('sw')).toBeNull();
  });

  it('gives an undeclared page the learner language and direction, and leaves a declared one alone', () => {
    applyDocumentLocale({ locale: 'ar', dir: 'rtl' });
    expect(document.documentElement.getAttribute('lang')).toBe('ar');
    expect(document.documentElement.getAttribute('dir')).toBe('rtl');

    document.documentElement.setAttribute('lang', 'ja');
    document.documentElement.removeAttribute('dir');
    applyDocumentLocale({ locale: 'ar', dir: 'rtl' });
    expect(document.documentElement.getAttribute('lang')).toBe('ja');
    expect(document.documentElement.getAttribute('dir')).toBe('ltr');
  });

  it('runs a quiz, a deck and a stepper in the page language', () => {
    document.documentElement.setAttribute('lang', 'ar');
    document.body.innerHTML = `<didactum-quiz><script type="application/json">[
      {"q":"1+1?","options":["2","3"],"answer":0}
    ]</script></didactum-quiz>`;
    const quiz = document.body.firstElementChild!;
    expect(quiz.querySelector('.dkx-question')!.getAttribute('aria-label')).toBe('السؤال 1');
    [...quiz.querySelectorAll('button')].find((b) => b.textContent === '3')!.click();
    expect(quiz.textContent).toContain('ليس تمامًا.');
    [...quiz.querySelectorAll('button')].find((b) => b.textContent === '2')!.click();
    expect(quiz.textContent).toContain('أجبت عن 0 من 1');
    expect([...quiz.querySelectorAll('button')].some((b) => b.textContent === 'حاول مرة أخرى')).toBe(true);

    document.documentElement.setAttribute('lang', 'ja');
    document.body.innerHTML = `<didactum-flashcards><script type="application/json">[
      {"front":"犬","back":"dog"}
    ]</script></didactum-flashcards>`;
    const deck = document.body.firstElementChild!;
    expect(deck.textContent).toContain('残り 1 枚');
    (deck.querySelector('.dkx-card') as HTMLButtonElement).click();
    const labels = [...deck.querySelectorAll('.dkx-row button')].map((b) => b.textContent);
    expect(labels).toEqual(['もう一度', '難しい', '普通', '簡単']);

    document.documentElement.setAttribute('lang', 'de');
    document.body.innerHTML = '<didactum-stepper><section>a</section><section>b</section></didactum-stepper>';
    const stepper = document.body.firstElementChild!;
    expect(stepper.querySelector('.dkx-step-title')!.textContent).toBe('Schritt 1');
    const buttons = [...stepper.querySelectorAll('.dkx-row button')].map((b) => b.textContent);
    expect(buttons).toEqual(['Zurück', 'Weiter']);
  });
});
