//! The diff a person sees before and after an agent is connected, with every secret in their
//! file hidden.
//!
//! Both texts are masked whole and then compared, so a secret is hidden wherever it stands: on
//! a line of its own, beside our settings in compact JSON, or in a comment. Two passes agree on
//! what is secret: the parsed file gives up every value under a secret name, at any depth, and
//! each word of the text is judged by its own name and shape.

use std::collections::HashSet;

use serde_json::Value;

use super::{formats, Format, Provider};

const HIDDEN: &str = "••••";

fn secret_name(name: &str) -> bool {
    let name = name.trim_matches(|c: char| c.is_whitespace() || "\"':=".contains(c)).to_ascii_lowercase();
    ["key", "token", "secret", "password", "passwd", "passphrase", "authorization", "credential", "cookie"]
        .iter()
        .any(|word| name.contains(word))
        || name.ends_with("_pat")
        || name.ends_with("_auth")
}

/// `max_tokens: 4096` counts tokens; it is not one.
fn is_count(name: &str, value: &str) -> bool {
    matches!(value, "true" | "false" | "null")
        || (name.trim_end_matches(['"', '\'']).to_ascii_lowercase().ends_with("tokens") && value.parse::<f64>().is_ok())
}

/// A key or token by its shape alone.
fn looks_secret(value: &str) -> bool {
    let known = ["sk-", "sk_", "pk_", "xoxb-", "xoxp-", "glpat-", "hf_", "AKIA", "eyJ"];
    if known.iter().any(|mark| value.starts_with(mark)) {
        return true;
    }
    let has = |test: fn(&char) -> bool| value.chars().any(|c| test(&c));
    if value.len() < 20 || !has(char::is_ascii_digit) || !has(char::is_ascii_alphabetic) {
        return false;
    }
    if value.contains('/') {
        // Base64 has no `-`, `_` or `.`; paths and model names nearly always do.
        return value.chars().all(|c| c.is_ascii_alphanumeric() || "/+=".contains(c))
            && has(char::is_ascii_uppercase)
            && has(char::is_ascii_lowercase);
    }
    value.chars().all(|c| c.is_ascii_alphanumeric() || "_-.=+".contains(c))
}

/// An address with a password, a token in its query, or a key in its path.
fn url_with_secret(value: &str) -> bool {
    let Some((_, rest)) = value.split_once("://") else {
        return false;
    };
    let (place, query) = rest.split_once(['?', '#']).unwrap_or((rest, ""));
    let mut steps = place.split('/');
    steps.next().is_some_and(|host| host.contains('@'))
        || steps.any(looks_secret)
        || query.split('&').any(|pair| {
            let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
            looks_secret(value) || looks_secret(name) || (secret_name(name) && !value.is_empty())
        })
}

struct Mask<'a> {
    /// The exact values we write, which the preview must show.
    ours: &'a [String],
    /// Every value under a secret name in the parsed file.
    known: HashSet<String>,
}

