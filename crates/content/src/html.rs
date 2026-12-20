use protocol::escape::escape_html;
use protocol::markup::bootstrap_script_tag;
pub use protocol::markup::{inject_html_bytes, HtmlTagInjector, HELD_MOST};
use protocol::{brand, IframeBootstrap};

/// Strips characters not allowed in versioned runtime asset URLs.
pub fn sanitize_runtime_version(runtime_version: &str) -> String {
    runtime_version
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
        .collect()
}

/// Tags injected at the top of every explainer page: the bootstrap object, then the kit
/// stylesheet, the runtime and the study kit, all from the loopback content origin.
pub fn build_bootstrap_tags(
    bootstrap: &IframeBootstrap,
    runtime_version: &str,
    content_origin: &str,
) -> String {
    let boot = bootstrap_script_tag(bootstrap, None);
    let safe_ver = sanitize_runtime_version(runtime_version);
    let origin = escape_html(content_origin);
    let base = format!("{origin}{}", brand::RUNTIME_PATH_PREFIX);
    format!(
        "{boot}\
         <link rel=\"stylesheet\" href=\"{base}/kit.{safe_ver}.css\">\
         <script src=\"{base}/runtime.{safe_ver}.js\"></script>\
         <script src=\"{base}/kit.{safe_ver}.js\"></script>",
    )
}

