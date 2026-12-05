/**
 * The Study Kit's own words, in the twelve languages Didactum speaks.
 * A page's language is its `<html lang>`; the runtime fills that in from the
 * bootstrap when the page did not say.
 */
import { BRAND } from './brand.generated.js';

export const LOCALES = ['en', 'es', 'zh-Hans', 'hi', 'ar', 'fr', 'pt', 'de', 'ja', 'ko', 'ru', 'id'] as const;
export type Locale = (typeof LOCALES)[number];

export const RTL_LOCALES: ReadonlySet<string> = new Set(['ar']);

/** The closest supported locale for any BCP 47 tag (`pt-BR` → `pt`, `zh-CN` → `zh-Hans`), else `null`. */
export function matchLocale(tag: string | null | undefined): Locale | null {
  if (!tag) return null;
  const lower = tag.trim().replace(/_/g, '-').toLowerCase();
  if (!lower) return null;
  if (lower.startsWith('zh')) {
    // Traditional-script tags have no dictionary of their own; Simplified is the closest.
    return 'zh-Hans';
  }
  const base = lower.split('-')[0];
  return (LOCALES as readonly string[]).includes(base) ? (base as Locale) : null;
}

export const dirOf = (locale: string): 'ltr' | 'rtl' => (RTL_LOCALES.has(locale) ? 'rtl' : 'ltr');

export interface KitStrings {
  scored: string; // {correct} {total} {percent}
  tryAgain: string;
  correct: string;
  notQuite: string;
  question: string; // {n}
  reviewAgain: string;
  deckComplete: string;
  again: string;
  hard: string;
  good: string;
  easy: string;
  showHint: string;
  left: string; // {n}
  step: string; // {n}
  previous: string;
  next: string;
  finish: string;
  done: string;
  graphOf: string; // {formula}
}