impl Mask<'_> {
    fn collect(&mut self, value: &Value, name: Option<&str>) {
        match value {
            Value::Object(map) => {
                for (key, child) in map {
                    self.collect(child, name.or_else(|| secret_name(key).then_some(key.as_str())));
                }
            }
            Value::Array(items) => items.iter().for_each(|item| self.collect(item, name)),
            Value::String(text) if name.is_some() => {
                self.known.extend(text.lines().map(|line| line.trim().to_string()).filter(|line| !line.is_empty()));
            }
            Value::Number(n) if name.is_some_and(|name| !is_count(name, &n.to_string())) => {
                self.known.insert(n.to_string());
            }
            _ => {}
        }
    }

    fn is_ours(&self, value: &str) -> bool {
        self.ours.iter().any(|own| own == value)
    }

    fn hides(&self, word: &str) -> bool {
        !self.is_ours(word) && (self.known.contains(word) || looks_secret(word) || url_with_secret(word))
    }

    /// Free text, such as an argument or a header value, word by word.
    fn words(&self, text: &str) -> String {
        let mut out = String::with_capacity(text.len());
        let mut secret_next = false;
        for piece in text.split_inclusive(char::is_whitespace) {
            let word = piece.trim_end();
            let gap = &piece[word.len()..];
            if word.is_empty() {
                out.push_str(piece);
                continue;
            }
            match word.split_once('=') {
                _ if secret_next || self.hides(word) => out.push_str(HIDDEN),
                Some((name, value)) if !value.is_empty() && (secret_name(name) || self.hides(value)) => {
                    out.push_str(&format!("{name}={HIDDEN}"));
                }
                _ => out.push_str(word),
            }
            out.push_str(gap);
            secret_next = announces(word);
        }
        out
    }

    fn value(&self, text: &str, secret: bool) -> String {
        if self.is_ours(text) || text.is_empty() {
            text.to_string()
        } else if secret || self.known.contains(text) {
            HIDDEN.to_string()
        } else {
            self.words(text)
        }
    }

    fn line(&self, line: &str) -> String {
        let trimmed = line.trim();
        if self.known.contains(trimmed) && !self.is_ours(trimmed) {
            // A line of a block of text.
            return line.replace(trimmed, HIDDEN);
        }
        let mut out = String::with_capacity(line.len());
        // The name the next value belongs to, and whether a flag before it announced a secret.
        let mut name: Option<String> = None;
        let mut flagged = false;
        let mut depth = 0usize;
        let mut rest = line;
        while let Some(first) = rest.chars().next() {
            let (raw, body, quote) = if first == '"' || first == '\'' {
                let end = closing_quote(rest, first);
                let body = rest[1..end].to_string();
                let close = usize::from(end < rest.len());
                (&rest[..end + close], body, Some(first))
            } else if "{}[],:=".contains(first) || first.is_whitespace() || is_mark(rest) {
                match first {
                    '{' | '[' => depth += 1,
                    '}' | ']' => depth = depth.saturating_sub(1),
                    _ => {}
                }
                if "{},".contains(first) {
                    name = None;
                }
                let width = if rest.starts_with("//") { 2 } else { first.len_utf8() };
                out.push_str(&rest[..width]);
                rest = &rest[width..];
                continue;
            } else {
                let end = bare_end(rest, name.as_deref(), depth);
                (&rest[..end], rest[..end].to_string(), None)
            };
            rest = &rest[raw.len()..];
            let text = match quote {
                Some('"') => serde_json::from_str::<String>(raw).unwrap_or_else(|_| body.clone()),
                _ => body.clone(),
            };
            let is_name = name.is_none() && rest.trim_start().starts_with([':', '=']);
            let secret = flagged || name.as_deref().is_some_and(|n| secret_name(n) && !(quote.is_none() && is_count(n, &text)));
            let shown = if is_name && !self.hides(&text) { body.clone() } else { self.value(&text, secret) };
            // Unchanged text keeps the escapes it was written with.
            let shown = if shown == text { body } else { shown };
            match quote {
                Some(q) => out.push_str(&format!("{q}{shown}{q}")),
                None => out.push_str(&shown),
            }
            flagged = !is_name && announces(&text);
            name = is_name.then_some(text);
        }
        out
    }

    fn text(&self, text: &str) -> String {
        text.split_inclusive('\n')
            .map(|line| {
                let body = line.trim_end_matches(['\n', '\r']);
                format!("{}\n", self.line(body))
            })
            .collect()
    }
}

/// Whether the word after this one is a secret: `Bearer abc`, `--api-key abc`.
fn announces(word: &str) -> bool {
    ["bearer", "basic"].contains(&word.to_ascii_lowercase().as_str())
        || (word.starts_with('-') && !word.contains('=') && secret_name(word))
}

/// A comment mark or a list dash, after which the line is read as if it began there.
fn is_mark(rest: &str) -> bool {
    rest.starts_with("//") || rest.starts_with('#') || rest.starts_with("- ")
}

/// Where the text quoted by `quote` ends: its closing quote, or the end of the line.
fn closing_quote(rest: &str, quote: char) -> usize {
    let mut escaped = false;
    for (at, c) in rest.char_indices().skip(1) {
        match c {
            _ if escaped => escaped = false,
            '\\' if quote == '"' => escaped = true,
            _ if c == quote => return at,
            _ => {}
        }
    }
    rest.len()
}

/// Where an unquoted word at the start of `rest` ends. A secret one outside brackets runs to the
/// end of the line, since nothing says which part of it is the comment.
fn bare_end(rest: &str, name: Option<&str>, depth: usize) -> usize {
    let first = rest.split_whitespace().next().unwrap_or_default().trim_end_matches(',');
    if depth == 0 && name.is_some_and(|name| secret_name(name) && !is_count(name, first)) {
        return rest.trim_end().trim_end_matches(',').len();
    }
    let mut chars = rest.char_indices().peekable();
    while let Some((at, c)) = chars.next() {
        let next = chars.peek().map(|(_, c)| *c);
        let ends = c.is_whitespace()
            || (depth > 0 && ",}]".contains(c))
            || (c == ',' && next.is_none_or(char::is_whitespace))
            || (name.is_none() && (c == '=' || (c == ':' && next.is_none_or(|n| n.is_whitespace() || "\"'".contains(n)))));
        if ends && at > 0 {
            return at;
        }
    }
    rest.len()
}

