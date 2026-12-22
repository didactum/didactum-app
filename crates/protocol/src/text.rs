//! The one place text is cut: sentence boundaries, whitespace collapse and length clipping.
//!
//! Sentence boundaries hold in every study language. `.` `!` `?` end a sentence before whitespace;
//! `。！？｡؟।॥` end one on their own, because those scripts do not put a space after the stop.

use std::collections::HashSet;

/// Terminators that need no space after them.
const SELF_CLOSING: &[char] = &['。', '！', '？', '｡', '؟', '۔', '।', '॥', '‼', '‽', '⁇', '⁈', '⁉'];
/// Terminators that end a sentence only before whitespace or the end of the text.
const SPACED: &[char] = &['.', '!', '?'];
/// Quotes and brackets that close over a terminator and stay with their sentence.
const CLOSERS: &[char] = &['"', '\'', '”', '’', '»', '」', '』', '）', ')', ']', '】', '〉', '》', '›'];
/// A `.` after one of these never ends a sentence (lowercase, no trailing dot).
const ABBREVIATIONS: &[&str] = &[
    "e.g", "i.e", "vs", "cf", "dr", "mr", "mrs", "ms", "prof", "fig", "eq", "approx", "u.s", "u.k",
    "z.b", "d.h", "bzw", "т.е", "напр", "см", "рис",
];

fn is_terminator(c: char) -> bool {
    SELF_CLOSING.contains(&c) || SPACED.contains(&c)
}

/// Splits `text` into consecutive spans that join back to exactly `text`. A span ends after its
/// terminator (and any closing quote or bracket) or after a line break; the whitespace between two
/// sentences leads the next span. `3.14` and `e.g. this` do not split.
pub fn sentence_spans(text: &str) -> Vec<&str> {
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let mut spans = Vec::new();
    let mut start = 0usize;
    let mut i = 0usize;
    while i < chars.len() {
        let (at, c) = chars[i];
        if c == '\n' {
            let end = at + 1;
            spans.push(&text[start..end]);
            start = end;
            i += 1;
            continue;
        }
        if !is_terminator(c) {
            i += 1;
            continue;
        }
        let mut j = i + 1;
        let mut self_closing = SELF_CLOSING.contains(&c);
        while j < chars.len() && is_terminator(chars[j].1) {
            self_closing |= SELF_CLOSING.contains(&chars[j].1);
            j += 1;
        }
        let run_len = j - i;
        while j < chars.len() && CLOSERS.contains(&chars[j].1) {
            j += 1;
        }
        let at_end = j == chars.len();
        let before_space = !at_end && chars[j].1.is_whitespace();
        let abbreviated = !self_closing && run_len == 1 && c == '.' && j == i + 1 && ends_abbreviation(&text[start..at]);
        if (self_closing || at_end || before_space) && !abbreviated {
            let end = if at_end { text.len() } else { chars[j].0 };
            spans.push(&text[start..end]);
            start = end;
        }
        i = j;
    }
    if start < text.len() {
        spans.push(&text[start..]);
    }
    spans
}

fn ends_abbreviation(before_dot: &str) -> bool {
    let token = before_dot
        .rsplit(|c: char| c.is_whitespace() || matches!(c, '(' | '[' | '"' | '\u{201C}'))
        .next()
        .unwrap_or("");
    let token = token.to_lowercase();
    ABBREVIATIONS.contains(&token.as_str())
}

/// The sentences of `text`, trimmed, none empty.
pub fn sentences(text: &str) -> Vec<&str> {
    sentence_spans(text).into_iter().map(str::trim).filter(|s| !s.is_empty()).collect()
}

/// The opening sentence, extended until it holds at least four characters.
pub fn first_sentence(text: &str) -> &str {
    let trimmed = text.trim();
    let mut end = 0usize;
    for span in sentence_spans(trimmed) {
        end += span.len();
        let candidate = trimmed[..end].trim();
        if candidate.chars().count() >= 4 {
            return candidate;
        }
    }
    trimmed
}

/// The first `max_sentences` sentences of `text`, trimmed.
pub fn take_sentences(text: &str, max_sentences: usize) -> &str {
    let mut end = 0usize;
    let mut taken = 0usize;
    for span in sentence_spans(text) {
        end += span.len();
        if !span.trim().is_empty() {
            taken += 1;
            if taken >= max_sentences {
                break;
            }
        }
    }
    text[..end].trim()
}

