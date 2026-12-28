// The few words the reply forms add, in the app's twelve languages.

import { getLocale, type Locale } from '../../i18n';

const KEYS = ['note', 'tip', 'warning', 'steps', 'pros', 'cons', 'sources'] as const;
type Key = (typeof KEYS)[number];

const WORDS: Record<Locale, string> = {
  en: 'Note|Tip|Warning|Steps|Pros|Cons|Sources',
  es: 'Nota|Consejo|Advertencia|Pasos|A favor|En contra|Fuentes',
  'zh-Hans': '注意|提示|警告|步骤|优点|缺点|来源',
  hi: 'ध्यान दें|सुझाव|चेतावनी|चरण|फ़ायदे|नुकसान|स्रोत',
  ar: 'ملاحظة|نصيحة|تحذير|الخطوات|الإيجابيات|السلبيات|المصادر',
  fr: 'Remarque|Astuce|Attention|Étapes|Avantages|Inconvénients|Sources',
  pt: 'Nota|Dica|Atenção|Passos|Prós|Contras|Fontes',
  de: 'Hinweis|Tipp|Warnung|Schritte|Vorteile|Nachteile|Quellen',
  ja: '注意|ヒント|警告|手順|長所|短所|出典',
  ko: '참고|팁|경고|단계|장점|단점|출처',
  ru: 'Примечание|Совет|Предупреждение|Шаги|Плюсы|Минусы|Источники',
  id: 'Catatan|Tips|Peringatan|Langkah|Kelebihan|Kekurangan|Sumber',
};

export const word = (key: Key): string => WORDS[getLocale()].split('|')[KEYS.indexOf(key)]!;
