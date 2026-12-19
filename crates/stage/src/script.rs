//! Line helpers every form shares, so no form writes its own tokenizer.
use crate::ir::AnchorSpan;
use std::collections::BTreeMap;

/// Split a line into tokens. Handles `"quoted phrases"` and `key:"quoted values"` (returned as
/// `key:value` without quotes).
pub fn words(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = line.trim_start();
    while !rest.is_empty() {
        if let Some(quoted) = rest.strip_prefix('"') {
            let (val, after) = take_quoted(quoted);
            out.push(val);
            rest = after.trim_start();
        } else if let Some(tok_end) = find_key_quote(rest) {
            let key = &rest[..tok_end];
            let (val, after) = take_quoted(&rest[tok_end + 1..]);
            let mut combined = String::with_capacity(key.len() + val.len());
            combined.push_str(key);
            combined.push_str(&val);
            out.push(combined);
            rest = after.trim_start();
        } else {
            let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
            out.push(rest[..end].to_string());
            rest = rest[end..].trim_start();
        }
    }
    out
}

/// Returns the byte index of `"` in `key:"..."` when `key:` precedes the quote with no whitespace.
fn find_key_quote(s: &str) -> Option<usize> {
    let ws = s.find(char::is_whitespace).unwrap_or(s.len());
    let prefix = &s[..ws];
    let colon = prefix.find(':')?;
    if prefix.as_bytes().get(colon + 1) == Some(&b'"') {
        Some(colon + 1)
    } else {
        None
    }
}

fn take_quoted(after_open: &str) -> (String, &str) {
    let mut out = String::new();
    let mut chars = after_open.char_indices();
    while let Some((i, ch)) = chars.next() {
        if ch == '\\' {
            if let Some((_, next)) = chars.next() {
                if next == '"' || next == '\\' {
                    out.push(next);
                } else {
                    out.push('\\');
                    out.push(next);
                }
            } else {
                out.push('\\');
            }
        } else if ch == '"' {
            return (out, &after_open[i + 1..]);
        } else {
            out.push(ch);
        }
    }
    (out, "")
}

/// `key:value` among the tokens.
pub fn option<'a>(words: &'a [String], key: &str) -> Option<&'a str> {
    words.iter().find_map(|w| w.strip_prefix(key)?.strip_prefix(':'))
}

/// Valid anchor identifier (`[A-Za-z_][A-Za-z0-9_-]*`).
pub fn is_anchor_id(id: &str) -> bool {
    let mut bytes = id.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == b'_')
        && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// Extract `[phrase]{id}` hooks from narration text, returning the stripped text and the map of
/// anchor id -> `AnchorSpan` (char offsets in the stripped text). Unpaired brackets stay literal.
pub fn extract_anchors(raw: &str) -> (String, BTreeMap<String, AnchorSpan>) {
    let mut clean = String::with_capacity(raw.len());
    let mut anchors = BTreeMap::new();
    let mut char_pos = 0usize;
    let mut rest = raw;

    while let Some(open) = rest.find('[') {
        let before = &rest[..open];
        clean.push_str(before);
        char_pos += before.chars().count();

        let after_open = &rest[open + 1..];
        let matched = after_open.find("]{").and_then(|close_br| {
            let phrase = &after_open[..close_br];
            if phrase.is_empty() || phrase.contains('[') {
                return None;
            }
            let after_brace = &after_open[close_br + 2..];
            let close_brace = after_brace.find('}')?;
            let id = &after_brace[..close_brace];
            is_anchor_id(id).then_some((phrase, id, close_br + 2 + close_brace + 1))
        });

        if let Some((phrase, id, consumed)) = matched {
            let start = char_pos;
            let len = phrase.chars().count();
            clean.push_str(phrase);
            char_pos += len;
            anchors
                .entry(id.to_string())
                .or_insert_with(|| AnchorSpan {
                    word: phrase.to_string(),
                    start,
                    end: start + len,
                });
            rest = &after_open[consumed..];
        } else {
            clean.push('[');
            char_pos += 1;
            rest = after_open;
        }
    }

    clean.push_str(rest);
    (clean, anchors)
}

/// Strip a trailing unquoted `@anchor` timing cue from a line (e.g. `sound fall @z`, `mark a @z`).
/// Leaves quoted strings (like emails) and bare numeric/beat timings untouched.
pub fn split_cue_anchor(line: &str) -> (&str, Option<String>) {
    let trimmed = line.trim_end();
    let Some(ws_idx) = trimmed.rfind(char::is_whitespace) else {
        return (trimmed, None);
    };
    let tail = &trimmed[ws_idx + trimmed[ws_idx..].chars().next().map_or(1, char::len_utf8)..];
    let Some(id) = tail.strip_prefix('@') else {
        return (trimmed, None);
    };
    if !is_anchor_id(id) {
        return (trimmed, None);
    }
    // Ensure the token is not inside an unclosed double quote.
    let head = trimmed[..ws_idx].trim_end();
    let quote_count = head
        .bytes()
        .enumerate()
        .filter(|(i, b)| *b == b'"' && (*i == 0 || head.as_bytes()[i - 1] != b'\\'))
        .count();
    if quote_count % 2 == 1 {
        return (trimmed, None);
    }
    (head, Some(id.to_string()))
}

/// True when a token or verb specifies raw millisecond/Hz/duration/amplitude vibration parameters
/// instead of semantic `feel:heavy|sticky|snap|detent`.
pub fn is_raw_vibration_spec(tokens: &[String]) -> bool {
    const RAW_VERBS: &[&str] = &["vibrate", "vibration", "buzz", "rumble", "motor", "haptic"];
    const RAW_KEYS: &[&str] = &[
        "hz:",
        "khz:",
        "freq:",
        "frequency:",
        "dur:",
        "duration:",
        "ms:",
        "amp:",
        "amplitude:",
        "intensity:",
        "power:",
        "pwm:",
        "waveform:",
    ];
    if let Some(first) = tokens.first() {
        if RAW_VERBS.contains(&first.to_ascii_lowercase().as_str()) {
            return true;
        }
    }
    tokens.iter().any(|tok| {
        let lower = tok.to_ascii_lowercase();
        if RAW_KEYS.iter().any(|k| lower.starts_with(k)) {
            return true;
        }
        if let Some(num) = lower.strip_suffix("ms") {
            return !num.is_empty() && num.chars().all(|c| c.is_ascii_digit() || c == '.');
        }
        if let Some(num) = lower.strip_suffix("khz").or_else(|| lower.strip_suffix("hz")) {
            return !num.is_empty() && num.chars().all(|c| c.is_ascii_digit() || c == '.');
        }
        false
    })
}

pub const RAW_VIBRATION_ERROR: &str =
    "Raw vibration specs (ms/Hz/duration/frequency) are rejected; use semantic feel:heavy, feel:sticky, feel:snap, or feel:detent.";
