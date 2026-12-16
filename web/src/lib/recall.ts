/** One word of a recall answer, with the space or punctuation that follows it. */
export interface RecallWord {
  text: string;
  gap: string;
  same: boolean;
}

// Scripts written without spaces compare character by character.
const WORD = /[\p{Script=Han}\p{Script=Hiragana}\p{Script=Katakana}]|(?:(?![\p{Script=Han}\p{Script=Hiragana}\p{Script=Katakana}])[\p{L}\p{M}\p{N}])+/gu;

function words(text: string): RecallWord[] {
  const found = [...text.matchAll(WORD)];
  return found.map((m, i) => ({
    text: m[0],
    gap: text.slice(m.index + m[0].length, found[i + 1]?.index ?? text.length),
    same: false,
  }));
}

const plain = (markdown: string) => markdown.replace(/[`*_#>$\\]/g, '');
const fold = (word: RecallWord) => word.text.normalize('NFKC').toLocaleLowerCase();

/** Marks the words the two answers share, in order (longest common subsequence). */
export function diffRecall(typed: string, expected: string): { typed: RecallWord[]; expected: RecallWord[] } {
  const a = words(typed);
  const b = words(plain(expected));
  const len = Array.from({ length: a.length + 1 }, () => new Array<number>(b.length + 1).fill(0));
  for (let i = a.length - 1; i >= 0; i--) {
    for (let j = b.length - 1; j >= 0; j--) {
      len[i]![j] = fold(a[i]!) === fold(b[j]!) ? len[i + 1]![j + 1]! + 1 : Math.max(len[i + 1]![j]!, len[i]![j + 1]!);
    }
  }
  for (let i = 0, j = 0; i < a.length && j < b.length; ) {
    if (fold(a[i]!) === fold(b[j]!)) {
      a[i++]!.same = true;
      b[j++]!.same = true;
    } else if (len[i + 1]![j]! >= len[i]![j + 1]!) i++;
    else j++;
  }
  return { typed: a, expected: b };
}
