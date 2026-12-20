//! Unconditional recursive spoiler stripping for `read` and pre-reveal redaction helpers.
//!
//! Delegates JSON spoiler stripping to the single canonical boundary in `db::spoilers`,
//! ensuring flashcard backs, quiz answers/indices, solution fields, unrevealed `why` keys,
//! and misconception corrections never leak through any `read` view or resource.

pub use db::spoilers::{
    is_spoiler_key, is_unrevealed_spoiler_key, strip_spoilers_value, SPOILER_KEYS,
    UNREVEALED_SPOILER_KEYS,
};
use serde_json::Value;

/// Recursively removes every spoiler field from an arbitrary JSON payload in place.
/// Also removes `snippet` from flashcard search hits so card backs cannot bleed via FTS snippets.
pub fn strip_spoilers(value: &mut Value) {
    strip_spoilers_value(value);
}

/// Returns a spoiler-stripped clone of `value`.
pub fn stripped(mut value: Value) -> Value {
    strip_spoilers_value(&mut value);
    value
}

/// Sanitizes an audit/error finding message so it never leaks a hidden `lie why:` rationale.
pub fn redact_hidden_why_text(text: &str, hidden_whys: &[&str]) -> String {
    let mut out = text.to_string();
    for why in hidden_whys {
        let trimmed = why.trim();
        if trimmed.len() >= 3 && out.contains(trimmed) {
            out = out.replace(trimmed, "[redacted]");
        }
    }
    out
}