/// Joins every whitespace run into one space and trims the ends.
pub fn collapse_whitespace(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The first `max_chars` characters of `text`.
pub fn truncate_chars(text: &str, max_chars: usize) -> String {
    text.chars().take(max_chars).collect()
}

/// `text` on one line, cut to `max_chars` characters.
pub fn clip(text: &str, max_chars: usize) -> String {
    truncate_chars(&collapse_whitespace(text), max_chars)
}

/// The longest prefix of `input` within `max_bytes` that ends on a character boundary.
pub fn truncate_utf8(input: &str, max_bytes: usize) -> &str {
    if input.len() <= max_bytes {
        return input;
    }
    let mut end = max_bytes;
    while end > 0 && !input.is_char_boundary(end) {
        end -= 1;
    }
    &input[..end]
}

/// Scripts written without spaces between words: a word of these runs on into its neighbours.
pub fn is_unspaced_script(c: char) -> bool {
    matches!(
        c as u32,
        0x3040..=0x30FF   // Hiragana, Katakana
        | 0x31F0..=0x31FF // Katakana extensions
        | 0x3400..=0x4DBF // Han extension A
        | 0x4E00..=0x9FFF // Han
        | 0xF900..=0xFAFF // Han compatibility
        | 0xFF66..=0xFF9F // halfwidth Katakana
        | 0x20000..=0x2FA1F // Han extensions B and beyond
        | 0x0E00..=0x0EFF // Thai, Lao
        | 0x1000..=0x109F // Myanmar
        | 0x1780..=0x17FF // Khmer
    )
}

/// How much a sentence says, in characters: a character of an unspaced script carries about two
/// Latin ones, so a length floor means the same thing in every study language.
pub fn reading_len(text: &str) -> usize {
    text.chars().map(|c| if is_unspaced_script(c) { 2 } else { 1 }).sum()
}

fn is_han_or_kana(c: char) -> bool {
    matches!(
        c as u32,
        0x3040..=0x30FF     // Hiragana, Katakana
        | 0x31F0..=0x31FF   // Katakana extensions
        | 0x3400..=0x4DBF   // Han extension A
        | 0x4E00..=0x9FFF   // Han
        | 0xF900..=0xFAFF   // Han compatibility
        | 0xFF66..=0xFF9F   // halfwidth Katakana
        | 0x20000..=0x2FA1F // Han extensions B and beyond
    )
}

/// Content tokens for topic-likeness comparison across languages.
///
/// Inspects at most the first 20,000 characters, lowercases, splits where `!char::is_alphanumeric`,
/// keeps runs of 3+ chars, and emits overlapping 2-char pairs for any run containing Han,
/// Hiragana, or Katakana.
pub fn content_tokens(text: &str) -> HashSet<String> {
    let lowered: String = text.chars().take(20_000).collect::<String>().to_lowercase();
    let mut tokens = HashSet::new();
    for run in lowered.split(|c: char| !c.is_alphanumeric()) {
        if run.is_empty() {
            continue;
        }
        let chars: Vec<char> = run.chars().collect();
        if chars.iter().any(|&c| is_han_or_kana(c)) {
            for pair in chars.windows(2) {
                tokens.insert(pair.iter().collect());
            }
        } else if chars.len() >= 3 {
            tokens.insert(run.to_string());
        }
    }
    tokens
}

/// Fraction of the smaller token set present in the larger; `0.0` when either set is empty.
pub fn containment(a: &HashSet<String>, b: &HashSet<String>) -> f64 {
    let denom = a.len().min(b.len());
    if denom == 0 {
        return 0.0;
    }
    let (small, large) = if a.len() <= b.len() { (a, b) } else { (b, a) };
    let shared = small.iter().filter(|tok| large.contains(*tok)).count();
    shared as f64 / denom as f64
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One fixture per study language: two sentences, each ending as that language ends them.
    const TWO_SENTENCES: &[(&str, &str, &str)] = &[
        ("en", "Plants make sugar from light.", " Water enters through the roots."),
        ("es", "Las plantas producen azúcar con luz.", " ¿Cómo entra el agua por las raíces?"),
        ("zh-Hans", "植物利用光能制造糖。", "水通过根部进入植物！"),
        ("hi", "पौधे प्रकाश से शर्करा बनाते हैं।", " जल जड़ों से प्रवेश करता है।"),
        ("ar", "تصنع النباتات السكر من الضوء.", " كيف يدخل الماء من الجذور؟"),
        ("fr", "Les plantes fabriquent du sucre avec la lumière.", " L'eau entre par les racines !"),
        ("pt", "As plantas produzem açúcar com a luz.", " A água entra pelas raízes."),
        ("de", "Pflanzen bilden Zucker aus Licht.", " Wasser gelangt über die Wurzeln."),
        ("ja", "植物は光から糖を作ります。", "水は根から入ります！"),
        ("ko", "식물은 빛으로 당을 만듭니다.", " 물은 뿌리로 들어갑니다."),
        ("ru", "Растения создают сахар из света.", " Вода поступает через корни."),
        ("id", "Tumbuhan membuat gula dari cahaya.", " Air masuk melalui akar."),
    ];

    #[test]
    fn every_study_language_splits_into_its_two_sentences() {
        for (code, first, second) in TWO_SENTENCES {
            let text = format!("{first}{second}");
            assert_eq!(sentences(&text), vec![first.trim(), second.trim()], "{code}");
        }
    }

    #[test]
    fn arabic_question_mark_and_devanagari_danda_split_unspaced_text() {
        assert_eq!(sentences("ما هذا؟هذا قلم"), vec!["ما هذا؟", "هذا قلم"]);
        assert_eq!(sentences("यह क्या है।यह कलम है"), vec!["यह क्या है।", "यह कलम है"]);
    }

    #[test]
    fn decimals_and_abbreviations_do_not_split() {
        assert_eq!(sentences("Pi is 3.14 today. Next."), vec!["Pi is 3.14 today.", "Next."]);
        assert_eq!(sentences("Use a tool, e.g. a ruler. Then measure."), vec!["Use a tool, e.g. a ruler.", "Then measure."]);
        assert_eq!(sentences("Ask Dr. Lee about it. Then go."), vec!["Ask Dr. Lee about it.", "Then go."]);
        assert_eq!(sentences("Das gilt z.B. hier. Fertig."), vec!["Das gilt z.B. hier.", "Fertig."]);
    }

    #[test]
    fn quotes_stay_with_their_sentence_and_stop_runs_are_one_stop() {
        assert_eq!(sentences("He said \"stop.\" Then left."), vec!["He said \"stop.\"", "Then left."]);
        assert_eq!(sentences("Really?! Fine... Next."), vec!["Really?!", "Fine...", "Next."]);
        assert_eq!(sentences("「終わり。」次へ。"), vec!["「終わり。」", "次へ。"]);
    }

    #[test]
    fn spans_rejoin_to_the_text_and_line_breaks_end_a_sentence() {
        let text = "One line\nTwo. Three!\n\nFour";
        assert_eq!(sentence_spans(text).concat(), text);
        assert_eq!(sentences(text), vec!["One line", "Two.", "Three!", "Four"]);
    }

    #[test]
    fn first_and_taken_sentences_follow_the_same_boundaries() {
        assert_eq!(first_sentence("光合成は大切です。次の文です。"), "光合成は大切です。");
        assert_eq!(first_sentence("Hi. There you are."), "Hi. There you are.");
        assert_eq!(take_sentences("一つ目です。二つ目です。三つ目です。四つ目です。", 3), "一つ目です。二つ目です。三つ目です。");
        assert_eq!(take_sentences("Only one", 3), "Only one");
    }

    #[test]
    fn clipping_counts_characters_and_cuts_on_boundaries() {
        assert_eq!(clip("  日本語 の\n文章  ", 5), "日本語 の");
        assert_eq!(truncate_utf8("日本語", 4), "日");
        assert_eq!(truncate_utf8("abc", 10), "abc");
        assert_eq!(collapse_whitespace(" a \t b\n"), "a b");
        assert_eq!(reading_len("abcd"), 4);
        assert_eq!(reading_len("日本語"), 6);
        assert_eq!(reading_len("نبات"), 4);
    }

    #[test]
    fn content_tokens_and_containment_cover_spaced_and_cjk_text() {
        let a = content_tokens("Waves, AI, and to Diffraction! 12");
        assert!(a.contains("waves"));
        assert!(a.contains("and"));
        assert!(a.contains("diffraction"));
        assert!(!a.contains("ai") && !a.contains("to") && !a.contains("12"));

        let ja = content_tokens("光合成は植物の働き");
        assert!(ja.contains("光合"));
        assert!(ja.contains("合成"));
        assert!(ja.contains("植物"));
        assert!(!ja.contains("光合成は植物の働き"));

        let b = content_tokens("Diffraction of waves through slits");
        assert!((containment(&a, &b) - (2.0 / 3.0)).abs() < 1e-9);
        assert_eq!(containment(&HashSet::new(), &a), 0.0);

        let long = format!("{}tailword", "a ".repeat(10_005));
        assert!(!content_tokens(&long).contains("tailword"), "must stop at 20,000 chars");
    }
}
