#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RangeSpec {
    FromTo { start: u64, end: u64 },
    From { start: u64 },
    Suffix { len: u64 },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RangeOutcome {
    Full {
        total: u64,
        accept_ranges: &'static str,
    },
    Partial {
        start: u64,
        end: u64,
        total: u64,
        content_range: String,
        len: u64,
    },
    Unsatisfiable {
        total: u64,
        content_range: String,
    },
}

pub const fn accept_ranges_header(is_html: bool) -> &'static str {
    if is_html {
        "none"
    } else {
        "bytes"
    }
}

/// Parses a single HTTP `Range: bytes=...` header.
/// Multi-range headers (containing `,`) or invalid syntax return `None`,
/// which per RFC 9110 falls back to serving the full representation.
pub fn parse_range(header: &str) -> Option<RangeSpec> {
    let trimmed = header.trim();
    if trimmed.len() < 6 {
        return None;
    }
    let (unit, rest) = trimmed.split_at(6);
    if !unit.eq_ignore_ascii_case("bytes=") {
        return None;
    }
    let spec = rest.trim();
    if spec.is_empty() || spec.contains(',') {
        return None;
    }
    let (start_raw, end_raw) = spec.split_once('-')?;
    let start_str = start_raw.trim();
    let end_str = end_raw.trim();

    match (start_str.is_empty(), end_str.is_empty()) {
        (true, true) => None,
        (true, false) => {
            if !end_str.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            let len = end_str.parse::<u64>().ok()?;
            Some(RangeSpec::Suffix { len })
        }
        (false, true) => {
            if !start_str.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            let start = start_str.parse::<u64>().ok()?;
            Some(RangeSpec::From { start })
        }
        (false, false) => {
            if !start_str.bytes().all(|b| b.is_ascii_digit())
                || !end_str.bytes().all(|b| b.is_ascii_digit())
            {
                return None;
            }
            let start = start_str.parse::<u64>().ok()?;
            let end = end_str.parse::<u64>().ok()?;
            if start > end {
                return None;
            }
            Some(RangeSpec::FromTo { start, end })
        }
    }
}

/// Strong ETag comparison for `If-Range`. Weak ETags (`W/...`) never match.
pub fn if_range_matches(if_range: Option<&str>, etag: &str) -> bool {
    let Some(raw) = if_range else {
        return true;
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.starts_with("W/") || etag.starts_with("W/") {
        return false;
    }
    trimmed == etag
}

pub fn evaluate_range(
    total: u64,
    range_header: Option<&str>,
    if_range_header: Option<&str>,
    etag: &str,
    is_html: bool,
) -> RangeOutcome {
    if is_html {
        return RangeOutcome::Full {
            total,
            accept_ranges: "none",
        };
    }
    if !if_range_matches(if_range_header, etag) {
        return RangeOutcome::Full {
            total,
            accept_ranges: "bytes",
        };
    }
    let Some(spec) = range_header.and_then(parse_range) else {
        return RangeOutcome::Full {
            total,
            accept_ranges: "bytes",
        };
    };

    if total == 0 {
        return RangeOutcome::Unsatisfiable {
            total: 0,
            content_range: "bytes */0".to_string(),
        };
    }

    match spec {
        RangeSpec::FromTo { start, end } => {
            if start >= total {
                RangeOutcome::Unsatisfiable {
                    total,
                    content_range: format!("bytes */{total}"),
                }
            } else {
                let clamped_end = end.min(total - 1);
                let len = clamped_end - start + 1;
                RangeOutcome::Partial {
                    start,
                    end: clamped_end,
                    total,
                    content_range: format!("bytes {start}-{clamped_end}/{total}"),
                    len,
                }
            }
        }
        RangeSpec::From { start } => {
            if start >= total {
                RangeOutcome::Unsatisfiable {
                    total,
                    content_range: format!("bytes */{total}"),
                }
            } else {
                let end = total - 1;
                let len = end - start + 1;
                RangeOutcome::Partial {
                    start,
                    end,
                    total,
                    content_range: format!("bytes {start}-{end}/{total}"),
                    len,
                }
            }
        }
        RangeSpec::Suffix { len } => {
            if len == 0 {
                RangeOutcome::Unsatisfiable {
                    total,
                    content_range: format!("bytes */{total}"),
                }
            } else {
                let actual_len = len.min(total);
                let start = total - actual_len;
                let end = total - 1;
                RangeOutcome::Partial {
                    start,
                    end,
                    total,
                    content_range: format!("bytes {start}-{end}/{total}"),
                    len: actual_len,
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_single_ranges_and_reject_invalid() {
        assert_eq!(
            parse_range("bytes=0-99"),
            Some(RangeSpec::FromTo { start: 0, end: 99 })
        );
        assert_eq!(
            parse_range("BYTES=50-"),
            Some(RangeSpec::From { start: 50 })
        );
        assert_eq!(
            parse_range("bytes=-128"),
            Some(RangeSpec::Suffix { len: 128 })
        );
        assert_eq!(parse_range("bytes=10-5"), None);
        assert_eq!(parse_range("bytes=0-1, 2-3"), None);
        assert_eq!(parse_range("items=0-5"), None);
        assert_eq!(parse_range("bytes=-"), None);
    }

    #[test]
    fn range_and_if_range_evaluation() {
        let etag = "\"abcdef\"";

        // 206 partial explicit range
        assert_eq!(
            evaluate_range(1000, Some("bytes=10-19"), Some(etag), etag, false),
            RangeOutcome::Partial {
                start: 10,
                end: 19,
                total: 1000,
                content_range: "bytes 10-19/1000".to_string(),
                len: 10,
            }
        );

        // 206 suffix range clamped to total
        assert_eq!(
            evaluate_range(50, Some("bytes=-200"), None, etag, false),
            RangeOutcome::Partial {
                start: 0,
                end: 49,
                total: 50,
                content_range: "bytes 0-49/50".to_string(),
                len: 50,
            }
        );

        // 416 unsatisfiable
        assert_eq!(
            evaluate_range(100, Some("bytes=100-150"), None, etag, false),
            RangeOutcome::Unsatisfiable {
                total: 100,
                content_range: "bytes */100".to_string(),
            }
        );
        assert_eq!(
            evaluate_range(100, Some("bytes=-0"), None, etag, false),
            RangeOutcome::Unsatisfiable {
                total: 100,
                content_range: "bytes */100".to_string(),
            }
        );

        // If-Range mismatch -> 200 full
        assert_eq!(
            evaluate_range(100, Some("bytes=0-9"), Some("\"other\""), etag, false),
            RangeOutcome::Full {
                total: 100,
                accept_ranges: "bytes",
            }
        );

        // Weak ETag in If-Range -> never matches -> 200 full
        assert_eq!(
            evaluate_range(100, Some("bytes=0-9"), Some("W/\"abcdef\""), etag, false),
            RangeOutcome::Full {
                total: 100,
                accept_ranges: "bytes",
            }
        );

        // HTML disables ranges -> Accept-Ranges: none
        assert_eq!(
            evaluate_range(100, Some("bytes=0-9"), None, etag, true),
            RangeOutcome::Full {
                total: 100,
                accept_ranges: "none",
            }
        );
    }
}
