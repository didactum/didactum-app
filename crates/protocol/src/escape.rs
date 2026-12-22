//! The one HTML and script-JSON escaping every page the app writes goes through.

/// Escapes text for element content and quoted attribute values.
pub fn escape_html(input: &str) -> String {
    input
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

/// Keeps JSON text from closing its `<script>` element or breaking the JS literal.
pub fn escape_script_json(raw_json: &str) -> String {
    raw_json
        .replace('<', "\\u003c")
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029")
}

/// Escapes quotes inside a double-quoted HTML attribute value.
pub fn escape_attr_quotes(value: &str) -> String {
    value.replace('"', "&quot;")
}

/// Escapes `&`, `<`, `>`, and `"` for attribute text while preserving single quotes (e.g. CSP `'none'`).
pub fn escape_attr_text(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// Keeps inline `<script>` source from closing its `<script>` element or entering
/// the HTML parser's script data escaped / double-escaped state.
pub fn escape_script_end_tags(js: &str) -> String {
    escape_end_tag_ci(js, "</script", "<\\/script").replace("<!--", "<\\u0021--")
}

/// Keeps inline `<style>` source from closing its `<style>` element.
pub fn escape_style_end_tags(css: &str) -> String {
    escape_end_tag_ci(css, "</style", "<\\/style")
}

fn escape_end_tag_ci(input: &str, needle_lower: &str, replacement: &str) -> String {
    let lower = input.to_ascii_lowercase();
    let mut out = String::with_capacity(input.len());
    let mut last = 0usize;
    for (idx, _) in lower.match_indices(needle_lower) {
        out.push_str(&input[last..idx]);
        out.push_str(replacement);
        last = idx + needle_lower.len();
    }
    out.push_str(&input[last..]);
    out
}
