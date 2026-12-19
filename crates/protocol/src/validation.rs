use serde_json::Value;

use crate::constants::{limits, SANDBOX_FLAGS};

/// Validate URL-safe slug (`^[a-z0-9][a-z0-9-]{0,79}$`).
pub fn is_slug(s: &str) -> bool {
    if s.is_empty() || s.len() > limits::SLUG_MAX {
        return false;
    }
    let bytes = s.as_bytes();
    if !bytes[0].is_ascii_lowercase() && !bytes[0].is_ascii_digit() {
        return false;
    }
    if bytes[bytes.len() - 1] == b'-' {
        return false;
    }
    bytes
        .iter()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
}

/// Convert arbitrary text into a clean valid slug.
///
/// Latin letters with diacritics fold to their base letter (`Física` → `fisica`).
/// Characters with no ASCII form (Arabic, Han, Kana, Hangul, Devanagari,
/// Cyrillic, ...) cannot be spelled in a slug, so a deterministic FNV-1a
/// fingerprint of the whole input stands in for them: `الفيزياء` → `u-<8hex>`,
/// `量子 gate` → `gate-<8hex>`. Without it every such name collapsed onto the
/// same slug, and slug lookups silently merged unrelated subjects and topics.
pub fn slugify(input: &str) -> String {
    const SUFFIX_LEN: usize = 9; // "-" + 8 hex digits
    let mut out = String::new();
    let mut prev_dash = true;
    let mut dropped_letters = false;
    for ch in input.chars() {
        let folded = fold_latin(ch);
        if folded.is_empty() && ch.is_alphanumeric() {
            dropped_letters = true;
        }
        for lower in folded.chars().map(|c| c.to_ascii_lowercase()) {
            if lower.is_ascii_lowercase() || lower.is_ascii_digit() {
                if out.len() < limits::SLUG_MAX {
                    out.push(lower);
                }
                prev_dash = false;
            } else if !prev_dash && !out.is_empty() && out.len() < limits::SLUG_MAX {
                out.push('-');
                prev_dash = true;
            }
        }
    }
    if dropped_letters {
        out.truncate(limits::SLUG_MAX - SUFFIX_LEN);
    }
    while out.ends_with('-') {
        out.pop();
    }
    if dropped_letters {
        let hash = format!("{:08x}", fnv1a_32(input.trim().as_bytes()));
        if out.is_empty() {
            return format!("u-{hash}");
        }
        return format!("{out}-{hash}");
    }
    if out.is_empty() {
        "explainer".to_string()
    } else {
        out
    }
}

/// FNV-1a, 32-bit: tiny, stable across releases and platforms.
fn fnv1a_32(bytes: &[u8]) -> u32 {
    bytes.iter().fold(0x811c_9dc5_u32, |hash, b| {
        (hash ^ u32::from(*b)).wrapping_mul(0x0100_0193)
    })
}

/// ASCII spelling of a Latin letter with a diacritic; the char itself when it is
/// already ASCII; empty when there is no ASCII spelling.
fn fold_latin(ch: char) -> std::borrow::Cow<'static, str> {
    use std::borrow::Cow;
    if ch.is_ascii() {
        return Cow::Owned(ch.to_string());
    }
    let s = match ch {
        'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' | 'ā' | 'ă' | 'ą' | 'À' | 'Á' | 'Â' | 'Ã' | 'Ä' | 'Å' | 'Ā' | 'Ă' | 'Ą' => "a",
        'æ' | 'Æ' => "ae",
        'ç' | 'ć' | 'č' | 'Ç' | 'Ć' | 'Č' => "c",
        'ď' | 'đ' | 'Ď' | 'Đ' | 'ð' | 'Ð' => "d",
        'è' | 'é' | 'ê' | 'ë' | 'ē' | 'ė' | 'ę' | 'ě' | 'È' | 'É' | 'Ê' | 'Ë' | 'Ē' | 'Ė' | 'Ę' | 'Ě' => "e",
        'ğ' | 'Ğ' => "g",
        'ì' | 'í' | 'î' | 'ï' | 'ī' | 'į' | 'ı' | 'Ì' | 'Í' | 'Î' | 'Ï' | 'Ī' | 'Į' | 'İ' => "i",
        'ł' | 'ľ' | 'Ł' | 'Ľ' => "l",
        'ñ' | 'ń' | 'ň' | 'Ñ' | 'Ń' | 'Ň' => "n",
        'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ø' | 'ō' | 'ő' | 'Ò' | 'Ó' | 'Ô' | 'Õ' | 'Ö' | 'Ø' | 'Ō' | 'Ő' => "o",
        'œ' | 'Œ' => "oe",
        'ř' | 'Ř' => "r",
        'ś' | 'š' | 'ş' | 'Ś' | 'Š' | 'Ş' => "s",
        'ß' => "ss",
        'ť' | 'ţ' | 'Ť' | 'Ţ' => "t",
        'þ' | 'Þ' => "th",
        'ù' | 'ú' | 'û' | 'ü' | 'ū' | 'ů' | 'ű' | 'ų' | 'Ù' | 'Ú' | 'Û' | 'Ü' | 'Ū' | 'Ů' | 'Ű' | 'Ų' => "u",
        'ý' | 'ÿ' | 'Ý' | 'Ÿ' => "y",
        'ź' | 'ż' | 'ž' | 'Ź' | 'Ż' | 'Ž' => "z",
        _ => "",
    };
    Cow::Borrowed(s)
}