export const KIT_STRINGS: Record<Locale, KitStrings> = {
  en: {
    scored: 'You scored {correct} of {total} ({percent}%)',
    tryAgain: 'Try again',
    correct: 'Correct!',
    notQuite: 'Not quite.',
    question: 'Question {n}',
    reviewAgain: 'Review again',
    deckComplete: 'Deck complete.',
    again: 'Again',
    hard: 'Hard',
    good: 'Good',
    easy: 'Easy',
    showHint: 'Show hint',
    left: '{n} left',
    step: 'Step {n}',
    previous: 'Previous',
    next: 'Next',
    finish: 'Finish',
    done: 'Done ✓',
    graphOf: 'Graph of y = {formula}',
  },
  es: {
    scored: 'Acertaste {correct} de {total} ({percent} %)',
    tryAgain: 'Intentar de nuevo',
    correct: '¡Correcto!',
    notQuite: 'No del todo.',
    question: 'Pregunta {n}',
    reviewAgain: 'Repasar de nuevo',
    deckComplete: 'Mazo completado.',
    again: 'Otra vez',
    hard: 'Difícil',
    good: 'Bien',
    easy: 'Fácil',
    showHint: 'Ver pista',
    left: 'Quedan {n}',
    step: 'Paso {n}',
    previous: 'Anterior',
    next: 'Siguiente',
    finish: 'Terminar',
    done: 'Hecho ✓',
    graphOf: 'Gráfica de y = {formula}',
  },
  'zh-Hans': {
    scored: '你答对了 {correct} / {total} 题（{percent}%）',
    tryAgain: '再试一次',
    correct: '正确！',
    notQuite: '不太对。',
    question: '第 {n} 题',
    reviewAgain: '重新复习',
    deckComplete: '本组卡片已完成。',
    again: '重来',
    hard: '困难',
    good: '良好',
    easy: '简单',
    showHint: '显示提示',
    left: '还剩 {n} 张',
    step: '第 {n} 步',
    previous: '上一步',
    next: '下一步',
    finish: '完成',
    done: '已完成 ✓',
    graphOf: 'y = {formula} 的图像',
  },
  hi: {
    scored: 'आपके {total} में से {correct} सही ({percent}%)',
    tryAgain: 'फिर से कोशिश करें',
    correct: 'सही!',
    notQuite: 'पूरी तरह सही नहीं।',
    question: 'प्रश्न {n}',
    reviewAgain: 'फिर से दोहराएँ',
    deckComplete: 'डेक पूरा हुआ।',
    again: 'फिर से',
    hard: 'कठिन',
    good: 'अच्छा',
    easy: 'आसान',
    showHint: 'संकेत दिखाएँ',
    left: '{n} बाकी',
    step: 'चरण {n}',
    previous: 'पिछला',
    next: 'अगला',
    finish: 'समाप्त करें',
    done: 'हो गया ✓',
    graphOf: 'y = {formula} का ग्राफ़',
  },
  ar: {
    scored: 'أجبت عن {correct} من {total} إجابةً صحيحة ({percent}%)',
    tryAgain: 'حاول مرة أخرى',
    correct: 'إجابة صحيحة!',
    notQuite: 'ليس تمامًا.',
    question: 'السؤال {n}',
    reviewAgain: 'راجِع مرة أخرى',
    deckComplete: 'اكتملت المجموعة.',
    again: 'مرة أخرى',
    hard: 'صعب',
    good: 'جيد',
    easy: 'سهل',
    showHint: 'أظهر التلميح',
    left: 'بقي {n}',
    step: 'الخطوة {n}',
    previous: 'السابق',
    next: 'التالي',
    finish: 'إنهاء',
    done: 'تم ✓',
    graphOf: 'التمثيل البياني لـ y = {formula}',
  },
  fr: {
    scored: 'Score : {correct} sur {total} ({percent} %)',
    tryAgain: 'Réessayer',
    correct: 'Exact !',
    notQuite: 'Pas tout à fait.',
    question: 'Question {n}',
    reviewAgain: 'Réviser à nouveau',
    deckComplete: 'Paquet terminé.',
    again: 'À revoir',
    hard: 'Difficile',
    good: 'Bien',
    easy: 'Facile',
    showHint: 'Afficher l’indice',
    left: 'Encore {n}',
    step: 'Étape {n}',
    previous: 'Précédent',
    next: 'Suivant',
    finish: 'Terminer',
    done: 'Terminé ✓',
    graphOf: 'Courbe de y = {formula}',
  },
  pt: {
    scored: 'Você acertou {correct} de {total} ({percent}%)',
    tryAgain: 'Tentar de novo',
    correct: 'Correto!',
    notQuite: 'Não exatamente.',
    question: 'Pergunta {n}',
    reviewAgain: 'Revisar de novo',
    deckComplete: 'Baralho concluído.',
    again: 'De novo',
    hard: 'Difícil',
    good: 'Bom',
    easy: 'Fácil',
    showHint: 'Mostrar dica',
    left: 'Faltam {n}',
    step: 'Passo {n}',
    previous: 'Anterior',
    next: 'Próximo',
    finish: 'Concluir',
    done: 'Concluído ✓',
    graphOf: 'Gráfico de y = {formula}',
  },
  de: {
    scored: 'Du hast {correct} von {total} richtig ({percent} %)',
    tryAgain: 'Noch einmal',
    correct: 'Richtig!',
    notQuite: 'Nicht ganz.',
    question: 'Frage {n}',
    reviewAgain: 'Erneut wiederholen',
    deckComplete: 'Stapel abgeschlossen.',
    again: 'Nochmal',
    hard: 'Schwer',
    good: 'Gut',
    easy: 'Leicht',
    showHint: 'Hinweis zeigen',
    left: 'Noch {n}',
    step: 'Schritt {n}',
    previous: 'Zurück',
    next: 'Weiter',
    finish: 'Abschließen',
    done: 'Fertig ✓',
    graphOf: 'Graph von y = {formula}',
  },
  ja: {
    scored: '{total} 問中 {correct} 問正解（{percent}%）',
    tryAgain: 'もう一度挑戦',
    correct: '正解！',
    notQuite: '惜しい。',
    question: '問題 {n}',
    reviewAgain: 'もう一度復習',
    deckComplete: 'このデッキは完了です。',
    again: 'もう一度',
    hard: '難しい',
    good: '普通',
    easy: '簡単',
    showHint: 'ヒントを表示',
    left: '残り {n} 枚',
    step: 'ステップ {n}',
    previous: '前へ',
    next: '次へ',
    finish: '完了する',
    done: '完了 ✓',
    graphOf: 'y = {formula} のグラフ',
  },
  ko: {
    scored: '{total}문제 중 {correct}문제 정답 ({percent}%)',
    tryAgain: '다시 풀기',
    correct: '정답!',
    notQuite: '아쉬워요.',
    question: '문제 {n}',
    reviewAgain: '다시 복습하기',
    deckComplete: '덱을 모두 마쳤어요.',
    again: '다시',
    hard: '어려움',
    good: '보통',
    easy: '쉬움',
    showHint: '힌트 보기',
    left: '{n}장 남음',
    step: '{n}단계',
    previous: '이전',
    next: '다음',
    finish: '마치기',
    done: '완료 ✓',
    graphOf: 'y = {formula}의 그래프',
  },
  ru: {
    scored: 'Правильных ответов: {correct} из {total} ({percent} %)',
    tryAgain: 'Попробовать снова',
    correct: 'Верно!',
    notQuite: 'Не совсем.',
    question: 'Вопрос {n}',
    reviewAgain: 'Повторить ещё раз',
    deckComplete: 'Колода пройдена.',
    again: 'Снова',
    hard: 'Трудно',
    good: 'Хорошо',
    easy: 'Легко',
    showHint: 'Показать подсказку',
    left: 'Осталось: {n}',
    step: 'Шаг {n}',
    previous: 'Назад',
    next: 'Далее',
    finish: 'Завершить',
    done: 'Готово ✓',
    graphOf: 'График y = {formula}',
  },
  id: {
    scored: 'Skor Anda {correct} dari {total} ({percent}%)',
    tryAgain: 'Coba lagi',
    correct: 'Benar!',
    notQuite: 'Belum tepat.',
    question: 'Soal {n}',
    reviewAgain: 'Ulangi lagi',
    deckComplete: 'Dek selesai.',
    again: 'Ulang',
    hard: 'Sulit',
    good: 'Baik',
    easy: 'Mudah',
    showHint: 'Tampilkan petunjuk',
    left: '{n} tersisa',
    step: 'Langkah {n}',
    previous: 'Sebelumnya',
    next: 'Berikutnya',
    finish: 'Selesaikan',
    done: 'Selesai ✓',
    graphOf: 'Grafik y = {formula}',
  },
};