pub fn should_inject_html(content_type: &str, accept_header: Option<&str>) -> bool {
    let ct = content_type.trim_start();
    let is_html_ct = ct.len() >= 9
        && ct[..9].eq_ignore_ascii_case("text/html")
        && ct
            .as_bytes()
            .get(9)
            .is_none_or(|b| matches!(b, b';' | b' ' | b'\t'));
    if !is_html_ct {
        return false;
    }
    let Some(accept) = accept_header else {
        return false;
    };
    accept.to_ascii_lowercase().contains("text/html")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encode_utf16_le_with_bom(s: &str) -> Vec<u8> {
        let mut out = vec![0xFF, 0xFE];
        for u in s.encode_utf16() {
            out.extend_from_slice(&u.to_le_bytes());
        }
        out
    }

    fn encode_utf16_be_with_bom(s: &str) -> Vec<u8> {
        let mut out = vec![0xFE, 0xFF];
        for u in s.encode_utf16() {
            out.extend_from_slice(&u.to_be_bytes());
        }
        out
    }

    fn run_chunked(bytes: &[u8], tags: &str, chunk_size: usize) -> String {
        let mut inj = HtmlTagInjector::new(tags);
        let mut out = Vec::new();
        for chunk in bytes.chunks(chunk_size) {
            inj.push(chunk, &mut out);
        }
        inj.finish(&mut out);
        String::from_utf8(out).expect("valid utf-8 output")
    }

    #[test]
    fn bootstrap_tags_cannot_be_broken_out_of() {
        let bootstrap = IframeBootstrap {
            protocol: 2,
            app_origins: vec!["tauri://localhost".to_string()],
            explainer_id: "e1</script><script>alert(1)".to_string(),
            slug: "s".to_string(),
            version: 7,
            theme: "dark".to_string(),
            skin: "classic".to_string(),
            state: serde_json::json!({ "note": "</SCRIPT>\u{2028}\u{2029}<!--" }),
            store: serde_json::json!({}),
            locale: None,
            dir: None,
        };
        let tags = build_bootstrap_tags(&bootstrap, "ab\"><x", "http://127.0.0.1:5");
        // Exactly our three script elements: nothing in the payload opened or closed one.
        let lower = tags.to_ascii_lowercase();
        assert_eq!(lower.matches("<script").count(), 3, "{tags}");
        assert_eq!(lower.matches("</script").count(), 3, "{tags}");
        let boot = tags.split("</script>").next().unwrap();
        assert!(boot.starts_with("<script>window.__DIDACTUM__={"));
        assert!(!boot["<script>".len()..].contains('<'));
        assert!(!boot.contains(['\u{2028}', '\u{2029}']));
        assert!(boot.contains("\"appOrigins\":[\"tauri://localhost\"]"));
        assert!(tags.ends_with(
            "<link rel=\"stylesheet\" href=\"http://127.0.0.1:5/__didactum/kit.abx.css\">\
             <script src=\"http://127.0.0.1:5/__didactum/runtime.abx.js\"></script>\
             <script src=\"http://127.0.0.1:5/__didactum/kit.abx.js\"></script>"
        ));
    }

    #[test]
    fn utf16_le_and_be_streaming_1_and_3_byte_chunks() {
        let html = "<!doctype html><!-- <head> fake --!><html lang=\"en\"><head data-x=\">\"><title>Hi 😀</title></head><body>ok</body></html>";
        let tags = "<script>T</script>";
        let expected = "<!doctype html><!-- <head> fake --!><html lang=\"en\"><head data-x=\">\"><script>T</script><title>Hi 😀</title></head><body>ok</body></html>";

        let le = encode_utf16_le_with_bom(html);
        let be = encode_utf16_be_with_bom(html);

        for chunk_sz in [1, 3] {
            assert_eq!(run_chunked(&le, tags, chunk_sz), expected);
            assert_eq!(run_chunked(&be, tags, chunk_sz), expected);
        }

        // UTF-8 BOM stripped too
        let mut utf8_bom = vec![0xEF, 0xBB, 0xBF];
        utf8_bom.extend_from_slice(html.as_bytes());
        assert_eq!(run_chunked(&utf8_bom, tags, 1), expected);
        assert_eq!(run_chunked(&utf8_bom, tags, 3), expected);
    }

    #[test]
    fn injects_before_first_non_head_element_and_skips_closing_tags() {
        let tags = "<script>T</script>";
        let input = b"</html><div class=\"a>b\">hello</div>";
        assert_eq!(
            String::from_utf8(inject_html_bytes(input, tags)).unwrap(),
            "</html><script>T</script><div class=\"a>b\">hello</div>"
        );
    }

    #[test]
    fn eof_fallbacks_and_oversized_tag_cap() {
        let tags = "<script>T</script>";

        // Unclosed comment variations at EOF
        assert_eq!(
            run_chunked(b"<!-- open", tags, 1),
            "<!-- open--><script>T</script>"
        );
        assert_eq!(
            run_chunked(b"<!-- open -", tags, 1),
            "<!-- open --><script>T</script>"
        );
        assert_eq!(
            run_chunked(b"<!-- open --!", tags, 1),
            "<!-- open --!><script>T</script>"
        );
        assert_eq!(
            run_chunked(b"<!doctype html", tags, 3),
            "<!doctype html><script>T</script>"
        );

        // Unfinished start tag at EOF
        assert_eq!(
            run_chunked(b"<html><div id=\"x", tags, 1),
            "<html><script>T</script><div id=\"x"
        );

        // Oversized start tag >= HELD_MOST flushes tags before it
        let mut oversized = b"<div data-a=\"".to_vec();
        oversized.resize(HELD_MOST + 16, b'a');
        oversized.extend_from_slice(b"\">ok</div>");
        let res = run_chunked(&oversized, tags, 3);
        assert!(res.starts_with("<script>T</script><div data-a=\""));
        assert!(res.ends_with("\">ok</div>"));
    }

    #[test]
    fn should_inject_html_requires_html_in_both_ct_and_accept() {
        assert!(should_inject_html(
            "text/html; charset=utf-8",
            Some("text/html,application/xhtml+xml")
        ));
        assert!(should_inject_html(
            "TEXT/HTML",
            Some("application/json, text/html")
        ));
        assert!(!should_inject_html("text/html; charset=utf-8", Some("*/*")));
        assert!(!should_inject_html("text/html; charset=utf-8", None));
        assert!(!should_inject_html(
            "application/javascript; charset=utf-8",
            Some("text/html")
        ));
    }
}