/// Validate a relative explainer asset path (blocks traversal, null bytes, leading slashes).
pub fn is_safe_path(p: &str) -> bool {
    if p.is_empty() || p.len() > 256 || p.starts_with('/') || p.ends_with('/') {
        return false;
    }
    if p.contains('\\') || p.contains('\0') {
        return false;
    }
    for seg in p.split('/') {
        if seg.is_empty() || seg == "." || seg == ".." {
            return false;
        }
        if seg.bytes().any(|b| b < 0x20 || b == 0x7f) {
            return false;
        }
    }
    true
}

/// Validate JSON nesting depth and total key count.
pub fn json_bounds_check(val: &Value) -> Result<(), String> {
    let mut keys = 0usize;
    fn walk(v: &Value, depth: usize, keys: &mut usize) -> Result<(), String> {
        if depth > limits::JSON_DEPTH {
            return Err("json exceeds maximum nesting depth".to_string());
        }
        match v {
            Value::Object(map) => {
                *keys += map.len();
                if *keys > limits::JSON_KEYS {
                    return Err("json exceeds maximum key count".to_string());
                }
                for child in map.values() {
                    walk(child, depth + 1, keys)?;
                }
            }
            Value::Array(arr) => {
                for child in arr {
                    walk(child, depth + 1, keys)?;
                }
            }
            _ => {}
        }
        Ok(())
    }
    walk(val, 0, &mut keys)
}

/// Strict offline CSP for sandboxed interactive explainers served on loopback `content_origin`.
///
/// NOTE: `sandbox` without `allow-same-origin` creates an opaque `null` document origin, so
/// `'self'` does NOT match `content_origin` — we explicitly allow `content_origin` instead,
/// while blocking all network egress (`connect-src 'none'`, `frame-src 'none'`).
pub fn page_csp(content_origin: &str, app_origins: &[String]) -> String {
    let ancestors = if app_origins.is_empty() {
        "'none'".to_string()
    } else {
        app_origins.join(" ")
    };
    format!(
        "default-src 'none'; \
         script-src {content_origin} 'unsafe-inline' 'wasm-unsafe-eval'; \
         style-src {content_origin} 'unsafe-inline'; \
         img-src {content_origin} data: blob:; \
         font-src {content_origin} data:; \
         media-src {content_origin} blob:; \
         connect-src 'none'; \
         frame-src 'none'; \
         form-action 'none'; \
         base-uri 'none'; \
         sandbox {SANDBOX_FLAGS}; \
         frame-ancestors {ancestors}"
    )
}

/// CSP for an exported page opened from disk: what the app enforces, with nothing to fetch from.
pub fn offline_csp() -> &'static str {
    "default-src 'none'; script-src 'unsafe-inline' 'wasm-unsafe-eval'; style-src 'unsafe-inline'; \
     img-src data: blob:; font-src data:; media-src data: blob:; connect-src 'none'; frame-src 'none'; \
     form-action 'none'; base-uri 'none'"
}

/// Fallback CSP for error / non-HTML responses on the content port.
pub fn fallback_sandbox_csp(app_origins: &[String]) -> String {
    let ancestors = if app_origins.is_empty() {
        "'none'".to_string()
    } else {
        app_origins.join(" ")
    };
    format!(
        "default-src 'none'; connect-src 'none'; frame-src 'none'; sandbox; frame-ancestors {ancestors}"
    )
}

/// True for characters in scripts written without word-boundary spaces (or with
/// attached clitics that break whole-word matching): Han, Hiragana, Katakana
/// (including halfwidth), Hangul, Arabic (including presentation forms), and Thai.
pub fn is_unspaced_script_char(ch: char) -> bool {
    matches!(
        ch as u32,
        0x0600..=0x06FF | 0x0750..=0x077F | 0x08A0..=0x08FF // Arabic
        | 0xFB50..=0xFDFF | 0xFE70..=0xFEFF                 // Arabic presentation forms
        | 0x0E00..=0x0E7F                                   // Thai
        | 0x1100..=0x11FF | 0x3130..=0x318F | 0xAC00..=0xD7AF // Hangul
        | 0x3040..=0x30FF | 0x31F0..=0x31FF | 0xFF66..=0xFF9F // Kana (Hiragana, Katakana, halfwidth)
        | 0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF // Han (BMP, Ext-A, Compat)
        | 0x20000..=0x2FA1F                                 // Han Ext-B+ & Compat Supplement
    )
}

/// True when `text` contains any character from an unspaced or clitic-prefixed
/// script that requires substring matching.
pub fn has_unspaced_script(text: &str) -> bool {
    text.chars().any(is_unspaced_script_char)
}