/// The masked unified diff from `old` to `new`; empty when nothing changed.
pub fn unified_diff(format: Format, old: &str, new: &str, provider: &Provider) -> String {
    if old == new {
        return String::new();
    }
    let root = provider.base_url.trim_end_matches('/');
    let model = provider.model_id.as_str();
    let ours = [
        root.to_string(),
        format!("{root}/v1"),
        format!("{root}/mcp"),
        model.to_string(),
        format!("openai/{model}"),
        "local".into(),
    ];
    let mut mask = Mask { ours: &ours, known: HashSet::new() };
    for text in [old, new] {
        if let Ok(doc) = formats::parse(format, text) {
            mask.collect(&doc, None);
        }
    }
    let (old, new) = (mask.text(old), mask.text(new));
    let diff = similar::TextDiff::from_lines(&old, &new);
    let mut out = String::new();
    for hunk in diff.unified_diff().context_radius(2).iter_hunks() {
        out.push_str(&format!("{}\n", hunk.header()));
        for change in hunk.iter_changes() {
            let sign = match change.tag() {
                similar::ChangeTag::Insert => '+',
                similar::ChangeTag::Delete => '-',
                similar::ChangeTag::Equal => ' ',
            };
            out.push_str(&format!("{sign}{}\n", change.value().trim_end_matches('\n')));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const MODEL: &str = "mlx-community/Qwen3.5-9B-4bit";

    fn diff(format: Format, old: &str, new: &str) -> String {
        let provider = Provider {
            engine_url: None,
            base_url: "http://127.0.0.1:18420".into(),
            model_id: MODEL.into(),
            context_tokens: 131_072,
            vision: false,
        };
        unified_diff(format, old, new, &provider)
    }

    /// Every secret is absent, and every value of ours is there.
    fn check(format: Format, text: &str, secrets: &[&str], shown: &[&str]) {
        let out = diff(format, "", text);
        for secret in secrets {
            assert!(!out.contains(secret), "{secret} leaked: {out}");
        }
        for value in shown {
            assert!(out.contains(value), "{value} is hidden: {out}");
        }
    }

    #[test]
    fn secrets_beside_our_values_on_one_line_are_hidden() {
        check(
            Format::Jsonc,
            r#"{"env":{"ANTHROPIC_BASE_URL":"http://127.0.0.1:18420","ANTHROPIC_MODEL":"mlx-community/Qwen3.5-9B-4bit","GITHUB_PAT":"hunter2","DB_PASSWORD":"a \"b\", c","tokens":["one-a","two-b"],"max_tokens":4096,"theme":"dark"}}"#,
            &["hunter2", "a \\\"b", "one-a", "two-b"],
            &["\"http://127.0.0.1:18420\"", MODEL, "\"max_tokens\":4096", "\"dark\"", "\"GITHUB_PAT\":\"••••\""],
        );
    }

    #[test]
    fn secrets_are_known_by_name_shape_and_what_comes_before_them() {
        // Built here, so the file holds nothing that reads as a real credential.
        let github = format!("{}{}", concat!("gh", "p_"), "0123456789abcdefghijABCDEFGHIJ012345");
        let base64 = "wJalrXUtn1EMI/K7MDENG/bPxRfiCYzzzzzzzzzz";
        check(
            Format::Jsonc,
            &format!(
                "{{\n  // \"apiKey\": \"old-one\"\n  \"a\": \"{github}\",\n  \"b\": \"{base64}\",\n  \"header\": \"Bearer abc/def+1==\",\n  \
                 \"args\": [\"--api-key\", \"plain\", \"--token=other\", \"X_TOKEN=third\", \"/usr/local/bin/node\"],\n  \
                 \"url\": \"https://hooks.example.test/s/T0123456789abcdefghij\",\n  \"db\": \"postgres://me:pw@db.example.test/x\"\n}}\n"
            ),
            &["old-one", &github, base64, "abc/def", "\"plain\"", "other", "third", "T0123456789", "me:pw"],
            &["Bearer ••••", "/usr/local/bin/node", "--token=••••"],
        );
        check(
            Format::Yaml,
            "github_pat: hunter2 # mine\nmodel: openai/mlx-community/Qwen3.5-9B-4bit\nsecrets:\n  first: aaa\n  second: |\n    bbb\n    ccc\nauto-commits: false\n",
            &["hunter2", "aaa", "bbb", "ccc"],
            &["openai/mlx-community/Qwen3.5-9B-4bit", "auto-commits: false"],
        );
        check(
            Format::Toml,
            "model = \"gpt\"  # default\napi_key = 'hunter2'\nhttp_headers = { Authorization = \"Token xyz\", Accept = \"json\" }\n[credentials]\npin = 1234\n",
            &["hunter2", "xyz", "1234"],
            &["model = \"gpt\"  # default", "Accept = \"json\""],
        );
    }

    #[test]
    fn plain_numbers_and_switches_stay_readable() {
        check(
            Format::Jsonc,
            "{\n  \"max_tokens\": 4096,\n  \"cookies\": true,\n  \"password\": 1234,\n  \"n\": 1\n}\n",
            &["1234"],
            &["\"max_tokens\": 4096,", "\"cookies\": true,", "\"password\": ••••,"],
        );
    }

    #[test]
    fn a_line_that_only_gained_a_comma_still_reads_as_changed() {
        let out = diff(Format::Jsonc, "{\n  \"key\": \"aaaa\"\n}\n", "{\n  \"key\": \"aaaa\",\n  \"n\": 1\n}\n");
        assert!(out.contains("-  \"key\": \"••••\"\n+  \"key\": \"••••\",\n"), "{out}");
    }
}