/** The page's locale: its `<html lang>`, else the bootstrap's, else English. */
export function pageLocale(doc: Document = document): Locale {
  const boot = (globalThis as any)[BRAND.RUNTIME_BOOT_GLOBAL] as { locale?: string } | undefined;
  return matchLocale(doc.documentElement.getAttribute('lang')) ?? matchLocale(boot?.locale) ?? 'en';
}

/** A Study Kit string in the page's language, with `{name}` placeholders filled. */
export function kitText(key: keyof KitStrings, vars: Record<string, string | number> = {}, locale = pageLocale()): string {
  const template = KIT_STRINGS[locale][key] || KIT_STRINGS.en[key];
  return template.replace(/\{(\w+)\}/g, (whole, name: string) => (name in vars ? String(vars[name]) : whole));
}

/**
 * Gives the page the learner's language and direction when it did not declare its
 * own. A page that says `lang` keeps it: its content is in that language.
 */
export function applyDocumentLocale(boot: { locale?: string; dir?: string } | undefined, doc: Document = document): void {
  const root = doc.documentElement;
  const declared = matchLocale(root.getAttribute('lang'));
  const locale = declared ?? matchLocale(boot?.locale);
  if (!locale) return;
  if (!root.getAttribute('lang')) root.setAttribute('lang', locale);
  if (!root.getAttribute('dir')) {
    root.setAttribute('dir', declared ? dirOf(declared) : boot?.dir === 'rtl' || boot?.dir === 'ltr' ? boot.dir : dirOf(locale));
  }
}