/// Splits a search query into raw tokens, preserving double-quoted spans (including
/// facet values like `sub:"quantum physics"` or `"O(n^2)"`) and dropping empty
/// quoted spans (`""`). Kept in lockstep with `tokenizeQuery` in `SearchPalette.tsx`.
pub fn tokenize_raw_query(q: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut in_quotes = false;

    for ch in q.chars() {
        match ch {
            '"' => {
                in_quotes = !in_quotes;
            }
            c if c.is_whitespace() && !in_quotes => {
                if !current.is_empty() {
                    tokens.push(std::mem::take(&mut current));
                }
            }
            c => current.push(c),
        }
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    tokens
}

/// Replaces control characters with spaces and collapses whitespace runs into single spaces.
pub fn collapse_whitespace(text: &str) -> String {
    let cleaned: String = text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    cleaned.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Collapses whitespace (and control characters), caps at `max_chars` Unicode scalar
/// values, and trims trailing whitespace.
pub fn clip_text(text: &str, max_chars: usize) -> String {
    let collapsed = collapse_whitespace(text);
    collapsed
        .chars()
        .take(max_chars)
        .collect::<String>()
        .trim_end()
        .to_string()
}

/// Punctuation and whitespace boundaries used to split category names and lesson
/// titles into normalized words while preserving combining marks.
pub fn is_text_separator(c: char) -> bool {
    c.is_whitespace()
        || (c.is_ascii() && !c.is_ascii_alphanumeric())
        || matches!(
            c,
            '、' | '。' | '，' | '．' | '・' | '：' | '；' | '？' | '！' | '（' | '）' | '「' | '」' | '『' | '』'
                | '【' | '】' | '《' | '》' | '“' | '”' | '‘' | '’' | '—' | '–' | '…' | '؟' | '،' | '•' | '·'
        )
}

/// Splits `raw` into lowercased words with apostrophes joined (`Newton's` -> `newtons`)
/// and ASCII/CJK/Arabic punctuation dropped.
pub fn normalized_words(raw: &str) -> Vec<String> {
    let lowered = raw.to_lowercase().replace(['\'', '’'], "");
    lowered
        .split(is_text_separator)
        .filter(|t| !t.is_empty())
        .map(str::to_string)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slug_and_path_validation() {
        assert!(is_slug("quantum-waves-101"));
        assert!(!is_slug("../escape"));
        assert!(!is_slug("-leading"));
        assert!(!is_slug("trailing-"));
        assert_eq!(slugify("Newton's 2nd Law!"), "newton-s-2nd-law");
        assert_eq!(slugify("!!!"), "explainer");

        assert!(is_safe_path("index.html"));
        assert!(is_safe_path("assets/diagram.svg"));
        assert!(!is_safe_path("/etc/passwd"));
        assert!(!is_safe_path("a/../b.html"));
        assert!(!is_safe_path("a\\b.html"));
    }

    #[test]
    fn non_latin_names_get_distinct_stable_slugs() {
        // Pairs that collapsed onto one slug before: same script, different words.
        let pairs = [
            ("الفيزياء", "الكيمياء"),      // Arabic: physics / chemistry
            ("物理学", "化学"),            // Chinese
            ("ぶつり", "かがく"),          // Japanese kana
            ("물리학", "화학"),            // Korean
            ("भौतिकी", "रसायन"),          // Hindi
            ("Физика", "Химия"),          // Russian
            ("量子 gate", "光 gate"),     // mixed: the ASCII part alone would collide
        ];
        for (a, b) in pairs {
            let (sa, sb) = (slugify(a), slugify(b));
            assert_ne!(sa, sb, "{a} and {b} must not share a slug");
            for s in [&sa, &sb] {
                assert!(is_slug(s), "{s} must be a valid slug");
            }
            assert_eq!(sa, slugify(a), "slugify must be deterministic");
        }
        assert!(slugify("الفيزياء").starts_with("u-"));
        assert_eq!(slugify("الفيزياء").len(), 10);
        assert!(slugify("量子 gate").starts_with("gate-"));
        // Latin with diacritics transliterates and never needs a fingerprint.
        assert_eq!(slugify("Física Cuántica"), "fisica-cuantica");
        assert_eq!(slugify("Größe"), "grosse");
        // Long mixed input still yields a valid, bounded slug.
        let long = format!("{} 量子", "a".repeat(120));
        assert!(is_slug(&slugify(&long)));
    }

    #[test]
    fn offline_csp_locks_egress_and_names_content_origin() {
        let csp = page_csp(
            "http://127.0.0.1:51234",
            &[
                "tauri://localhost".to_string(),
                "http://127.0.0.1:1420".to_string(),
            ],
        );
        assert!(csp.contains("connect-src 'none'"));
        assert!(csp.contains("frame-src 'none'"));
        assert!(csp.contains("script-src http://127.0.0.1:51234 'unsafe-inline'"));
        assert!(!csp.contains("allow-same-origin"));
        assert!(csp.contains("frame-ancestors tauri://localhost http://127.0.0.1:1420"));
    }
}
