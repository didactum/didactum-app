/**
 * The Study Kit's own words, in the twelve languages Didactum speaks.
 * A page's language is its `<html lang>`; the runtime fills that in from the
 * bootstrap when the page did not say.
 */
import * as BRAND from './brand.generated.js';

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
  reviewMissed: string;
  ask: string;
}

export const KIT_STRINGS = /*#__PURE__*/ (() => {
  const keys =
    'scored tryAgain correct notQuite question reviewAgain deckComplete again hard good easy showHint left step previous next finish done graphOf reviewMissed ask'.split(
      ' ',
    ) as (keyof KitStrings)[];
  const rows = [
    'You scored {correct} of {total} ({percent}%)|Try again|Correct!|Not quite.|Question {n}|Review again|Deck complete.|Again|Hard|Good|Easy|Show hint|{n} left|Step {n}|Previous|Next|Finish|Done ✓|Graph of y = {formula}|Review missed with Tutor|Ask',
    'Acertaste {correct} de {total} ({percent} %)|Intentar de nuevo|¡Correcto!|No del todo.|Pregunta {n}|Repasar de nuevo|Mazo completado.|Otra vez|Difícil|Bien|Fácil|Ver pista|Quedan {n}|Paso {n}|Anterior|Siguiente|Terminar|Hecho ✓|Gráfica de y = {formula}|Repasar con Tutor|Preguntar',
    '你答对了 {correct} / {total} 题（{percent}%）|再试一次|正确！|不太对。|第 {n} 题|重新复习|本组卡片已完成。|重来|困难|良好|简单|显示提示|还剩 {n} 张|第 {n} 步|上一步|下一步|完成|已完成 ✓|y = {formula} 的图像|导师复习错题|提问',
    'आपके {total} में से {correct} सही ({percent}%)|फिर से कोशिश करें|सही!|पूरी तरह सही नहीं।|प्रश्न {n}|फिर से दोहराएँ|डेक पूरा हुआ।|फिर से|कठिन|अच्छा|आसान|संकेत दिखाएँ|{n} बाकी|चरण {n}|पिछला|अगला|समाप्त करें|हो गया ✓|y = {formula} का ग्राफ़|ट्यूटर से दोहराएँ|पूछें',
    'أجبت عن {correct} من {total} إجابةً صحيحة ({percent}%)|حاول مرة أخرى|إجابة صحيحة!|ليس تمامًا.|السؤال {n}|راجِع مرة أخرى|اكتملت المجموعة.|مرة أخرى|صعب|جيد|سهل|أظهر التلميح|بقي {n}|الخطوة {n}|السابق|التالي|إنهاء|تم ✓|التمثيل البياني لـ y = {formula}|راجِع مع المعلم|اسأل',
    'Score : {correct} sur {total} ({percent} %)|Réessayer|Exact !|Pas tout à fait.|Question {n}|Réviser à nouveau|Paquet terminé.|À revoir|Difficile|Bien|Facile|Afficher l’indice|Encore {n}|Étape {n}|Précédent|Suivant|Terminer|Terminé ✓|Courbe de y = {formula}|Réviser avec le tuteur|Demander',
    'Você acertou {correct} de {total} ({percent}%)|Tentar de novo|Correto!|Não exatamente.|Pergunta {n}|Revisar de novo|Baralho concluído.|De novo|Difícil|Bom|Fácil|Mostrar dica|Faltam {n}|Passo {n}|Anterior|Próximo|Concluir|Concluído ✓|Gráfico de y = {formula}|Revisar com o tutor|Perguntar',
    'Du hast {correct} von {total} richtig ({percent} %)|Noch einmal|Richtig!|Nicht ganz.|Frage {n}|Erneut wiederholen|Stapel abgeschlossen.|Nochmal|Schwer|Gut|Leicht|Hinweis zeigen|Noch {n}|Schritt {n}|Zurück|Weiter|Abschließen|Fertig ✓|Graph von y = {formula}|Mit Tutor wiederholen|Fragen',
    '{total} 問中 {correct} 問正解（{percent}%）|もう一度挑戦|正解！|惜しい。|問題 {n}|もう一度復習|このデッキは完了です。|もう一度|難しい|普通|簡単|ヒントを表示|残り {n} 枚|ステップ {n}|前へ|次へ|完了する|完了 ✓|y = {formula} のグラフ|チューターと復習|質問',
    '{total}문제 중 {correct}문제 정답 ({percent}%)|다시 풀기|정답!|아쉬워요.|문제 {n}|다시 복습하기|덱을 모두 마쳤어요.|다시|어려움|보통|쉬움|힌트 보기|{n}장 남음|{n}단계|이전|다음|마치기|완료 ✓|y = {formula}의 그래프|튜터와 복습|질문',
    'Правильных ответов: {correct} из {total} ({percent} %)|Попробовать снова|Верно!|Не совсем.|Вопрос {n}|Повторить ещё раз|Колода пройдена.|Снова|Трудно|Хорошо|Легко|Показать подсказку|Осталось: {n}|Шаг {n}|Назад|Далее|Завершить|Готово ✓|График y = {formula}|Повторить с тьютором|Спросить',
    'Skor Anda {correct} dari {total} ({percent}%)|Coba lagi|Benar!|Belum tepat.|Soal {n}|Ulangi lagi|Dek selesai.|Ulang|Sulit|Baik|Mudah|Tampilkan petunjuk|{n} tersisa|Langkah {n}|Sebelumnya|Berikutnya|Selesaikan|Selesai ✓|Grafik y = {formula}|Ulangi dengan Tutor|Tanya',
  ];
  return Object.fromEntries(
    LOCALES.map((loc, j) => {
      const parts = rows[j].split('|');
      return [loc, Object.fromEntries(keys.map((k, i) => [k, parts[i]]))];
    }),
  ) as Record<Locale, KitStrings>;
})();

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
