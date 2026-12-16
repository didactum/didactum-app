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
