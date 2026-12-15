use protocol::{brand, IframeBootstrap};

pub const HELD_MOST: usize = 64 * 1024;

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
    let raw_json = serde_json::to_string(bootstrap).expect("serialize bootstrap");
    // Keeps state text from closing the script element or breaking the JS literal.
    let safe_json = raw_json
        .replace('<', "\\u003c")
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029");
    let safe_ver = sanitize_runtime_version(runtime_version);
    let origin = content_origin
        .replace('&', "&amp;")
        .replace('"', "&quot;")
        .replace('<', "&lt;");
    let base = format!("{origin}{}", brand::RUNTIME_PATH_PREFIX);
    format!(
        "<script>window.{}={safe_json};</script>\
         <link rel=\"stylesheet\" href=\"{base}/kit.{safe_ver}.css\">\
         <script src=\"{base}/runtime.{safe_ver}.js\"></script>\
         <script src=\"{base}/kit.{safe_ver}.js\"></script>",
        brand::RUNTIME_BOOT_GLOBAL,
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

#[derive(Debug, Clone, PartialEq, Eq)]
enum BomState {
    Detecting(Vec<u8>),
    Utf8,
    Utf16 {
        little_endian: bool,
        pending_byte: Option<u8>,
        pending_high_surrogate: Option<u16>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HtmlState {
    Data,
    TagOpen,
    ClosingTag,
    MarkupDeclStart,
    CommentDash1,
    DoctypeOrDecl { quote: Option<u8> },
    Comment,
    CommentEndDash,
    CommentEnd,
    CommentEndBang,
    StartTagName,
    StartTagRest { quote: Option<u8> },
}

pub struct HtmlTagInjector {
    tags: Vec<u8>,
    bom: BomState,
    state: HtmlState,
    placed: bool,
    held: Vec<u8>,
    tag_name: Vec<u8>,
}

impl HtmlTagInjector {
    pub fn new(tags: impl Into<String>) -> Self {
        Self {
            tags: tags.into().into_bytes(),
            bom: BomState::Detecting(Vec::with_capacity(3)),
            state: HtmlState::Data,
            placed: false,
            held: Vec::new(),
            tag_name: Vec::new(),
        }
    }

    pub fn push(&mut self, chunk: &[u8], out: &mut Vec<u8>) {
        if chunk.is_empty() {
            return;
        }
        let mut idx = 0usize;
        if let BomState::Detecting(ref mut buf) = self.bom {
            while idx < chunk.len() {
                buf.push(chunk[idx]);
                idx += 1;
                if buf.len() >= 2 && buf[0] == 0xFF && buf[1] == 0xFE {
                    let leftover = buf.split_off(2);
                    self.bom = BomState::Utf16 {
                        little_endian: true,
                        pending_byte: None,
                        pending_high_surrogate: None,
                    };
                    self.feed_utf16(&leftover, out);
                    break;
                }
                if buf.len() >= 2 && buf[0] == 0xFE && buf[1] == 0xFF {
                    let leftover = buf.split_off(2);
                    self.bom = BomState::Utf16 {
                        little_endian: false,
                        pending_byte: None,
                        pending_high_surrogate: None,
                    };
                    self.feed_utf16(&leftover, out);
                    break;
                }
                if buf.len() >= 3 && buf[0] == 0xEF && buf[1] == 0xBB && buf[2] == 0xBF {
                    let leftover = buf.split_off(3);
                    self.bom = BomState::Utf8;
                    self.feed_utf8_bytes(&leftover, out);
                    break;
                }
                let decided_utf8 = (buf.len() == 1 && !matches!(buf[0], 0xFF | 0xFE | 0xEF))
                    || (buf.len() == 2 && buf[0] == 0xEF && buf[1] != 0xBB)
                    || buf.len() >= 3;
                if decided_utf8 {
                    let initial = std::mem::take(buf);
                    self.bom = BomState::Utf8;
                    self.feed_utf8_bytes(&initial, out);
                    break;
                }
            }
        }

        let rest = &chunk[idx..];
        if rest.is_empty() {
            return;
        }
        match self.bom {
            BomState::Detecting(_) => {}
            BomState::Utf8 => self.feed_utf8_bytes(rest, out),
            BomState::Utf16 { .. } => self.feed_utf16(rest, out),
        }
    }

    pub fn finish(mut self, out: &mut Vec<u8>) {
        let pending_bom = match std::mem::replace(&mut self.bom, BomState::Utf8) {
            BomState::Detecting(buf) => Some(buf),
            BomState::Utf16 {
                pending_byte,
                pending_high_surrogate,
                ..
            } => {
                if pending_high_surrogate.is_some() || pending_byte.is_some() {
                    let mut enc = [0u8; 4];
                    let s = '\u{FFFD}'.encode_utf8(&mut enc);
                    self.feed_utf8_bytes(s.as_bytes(), out);
                }
                None
            }
            BomState::Utf8 => None,
        };

        if let Some(buf) = pending_bom {
            if buf.len() == 2 && ((buf[0] == 0xFF && buf[1] == 0xFE) || (buf[0] == 0xFE && buf[1] == 0xFF)) {
                // Empty UTF-16 document with BOM only
            } else {
                self.feed_utf8_bytes(&buf, out);
            }
        }

        if !self.placed {
            match self.state {
                HtmlState::TagOpen | HtmlState::StartTagName | HtmlState::StartTagRest { .. } => {
                    out.extend_from_slice(&self.tags);
                    out.extend_from_slice(&self.held);
                }
                HtmlState::Comment => {
                    out.extend_from_slice(b"-->");
                    out.extend_from_slice(&self.tags);
                }
                HtmlState::CommentEndDash => {
                    out.extend_from_slice(b"->");
                    out.extend_from_slice(&self.tags);
                }
                HtmlState::CommentEnd | HtmlState::CommentEndBang => {
                    out.push(b'>');
                    out.extend_from_slice(&self.tags);
                }
                HtmlState::MarkupDeclStart
                | HtmlState::CommentDash1
                | HtmlState::DoctypeOrDecl { .. }
                | HtmlState::ClosingTag => {
                    out.push(b'>');
                    out.extend_from_slice(&self.tags);
                }
                HtmlState::Data => {
                    out.extend_from_slice(&self.tags);
                }
            }
            self.placed = true;
        }
    }

    fn feed_utf16(&mut self, bytes: &[u8], out: &mut Vec<u8>) {
        let (little_endian, mut pending_byte, mut pending_hi) = match self.bom {
            BomState::Utf16 {
                little_endian,
                pending_byte,
                pending_high_surrogate,
            } => (little_endian, pending_byte, pending_high_surrogate),
            _ => return,
        };

        let mut decoded = Vec::with_capacity(bytes.len());
        for b in bytes.iter().copied() {
            let Some(first) = pending_byte.take() else {
                pending_byte = Some(b);
                continue;
            };
            let code_unit = if little_endian {
                u16::from_le_bytes([first, b])
            } else {
                u16::from_be_bytes([first, b])
            };
            decode_utf16_unit(code_unit, &mut pending_hi, &mut decoded);
        }

        if let BomState::Utf16 {
            pending_byte: ref mut pb,
            pending_high_surrogate: ref mut ph,
            ..
        } = self.bom
        {
            *pb = pending_byte;
            *ph = pending_hi;
        }

        if !decoded.is_empty() {
            self.feed_utf8_bytes(&decoded, out);
        }
    }

    fn feed_utf8_bytes(&mut self, bytes: &[u8], out: &mut Vec<u8>) {
        if self.placed {
            out.extend_from_slice(bytes);
            return;
        }

        for &b in bytes {
            if self.placed {
                out.push(b);
                continue;
            }
            self.step_html_byte(b, out);
        }
    }

    fn step_html_byte(&mut self, b: u8, out: &mut Vec<u8>) {
        match self.state {
            HtmlState::Data => {
                if b == b'<' {
                    self.held.clear();
                    self.held.push(b'<');
                    self.state = HtmlState::TagOpen;
                } else {
                    out.push(b);
                }
            }
            HtmlState::TagOpen => {
                if b == b'!' {
                    out.extend_from_slice(&self.held);
                    self.held.clear();
                    out.push(b'!');
                    self.state = HtmlState::MarkupDeclStart;
                } else if b == b'/' || b == b'?' {
                    out.extend_from_slice(&self.held);
                    self.held.clear();
                    out.push(b);
                    self.state = HtmlState::ClosingTag;
                } else if b.is_ascii_alphabetic() {
                    self.held.push(b);
                    self.tag_name.clear();
                    self.tag_name.push(b.to_ascii_lowercase());
                    self.state = HtmlState::StartTagName;
                } else {
                    out.extend_from_slice(&self.held);
                    self.held.clear();
                    self.state = HtmlState::Data;
                    if b == b'<' {
                        self.held.push(b'<');
                        self.state = HtmlState::TagOpen;
                    } else {
                        out.push(b);
                    }
                }
            }
            HtmlState::ClosingTag => {
                out.push(b);
                if b == b'>' {
                    self.state = HtmlState::Data;
                }
            }
            HtmlState::MarkupDeclStart => {
                out.push(b);
                if b == b'-' {
                    self.state = HtmlState::CommentDash1;
                } else if b == b'>' {
                    self.state = HtmlState::Data;
                } else {
                    self.state = HtmlState::DoctypeOrDecl { quote: None };
                }
            }
            HtmlState::CommentDash1 => {
                out.push(b);
                if b == b'-' {
                    self.state = HtmlState::Comment;
                } else if b == b'>' {
                    self.state = HtmlState::Data;
                } else {
                    self.state = HtmlState::DoctypeOrDecl { quote: None };
                }
            }
            HtmlState::DoctypeOrDecl { ref mut quote } => {
                out.push(b);
                if let Some(q) = *quote {
                    if b == q {
                        *quote = None;
                    }
                } else if b == b'"' || b == b'\'' {
                    *quote = Some(b);
                } else if b == b'>' {
                    self.state = HtmlState::Data;
                }
            }
            HtmlState::Comment => {
                out.push(b);
                if b == b'-' {
                    self.state = HtmlState::CommentEndDash;
                }
            }
            HtmlState::CommentEndDash => {
                out.push(b);
                if b == b'-' {
                    self.state = HtmlState::CommentEnd;
                } else {
                    self.state = HtmlState::Comment;
                }
            }
            HtmlState::CommentEnd => {
                out.push(b);
                match b {
                    b'>' => self.state = HtmlState::Data,
                    b'!' => self.state = HtmlState::CommentEndBang,
                    b'-' => {}
                    _ => self.state = HtmlState::Comment,
                }
            }
            HtmlState::CommentEndBang => {
                out.push(b);
                match b {
                    b'>' => self.state = HtmlState::Data,
                    b'-' => self.state = HtmlState::CommentEndDash,
                    _ => self.state = HtmlState::Comment,
                }
            }
            HtmlState::StartTagName => {
                self.held.push(b);
                if b == b'>' {
                    self.finish_start_tag(out);
                } else if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b':') {
                    if self.tag_name.len() < 32 {
                        self.tag_name.push(b.to_ascii_lowercase());
                    }
                    self.flush_if_oversized(out);
                } else {
                    self.state = HtmlState::StartTagRest { quote: None };
                    self.flush_if_oversized(out);
                }
            }
            HtmlState::StartTagRest { quote } => {
                self.held.push(b);
                if let Some(q) = quote {
                    if b == q {
                        self.state = HtmlState::StartTagRest { quote: None };
                    }
                    self.flush_if_oversized(out);
                } else if b == b'"' || b == b'\'' {
                    self.state = HtmlState::StartTagRest { quote: Some(b) };
                    self.flush_if_oversized(out);
                } else if b == b'>' {
                    self.finish_start_tag(out);
                } else {
                    self.flush_if_oversized(out);
                }
            }
        }
    }

    fn flush_if_oversized(&mut self, out: &mut Vec<u8>) {
        if self.held.len() >= HELD_MOST {
            out.extend_from_slice(&self.tags);
            out.extend_from_slice(&self.held);
            self.held.clear();
            self.tag_name.clear();
            self.placed = true;
            self.state = HtmlState::Data;
        }
    }

    fn finish_start_tag(&mut self, out: &mut Vec<u8>) {
        if self.tag_name.as_slice() == b"html" {
            out.extend_from_slice(&self.held);
            self.held.clear();
            self.tag_name.clear();
            self.state = HtmlState::Data;
        } else if self.tag_name.as_slice() == b"head" {
            out.extend_from_slice(&self.held);
            out.extend_from_slice(&self.tags);
            self.held.clear();
            self.tag_name.clear();
            self.placed = true;
            self.state = HtmlState::Data;
        } else {
            out.extend_from_slice(&self.tags);
            out.extend_from_slice(&self.held);
            self.held.clear();
            self.tag_name.clear();
            self.placed = true;
            self.state = HtmlState::Data;
        }
    }
}

fn decode_utf16_unit(unit: u16, pending_hi: &mut Option<u16>, out: &mut Vec<u8>) {
    let mut enc = [0u8; 4];
    if let Some(hi) = pending_hi.take() {
        if (0xDC00..=0xDFFF).contains(&unit) {
            let cp = 0x10000 + ((((hi as u32) - 0xD800) << 10) | ((unit as u32) - 0xDC00));
            let ch = char::from_u32(cp).unwrap_or('\u{FFFD}');
            out.extend_from_slice(ch.encode_utf8(&mut enc).as_bytes());
            return;
        }
        out.extend_from_slice('\u{FFFD}'.encode_utf8(&mut enc).as_bytes());
    }

    if (0xD800..=0xDBFF).contains(&unit) {
        *pending_hi = Some(unit);
    } else if (0xDC00..=0xDFFF).contains(&unit) {
        out.extend_from_slice('\u{FFFD}'.encode_utf8(&mut enc).as_bytes());
    } else {
        let ch = char::from_u32(unit as u32).unwrap_or('\u{FFFD}');
        out.extend_from_slice(ch.encode_utf8(&mut enc).as_bytes());
    }
}

pub fn inject_html_bytes(input: &[u8], tags: &str) -> Vec<u8> {
    let mut injector = HtmlTagInjector::new(tags);
    let mut out = Vec::with_capacity(input.len() + tags.len() + 8);
    injector.push(input, &mut out);
    injector.finish(&mut out);
    out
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
        assert!(should_inject_html("text/html; charset=utf-8", Some("text/html,application/xhtml+xml")));
        assert!(should_inject_html("TEXT/HTML", Some("application/json, text/html")));
        assert!(!should_inject_html("text/html; charset=utf-8", Some("*/*")));
        assert!(!should_inject_html("text/html; charset=utf-8", None));
        assert!(!should_inject_html("application/javascript; charset=utf-8", Some("text/html")));
    }
}
