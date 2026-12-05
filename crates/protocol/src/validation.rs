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
pub fn slugify(input: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = true;
    for ch in input.chars() {
        let lower = ch.to_ascii_lowercase();
        if lower.is_ascii_lowercase() || lower.is_ascii_digit() {
            out.push(lower);
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
        if out.len() >= limits::SLUG_MAX {
            break;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    if out.is_empty() {
        "explainer".to_string()
    } else {
        out
    }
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

        assert!(is_safe_path("index.html"));
        assert!(is_safe_path("assets/diagram.svg"));
        assert!(!is_safe_path("/etc/passwd"));
        assert!(!is_safe_path("a/../b.html"));
        assert!(!is_safe_path("a\\b.html"));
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
