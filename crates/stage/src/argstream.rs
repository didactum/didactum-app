//! Incremental partial tool-argument JSON streamer.
//!
//! Unescapes `"source": "..."` line-by-line and extracts early metadata (`"id"`, `"edit"`,
//! `"aim"`, `"form"`) directly from streamed JSON fragments **before** the closing `}` arrives.
//! Works identically for streaming tool-call hosts (the local engine, Claude `input_json_delta`) and
//! buffered content-envelope hosts using the exact same JSON object schema.
//!
//! Guarantees:
//! - Arbitrary byte chunk splits (1-byte, 3-byte, random) including split UTF-8 multibyte chars.
//! - Split JSON escapes (`\n`, `\r`, `\t`, `\"`, `\\`, `\/`, `\b`, `\f`, `\uXXXX`, and UTF-16
//!   surrogate pairs `\uD83D\uDE00`) across arbitrary chunk boundaries.
//! - Any JSON key order; emits `MetaReady` as soon as metadata fields complete.
//! - Epoch fencing via `(call_id, seq)` in [`ArgStreamPool`] so parallel, restarted, or cancelled
//!   tool calls never corrupt active state.
//! - Emits completed `\n`-terminated lines immediately during streaming; `finish()` flushes the
//!   final unterminated line and verifies full JSON structural completion.
//! - Zero panics on malformed, truncated, or hostile JSON: emits structured [`ArgStreamEvent::Error`].

use crate::api::EditMode;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// Default maximum byte length accepted for a single string value (`source` or metadata).
pub const DEFAULT_MAX_STRING_BYTES: usize = 256 * 1024;
/// Default maximum nesting depth for skipped unknown JSON values.
pub const DEFAULT_MAX_NESTING_DEPTH: usize = 64;

/// Unique fencing epoch for a tool call invocation.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct StreamEpoch {
    pub call_id: String,
    pub seq: u64,
}

impl StreamEpoch {
    pub fn new(call_id: impl Into<String>, seq: u64) -> Self {
        Self { call_id: call_id.into(), seq }
    }
}

/// Early metadata extracted from the tool-argument JSON object.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArgMeta {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edit: Option<EditMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub aim: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub form: Option<String>,
}

/// Structured classification of JSON streaming errors.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArgStreamErrorKind {
    InvalidUtf8,
    UnexpectedToken,
    InvalidEscape,
    InvalidSurrogatePair,
    InvalidControlChar,
    DuplicateKey,
    WrongFieldType,
    UnexpectedEof,
    TrailingData,
    DepthLimitExceeded,
    SizeLimitExceeded,
}

/// Structured error returned via [`ArgStreamEvent::Error`] instead of panicking.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArgStreamError {
    pub kind: ArgStreamErrorKind,
    pub message: String,
    pub byte_offset: usize,
}

/// Events emitted incrementally as tool-argument JSON fragments arrive.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum ArgStreamEvent {
    /// Metadata (`id`, `edit`, `aim`, `form`) became known or updated.
    MetaReady { epoch: StreamEpoch, meta: ArgMeta },
    /// A complete unescaped line from `"source"` (without trailing `\n` or `\r\n`).
    SourceLine { epoch: StreamEpoch, line_no: u32, line: String },
    /// The top-level JSON object structurally completed with no trailing tokens.
    Complete { epoch: StreamEpoch, meta: ArgMeta, total_lines: u32 },
    /// Malformed, truncated, or hostile JSON encountered.
    Error { epoch: StreamEpoch, error: ArgStreamError },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TopField {
    Id,
    Edit,
    Aim,
    Form,
    Source,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StringTarget {
    Key,
    Meta(TopField),
    Source,
    Skip,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StringSubState {
    Normal,
    Escape,
    UnicodeHex { count: u8, acc: u16 },
    AwaitingLowBackslash { high: u16 },
    AwaitingLowU { high: u16 },
    AwaitingLowHex { high: u16, count: u8, acc: u16 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NumberSubState {
    AfterMinus,
    Zero,
    IntDigits,
    AfterDot,
    FracDigits,
    AfterExp,
    AfterExpSign,
    ExpDigits,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SkipContainer {
    ObjectExpectKeyOrEnd,
    ObjectExpectKey,
    ObjectExpectColon,
    ObjectExpectValue,
    ObjectAfterValue,
    ArrayExpectValueOrEnd,
    ArrayExpectValue,
    ArrayAfterValue,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ParserState {
    BeforeRoot,
    TopExpectKeyOrEnd,
    TopExpectKey,
    TopExpectColon,
    TopExpectValue(TopField),
    TopAfterValue,
    InString { target: StringTarget, sub: StringSubState },
    InSkipValue,
    InLiteral { expected: &'static [u8], pos: usize, allow_top_null: Option<TopField> },
    InNumber(NumberSubState),
    Done,
    Faulted,
}

/// Incremental streaming parser for a single tool-argument JSON object.
#[derive(Debug, Clone)]
pub struct ArgStream {
    epoch: StreamEpoch,
    state: ParserState,
    meta: ArgMeta,
    seen_fields: u8,
    current_key: String,
    scratch: String,
    line_buf: String,
    emitted_lines: u32,
    source_bytes: usize,
    source_closed: bool,
    skip_stack: Vec<SkipContainer>,
    utf8_pending: [u8; 4],
    utf8_len: usize,
    byte_offset: usize,
    max_string_bytes: usize,
    max_nesting_depth: usize,
    finished: bool,
}

const SEEN_ID: u8 = 1 << 0;
const SEEN_EDIT: u8 = 1 << 1;
const SEEN_AIM: u8 = 1 << 2;
const SEEN_FORM: u8 = 1 << 3;
const SEEN_SOURCE: u8 = 1 << 4;

impl ArgStream {
    pub fn new(call_id: impl Into<String>, seq: u64) -> Self {
        Self::with_limits(
            StreamEpoch::new(call_id, seq),
            DEFAULT_MAX_STRING_BYTES,
            DEFAULT_MAX_NESTING_DEPTH,
        )
    }

    pub fn with_limits(
        epoch: StreamEpoch,
        max_string_bytes: usize,
        max_nesting_depth: usize,
    ) -> Self {
        Self {
            epoch,
            state: ParserState::BeforeRoot,
            meta: ArgMeta::default(),
            seen_fields: 0,
            current_key: String::new(),
            scratch: String::new(),
            line_buf: String::new(),
            emitted_lines: 0,
            source_bytes: 0,
            source_closed: false,
            skip_stack: Vec::new(),
            utf8_pending: [0; 4],
            utf8_len: 0,
            byte_offset: 0,
            max_string_bytes,
            max_nesting_depth,
            finished: false,
        }
    }

    pub fn epoch(&self) -> &StreamEpoch {
        &self.epoch
    }

    pub fn meta(&self) -> &ArgMeta {
        &self.meta
    }

    pub fn is_faulted(&self) -> bool {
        self.state == ParserState::Faulted
    }

    pub fn is_complete(&self) -> bool {
        self.state == ParserState::Done
    }

    /// Push a UTF-8 string fragment into the streamer.
    pub fn push_str(&mut self, chunk: &str) -> Vec<ArgStreamEvent> {
        self.push_bytes(chunk.as_bytes())
    }

    /// Push arbitrary raw bytes (even splitting multibyte UTF-8 characters across calls).
    pub fn push_bytes(&mut self, bytes: &[u8]) -> Vec<ArgStreamEvent> {
        let mut out = Vec::new();
        if self.state == ParserState::Faulted || self.finished || bytes.is_empty() {
            return out;
        }

        let mut slice = bytes;

        // First complete any pending multibyte UTF-8 scalar buffered from the previous chunk.
        if self.utf8_len > 0 {
            let mut combined = [0u8; 4];
            combined[..self.utf8_len].copy_from_slice(&self.utf8_pending[..self.utf8_len]);
            let take = (4 - self.utf8_len).min(slice.len());
            combined[self.utf8_len..self.utf8_len + take].copy_from_slice(&slice[..take]);
            let total = self.utf8_len + take;

            match std::str::from_utf8(&combined[..total]) {
                Ok(valid) => {
                    let mut chars = valid.chars();
                    if let Some(first) = chars.next() {
                        let consumed_from_slice = first.len_utf8() - self.utf8_len;
                        self.utf8_len = 0;
                        self.feed_char(first, &mut out);
                        if self.state == ParserState::Faulted {
                            return out;
                        }
                        slice = &slice[consumed_from_slice..];
                    }
                }
                Err(err) => {
                    if err.valid_up_to() > 0 {
                        let valid_len = err.valid_up_to();
                        // At least one full char completed across the boundary.
                        if let Ok(valid) = std::str::from_utf8(&combined[..valid_len]) {
                            if let Some(first) = valid.chars().next() {
                                let consumed_from_slice = first.len_utf8() - self.utf8_len;
                                self.utf8_len = 0;
                                self.feed_char(first, &mut out);
                                if self.state == ParserState::Faulted {
                                    return out;
                                }
                                slice = &slice[consumed_from_slice..];
                            }
                        }
                    } else if err.error_len().is_none() {
                        // Still an incomplete multibyte UTF-8 sequence; buffer and return.
                        self.utf8_pending[..total].copy_from_slice(&combined[..total]);
                        self.utf8_len = total;
                        return out;
                    } else {
                        self.fail(
                            ArgStreamErrorKind::InvalidUtf8,
                            "invalid UTF-8 byte sequence",
                            &mut out,
                        );
                        return out;
                    }
                }
            }
        }

        // Now decode the remainder of `slice` incrementally.
        if !slice.is_empty() && self.state != ParserState::Faulted {
            match std::str::from_utf8(slice) {
                Ok(valid) => {
                    for ch in valid.chars() {
                        self.feed_char(ch, &mut out);
                        if self.state == ParserState::Faulted {
                            break;
                        }
                    }
                }
                Err(err) => {
                    let valid_up_to = err.valid_up_to();
                    if valid_up_to > 0 {
                        if let Ok(valid) = std::str::from_utf8(&slice[..valid_up_to]) {
                            for ch in valid.chars() {
                                self.feed_char(ch, &mut out);
                                if self.state == ParserState::Faulted {
                                    return out;
                                }
                            }
                        }
                        slice = &slice[valid_up_to..];
                    }
                    if err.error_len().is_none() {
                        // Trailing incomplete UTF-8 sequence (1..=3 bytes).
                        self.utf8_pending[..slice.len()].copy_from_slice(slice);
                        self.utf8_len = slice.len();
                    } else {
                        self.fail(
                            ArgStreamErrorKind::InvalidUtf8,
                            "invalid UTF-8 byte sequence",
                            &mut out,
                        );
                    }
                }
            }
        }

        out
    }

    /// End the stream: flush the final unterminated line of `"source"` (when `"source"` closed)
    /// and check full structural JSON completion.
    pub fn finish(&mut self) -> Vec<ArgStreamEvent> {
        let mut out = Vec::new();
        if self.finished {
            return out;
        }
        self.finished = true;

        if self.state == ParserState::Faulted {
            return out;
        }

        if self.utf8_len > 0 {
            self.fail(
                ArgStreamErrorKind::InvalidUtf8,
                "truncated UTF-8 multibyte sequence at end of stream",
                &mut out,
            );
            return out;
        }

        // Flush final unterminated line if `"source"` cleanly closed with buffered text.
        if self.source_closed && !self.line_buf.is_empty() {
            if self.line_buf.ends_with('\r') {
                self.line_buf.pop();
            }
            self.emitted_lines += 1;
            let line = std::mem::take(&mut self.line_buf);
            out.push(ArgStreamEvent::SourceLine {
                epoch: self.epoch.clone(),
                line_no: self.emitted_lines,
                line,
            });
        }

        if self.state == ParserState::Done {
            out.push(ArgStreamEvent::Complete {
                epoch: self.epoch.clone(),
                meta: self.meta.clone(),
                total_lines: self.emitted_lines,
            });
        } else {
            self.fail(
                ArgStreamErrorKind::UnexpectedEof,
                "unexpected end of JSON tool arguments before object closed",
                &mut out,
            );
        }

        out
    }

    fn fail(&mut self, kind: ArgStreamErrorKind, msg: impl Into<String>, out: &mut Vec<ArgStreamEvent>) {
        if self.state == ParserState::Faulted {
            return;
        }
        self.state = ParserState::Faulted;
        out.push(ArgStreamEvent::Error {
            epoch: self.epoch.clone(),
            error: ArgStreamError {
                kind,
                message: msg.into(),
                byte_offset: self.byte_offset,
            },
        });
    }

    fn feed_char(&mut self, ch: char, out: &mut Vec<ArgStreamEvent>) {
        let ch_len = ch.len_utf8();
        self.process_char(ch, out);
        self.byte_offset += ch_len;
    }

    fn process_char(&mut self, ch: char, out: &mut Vec<ArgStreamEvent>) {
        match self.state {
            ParserState::Faulted => {}
            ParserState::BeforeRoot => {
                if is_json_ws(ch) {
                    return;
                }
                if ch == '{' {
                    self.state = ParserState::TopExpectKeyOrEnd;
                } else {
                    self.fail(
                        ArgStreamErrorKind::UnexpectedToken,
                        format!("expected '{{' at start of tool arguments, got {ch:?}"),
                        out,
                    );
                }
            }
            ParserState::TopExpectKeyOrEnd => {
                if is_json_ws(ch) {
                    return;
                }
                match ch {
                    '}' => self.state = ParserState::Done,
                    '"' => {
                        self.current_key.clear();
                        self.state = ParserState::InString {
                            target: StringTarget::Key,
                            sub: StringSubState::Normal,
                        };
                    }
                    _ => self.fail(
                        ArgStreamErrorKind::UnexpectedToken,
                        format!("expected key string or '}}', got {ch:?}"),
                        out,
                    ),
                }
            }
            ParserState::TopExpectKey => {
                if is_json_ws(ch) {
                    return;
                }
                if ch == '"' {
                    self.current_key.clear();
                    self.state = ParserState::InString {
                        target: StringTarget::Key,
                        sub: StringSubState::Normal,
                    };
                } else {
                    self.fail(
                        ArgStreamErrorKind::UnexpectedToken,
                        format!("expected key string after ',', got {ch:?}"),
                        out,
                    );
                }
            }
            ParserState::TopExpectColon => {
                if is_json_ws(ch) {
                    return;
                }
                if ch == ':' {
                    let field = match self.current_key.as_str() {
                        "id" => TopField::Id,
                        "edit" => TopField::Edit,
                        "aim" => TopField::Aim,
                        "form" => TopField::Form,
                        "source" => TopField::Source,
                        _ => TopField::Unknown,
                    };
                    if let Some(bit) = field_bit(field) {
                        if (self.seen_fields & bit) != 0 {
                            self.fail(
                                ArgStreamErrorKind::DuplicateKey,
                                format!("duplicate field {:?}", self.current_key),
                                out,
                            );
                            return;
                        }
                        self.seen_fields |= bit;
                    }
                    self.state = ParserState::TopExpectValue(field);
                } else {
                    self.fail(
                        ArgStreamErrorKind::UnexpectedToken,
                        format!("expected ':' after key, got {ch:?}"),
                        out,
                    );
                }
            }
            ParserState::TopExpectValue(field) => {
                if is_json_ws(ch) {
                    return;
                }
                match field {
                    TopField::Source => {
                        if ch == '"' {
                            self.line_buf.clear();
                            self.state = ParserState::InString {
                                target: StringTarget::Source,
                                sub: StringSubState::Normal,
                            };
                        } else {
                            self.fail(
                                ArgStreamErrorKind::WrongFieldType,
                                format!("expected string for \"source\", got {ch:?}"),
                                out,
                            );
                        }
                    }
                    TopField::Id | TopField::Edit | TopField::Aim | TopField::Form => match ch {
                        '"' => {
                            self.scratch.clear();
                            self.state = ParserState::InString {
                                target: StringTarget::Meta(field),
                                sub: StringSubState::Normal,
                            };
                        }
                        'n' => {
                            self.state = ParserState::InLiteral {
                                expected: b"null",
                                pos: 1,
                                allow_top_null: Some(field),
                            };
                        }
                        _ => self.fail(
                            ArgStreamErrorKind::WrongFieldType,
                            format!("expected string or null for metadata field, got {ch:?}"),
                            out,
                        ),
                    },
                    TopField::Unknown => {
                        self.start_skip_value(ch, out);
                    }
                }
            }
            ParserState::TopAfterValue => {
                if is_json_ws(ch) {
                    return;
                }
                match ch {
                    ',' => self.state = ParserState::TopExpectKey,
                    '}' => self.state = ParserState::Done,
                    _ => self.fail(
                        ArgStreamErrorKind::UnexpectedToken,
                        format!("expected ',' or '}}', got {ch:?}"),
                        out,
                    ),
                }
            }
            ParserState::Done => {
                if is_json_ws(ch) {
                    return;
                }
                self.fail(
                    ArgStreamErrorKind::TrailingData,
                    format!("unexpected trailing character {ch:?} after root JSON object"),
                    out,
                );
            }
            ParserState::InString { target, sub } => {
                self.process_string_char(target, sub, ch, out);
            }
            ParserState::InSkipValue => {
                self.process_skip_container_char(ch, out);
            }
            ParserState::InLiteral { expected, pos, allow_top_null } => {
                if ch.is_ascii() && (ch as u8) == expected[pos] {
                    let next_pos = pos + 1;
                    if next_pos == expected.len() {
                        if allow_top_null.is_some() {
                            self.state = ParserState::TopAfterValue;
                        } else {
                            self.finish_skip_value();
                        }
                    } else {
                        self.state =
                            ParserState::InLiteral { expected, pos: next_pos, allow_top_null };
                    }
                } else {
                    self.fail(
                        ArgStreamErrorKind::UnexpectedToken,
                        format!("invalid JSON literal character {ch:?}"),
                        out,
                    );
                }
            }
            ParserState::InNumber(num_state) => {
                self.process_number_char(num_state, ch, out);
            }
        }
    }

    fn process_string_char(
        &mut self,
        target: StringTarget,
        sub: StringSubState,
        ch: char,
        out: &mut Vec<ArgStreamEvent>,
    ) {
        match sub {
            StringSubState::Normal => match ch {
                '"' => self.finish_string(target, out),
                '\\' => {
                    self.state = ParserState::InString { target, sub: StringSubState::Escape };
                }
                c if (c as u32) < 0x20 => {
                    self.fail(
                        ArgStreamErrorKind::InvalidControlChar,
                        format!("unescaped control character U+{:04X} in string", c as u32),
                        out,
                    );
                }
                c => self.emit_string_char(target, c, out),
            },
            StringSubState::Escape => {
                let decoded = match ch {
                    '"' => Some('"'),
                    '\\' => Some('\\'),
                    '/' => Some('/'),
                    'b' => Some('\x08'),
                    'f' => Some('\x0C'),
                    'n' => Some('\n'),
                    'r' => Some('\r'),
                    't' => Some('\t'),
                    'u' => {
                        self.state = ParserState::InString {
                            target,
                            sub: StringSubState::UnicodeHex { count: 0, acc: 0 },
                        };
                        return;
                    }
                    _ => None,
                };
                match decoded {
                    Some(c) => {
                        self.state = ParserState::InString { target, sub: StringSubState::Normal };
                        self.emit_string_char(target, c, out);
                    }
                    None => self.fail(
                        ArgStreamErrorKind::InvalidEscape,
                        format!("invalid JSON escape sequence \\{ch}"),
                        out,
                    ),
                }
            }
            StringSubState::UnicodeHex { count, acc } => {
                let Some(digit) = hex_val(ch) else {
                    self.fail(
                        ArgStreamErrorKind::InvalidEscape,
                        format!("invalid hex digit {ch:?} in \\uXXXX escape"),
                        out,
                    );
                    return;
                };
                let next_acc = (acc << 4) | digit;
                let next_count = count + 1;
                if next_count < 4 {
                    self.state = ParserState::InString {
                        target,
                        sub: StringSubState::UnicodeHex { count: next_count, acc: next_acc },
                    };
                } else if (0xD800..=0xDBFF).contains(&next_acc) {
                    self.state = ParserState::InString {
                        target,
                        sub: StringSubState::AwaitingLowBackslash { high: next_acc },
                    };
                } else if (0xDC00..=0xDFFF).contains(&next_acc) {
                    self.fail(
                        ArgStreamErrorKind::InvalidSurrogatePair,
                        format!("unpaired low UTF-16 surrogate \\u{next_acc:04X}"),
                        out,
                    );
                } else if let Some(c) = char::from_u32(u32::from(next_acc)) {
                    self.state = ParserState::InString { target, sub: StringSubState::Normal };
                    self.emit_string_char(target, c, out);
                } else {
                    self.fail(
                        ArgStreamErrorKind::InvalidEscape,
                        format!("invalid unicode scalar \\u{next_acc:04X}"),
                        out,
                    );
                }
            }
            StringSubState::AwaitingLowBackslash { high } => {
                if ch == '\\' {
                    self.state = ParserState::InString {
                        target,
                        sub: StringSubState::AwaitingLowU { high },
                    };
                } else {
                    self.fail(
                        ArgStreamErrorKind::InvalidSurrogatePair,
                        format!("high surrogate \\u{high:04X} not followed by low surrogate escape"),
                        out,
                    );
                }
            }
            StringSubState::AwaitingLowU { high } => {
                if ch == 'u' {
                    self.state = ParserState::InString {
                        target,
                        sub: StringSubState::AwaitingLowHex { high, count: 0, acc: 0 },
                    };
                } else {
                    self.fail(
                        ArgStreamErrorKind::InvalidSurrogatePair,
                        format!("high surrogate \\u{high:04X} followed by \\{ch} instead of \\u"),
                        out,
                    );
                }
            }
            StringSubState::AwaitingLowHex { high, count, acc } => {
                let Some(digit) = hex_val(ch) else {
                    self.fail(
                        ArgStreamErrorKind::InvalidSurrogatePair,
                        format!("invalid hex digit {ch:?} in low surrogate"),
                        out,
                    );
                    return;
                };
                let next_acc = (acc << 4) | digit;
                let next_count = count + 1;
                if next_count < 4 {
                    self.state = ParserState::InString {
                        target,
                        sub: StringSubState::AwaitingLowHex {
                            high,
                            count: next_count,
                            acc: next_acc,
                        },
                    };
                } else if (0xDC00..=0xDFFF).contains(&next_acc) {
                    let cp = 0x10000
                        + ((u32::from(high) - 0xD800) << 10)
                        + (u32::from(next_acc) - 0xDC00);
                    if let Some(c) = char::from_u32(cp) {
                        self.state = ParserState::InString { target, sub: StringSubState::Normal };
                        self.emit_string_char(target, c, out);
                    } else {
                        self.fail(
                            ArgStreamErrorKind::InvalidSurrogatePair,
                            format!("invalid surrogate pair \\u{high:04X}\\u{next_acc:04X}"),
                            out,
                        );
                    }
                } else {
                    self.fail(
                        ArgStreamErrorKind::InvalidSurrogatePair,
                        format!(
                            "high surrogate \\u{high:04X} followed by non-low-surrogate \\u{next_acc:04X}"
                        ),
                        out,
                    );
                }
            }
        }
    }

    fn emit_string_char(&mut self, target: StringTarget, ch: char, out: &mut Vec<ArgStreamEvent>) {
        match target {
            StringTarget::Key => {
                if self.current_key.len() + ch.len_utf8() > self.max_string_bytes {
                    self.fail(
                        ArgStreamErrorKind::SizeLimitExceeded,
                        "JSON key exceeds maximum allowed byte length",
                        out,
                    );
                    return;
                }
                self.current_key.push(ch);
            }
            StringTarget::Meta(_) => {
                if self.scratch.len() + ch.len_utf8() > self.max_string_bytes {
                    self.fail(
                        ArgStreamErrorKind::SizeLimitExceeded,
                        "metadata string exceeds maximum allowed byte length",
                        out,
                    );
                    return;
                }
                self.scratch.push(ch);
            }
            StringTarget::Source => {
                self.source_bytes += ch.len_utf8();
                if self.source_bytes > self.max_string_bytes {
                    self.fail(
                        ArgStreamErrorKind::SizeLimitExceeded,
                        "source field exceeds maximum allowed byte length",
                        out,
                    );
                    return;
                }
                if ch == '\n' {
                    if self.line_buf.ends_with('\r') {
                        self.line_buf.pop();
                    }
                    self.emitted_lines += 1;
                    let line = std::mem::take(&mut self.line_buf);
                    out.push(ArgStreamEvent::SourceLine {
                        epoch: self.epoch.clone(),
                        line_no: self.emitted_lines,
                        line,
                    });
                } else {
                    self.line_buf.push(ch);
                }
            }
            StringTarget::Skip => {
                // Track nothing except bounds against unbounded payloads.
                self.source_bytes = self.source_bytes.saturating_add(ch.len_utf8());
                if self.source_bytes > self.max_string_bytes.saturating_mul(4) {
                    self.fail(
                        ArgStreamErrorKind::SizeLimitExceeded,
                        "skipped string exceeds maximum allowed byte length",
                        out,
                    );
                }
            }
        }
    }

    fn finish_string(&mut self, target: StringTarget, out: &mut Vec<ArgStreamEvent>) {
        match target {
            StringTarget::Key => {
                self.state = ParserState::TopExpectColon;
            }
            StringTarget::Meta(field) => {
                let value = std::mem::take(&mut self.scratch);
                match field {
                    TopField::Id => self.meta.id = Some(value),
                    TopField::Aim => self.meta.aim = Some(value),
                    TopField::Form => self.meta.form = Some(value),
                    TopField::Edit => match value.as_str() {
                        "replace" => self.meta.edit = Some(EditMode::Replace),
                        "append" => self.meta.edit = Some(EditMode::Append),
                        "remove" => self.meta.edit = Some(EditMode::Remove),
                        other => {
                            self.fail(
                                ArgStreamErrorKind::WrongFieldType,
                                format!("invalid edit mode {other:?}"),
                                out,
                            );
                            return;
                        }
                    },
                    TopField::Source | TopField::Unknown => {}
                }
                out.push(ArgStreamEvent::MetaReady {
                    epoch: self.epoch.clone(),
                    meta: self.meta.clone(),
                });
                self.state = ParserState::TopAfterValue;
            }
            StringTarget::Source => {
                self.source_closed = true;
                self.state = ParserState::TopAfterValue;
            }
            StringTarget::Skip => {
                if matches!(
                    self.skip_stack.last(),
                    Some(SkipContainer::ObjectExpectKeyOrEnd | SkipContainer::ObjectExpectKey)
                ) {
                    if let Some(top) = self.skip_stack.last_mut() {
                        *top = SkipContainer::ObjectExpectColon;
                    }
                    self.state = ParserState::InSkipValue;
                } else {
                    self.finish_skip_value();
                }
            }
        }
    }

    fn start_skip_value(&mut self, ch: char, out: &mut Vec<ArgStreamEvent>) {
        match ch {
            '"' => {
                self.state = ParserState::InString {
                    target: StringTarget::Skip,
                    sub: StringSubState::Normal,
                };
            }
            '{' => {
                if self.skip_stack.len() >= self.max_nesting_depth {
                    self.fail(
                        ArgStreamErrorKind::DepthLimitExceeded,
                        "JSON nesting depth limit exceeded",
                        out,
                    );
                    return;
                }
                self.skip_stack.push(SkipContainer::ObjectExpectKeyOrEnd);
                self.state = ParserState::InSkipValue;
            }
            '[' => {
                if self.skip_stack.len() >= self.max_nesting_depth {
                    self.fail(
                        ArgStreamErrorKind::DepthLimitExceeded,
                        "JSON nesting depth limit exceeded",
                        out,
                    );
                    return;
                }
                self.skip_stack.push(SkipContainer::ArrayExpectValueOrEnd);
                self.state = ParserState::InSkipValue;
            }
            't' => {
                self.state = ParserState::InLiteral {
                    expected: b"true",
                    pos: 1,
                    allow_top_null: None,
                };
            }
            'f' => {
                self.state = ParserState::InLiteral {
                    expected: b"false",
                    pos: 1,
                    allow_top_null: None,
                };
            }
            'n' => {
                self.state = ParserState::InLiteral {
                    expected: b"null",
                    pos: 1,
                    allow_top_null: None,
                };
            }
            '-' => self.state = ParserState::InNumber(NumberSubState::AfterMinus),
            '0' => self.state = ParserState::InNumber(NumberSubState::Zero),
            '1'..='9' => self.state = ParserState::InNumber(NumberSubState::IntDigits),
            _ => self.fail(
                ArgStreamErrorKind::UnexpectedToken,
                format!("unexpected JSON value token {ch:?}"),
                out,
            ),
        }
    }

    fn finish_skip_value(&mut self) {
        if let Some(top) = self.skip_stack.last_mut() {
            *top = match *top {
                SkipContainer::ObjectExpectValue | SkipContainer::ObjectAfterValue => {
                    SkipContainer::ObjectAfterValue
                }
                SkipContainer::ArrayExpectValueOrEnd
                | SkipContainer::ArrayExpectValue
                | SkipContainer::ArrayAfterValue => SkipContainer::ArrayAfterValue,
                SkipContainer::ObjectExpectKeyOrEnd
                | SkipContainer::ObjectExpectKey
                | SkipContainer::ObjectExpectColon => SkipContainer::ObjectAfterValue,
            };
            self.state = ParserState::InSkipValue;
        } else {
            self.state = ParserState::TopAfterValue;
        }
    }

    fn process_skip_container_char(&mut self, ch: char, out: &mut Vec<ArgStreamEvent>) {
        if is_json_ws(ch) {
            return;
        }
        let Some(top) = self.skip_stack.last().copied() else {
            self.state = ParserState::TopAfterValue;
            self.process_char(ch, out);
            return;
        };
        match top {
            SkipContainer::ObjectExpectKeyOrEnd => match ch {
                '}' => {
                    self.skip_stack.pop();
                    self.finish_skip_value();
                }
                '"' => {
                    self.state = ParserState::InString {
                        target: StringTarget::Skip,
                        sub: StringSubState::Normal,
                    };
                }
                _ => self.fail(
                    ArgStreamErrorKind::UnexpectedToken,
                    format!("expected nested object key or '}}', got {ch:?}"),
                    out,
                ),
            },
            SkipContainer::ObjectExpectKey => {
                if ch == '"' {
                    self.state = ParserState::InString {
                        target: StringTarget::Skip,
                        sub: StringSubState::Normal,
                    };
                } else {
                    self.fail(
                        ArgStreamErrorKind::UnexpectedToken,
                        format!("expected nested object key after ',', got {ch:?}"),
                        out,
                    );
                }
            }
            SkipContainer::ObjectExpectColon => {
                if ch == ':' {
                    if let Some(slot) = self.skip_stack.last_mut() {
                        *slot = SkipContainer::ObjectExpectValue;
                    }
                } else {
                    self.fail(
                        ArgStreamErrorKind::UnexpectedToken,
                        format!("expected ':' in nested object, got {ch:?}"),
                        out,
                    );
                }
            }
            SkipContainer::ObjectExpectValue => {
                self.start_skip_value(ch, out);
            }
            SkipContainer::ObjectAfterValue => match ch {
                ',' => {
                    if let Some(slot) = self.skip_stack.last_mut() {
                        *slot = SkipContainer::ObjectExpectKey;
                    }
                }
                '}' => {
                    self.skip_stack.pop();
                    self.finish_skip_value();
                }
                _ => self.fail(
                    ArgStreamErrorKind::UnexpectedToken,
                    format!("expected ',' or '}}' in nested object, got {ch:?}"),
                    out,
                ),
            },
            SkipContainer::ArrayExpectValueOrEnd => {
                if ch == ']' {
                    self.skip_stack.pop();
                    self.finish_skip_value();
                } else {
                    self.start_skip_value(ch, out);
                }
            }
            SkipContainer::ArrayExpectValue => {
                self.start_skip_value(ch, out);
            }
            SkipContainer::ArrayAfterValue => match ch {
                ',' => {
                    if let Some(slot) = self.skip_stack.last_mut() {
                        *slot = SkipContainer::ArrayExpectValue;
                    }
                }
                ']' => {
                    self.skip_stack.pop();
                    self.finish_skip_value();
                }
                _ => self.fail(
                    ArgStreamErrorKind::UnexpectedToken,
                    format!("expected ',' or ']' in nested array, got {ch:?}"),
                    out,
                ),
            },
        }
    }

    fn process_number_char(
        &mut self,
        num_state: NumberSubState,
        ch: char,
        out: &mut Vec<ArgStreamEvent>,
    ) {
        let next = match (num_state, ch) {
            (NumberSubState::AfterMinus, '0') => Some(NumberSubState::Zero),
            (NumberSubState::AfterMinus, '1'..='9') => Some(NumberSubState::IntDigits),
            (NumberSubState::Zero, '.') => Some(NumberSubState::AfterDot),
            (NumberSubState::Zero, 'e' | 'E') => Some(NumberSubState::AfterExp),
            (NumberSubState::IntDigits, '0'..='9') => Some(NumberSubState::IntDigits),
            (NumberSubState::IntDigits, '.') => Some(NumberSubState::AfterDot),
            (NumberSubState::IntDigits, 'e' | 'E') => Some(NumberSubState::AfterExp),
            (NumberSubState::AfterDot, '0'..='9') => Some(NumberSubState::FracDigits),
            (NumberSubState::FracDigits, '0'..='9') => Some(NumberSubState::FracDigits),
            (NumberSubState::FracDigits, 'e' | 'E') => Some(NumberSubState::AfterExp),
            (NumberSubState::AfterExp, '+' | '-') => Some(NumberSubState::AfterExpSign),
            (NumberSubState::AfterExp, '0'..='9') => Some(NumberSubState::ExpDigits),
            (NumberSubState::AfterExpSign, '0'..='9') => Some(NumberSubState::ExpDigits),
            (NumberSubState::ExpDigits, '0'..='9') => Some(NumberSubState::ExpDigits),
            _ => None,
        };
        if let Some(s) = next {
            self.state = ParserState::InNumber(s);
            return;
        }
        let valid_end = matches!(
            num_state,
            NumberSubState::Zero
                | NumberSubState::IntDigits
                | NumberSubState::FracDigits
                | NumberSubState::ExpDigits
        );
        if valid_end && (is_json_ws(ch) || matches!(ch, ',' | '}' | ']')) {
            self.finish_skip_value();
            self.process_char(ch, out);
        } else {
            self.fail(
                ArgStreamErrorKind::UnexpectedToken,
                format!("malformed JSON number at {ch:?}"),
                out,
            );
        }
    }
}

fn is_json_ws(ch: char) -> bool {
    matches!(ch, ' ' | '\t' | '\r' | '\n')
}

fn hex_val(ch: char) -> Option<u16> {
    match ch {
        '0'..='9' => Some((ch as u16) - ('0' as u16)),
        'a'..='f' => Some((ch as u16) - ('a' as u16) + 10),
        'A'..='F' => Some((ch as u16) - ('A' as u16) + 10),
        _ => None,
    }
}

fn field_bit(field: TopField) -> Option<u8> {
    match field {
        TopField::Id => Some(SEEN_ID),
        TopField::Edit => Some(SEEN_EDIT),
        TopField::Aim => Some(SEEN_AIM),
        TopField::Form => Some(SEEN_FORM),
        TopField::Source => Some(SEEN_SOURCE),
        TopField::Unknown => None,
    }
}

/// Epoch-fenced pool of concurrent [`ArgStream`]s keyed by `call_id`.
///
/// Guarantees that:
/// - Parallel tool calls with distinct `call_id`s stream independently.
/// - Restarting a `call_id` with a higher `seq` replaces any prior stream and fences out late
///   chunks from lower `seq`s.
/// - Cancelling `(call_id, seq)` immediately drops active state and permanently fences out late
///   chunks from that epoch or earlier.
#[derive(Debug, Default)]
pub struct ArgStreamPool {
    active: HashMap<String, ArgStream>,
    highest_seq: HashMap<String, u64>,
}

impl ArgStreamPool {
    pub fn new() -> Self {
        Self::default()
    }

    /// Start (or restart) a stream for `(call_id, seq)`.
    /// Returns `false` if `seq` is stale (`<=` previously seen `seq` for `call_id`).
    pub fn begin(&mut self, call_id: impl Into<String>, seq: u64) -> bool {
        let call_id = call_id.into();
        if let Some(&hi) = self.highest_seq.get(&call_id) {
            if seq <= hi {
                return false;
            }
        }
        self.highest_seq.insert(call_id.clone(), seq);
        self.active.insert(call_id.clone(), ArgStream::new(call_id, seq));
        true
    }

    /// Push raw bytes into the stream for `(call_id, seq)`.
    /// Late, stale, or cancelled epochs are silently fenced out (returns empty `Vec`).
    pub fn push_bytes(&mut self, call_id: &str, seq: u64, bytes: &[u8]) -> Vec<ArgStreamEvent> {
        match self.active.get_mut(call_id) {
            Some(stream) if stream.epoch().seq == seq => stream.push_bytes(bytes),
            _ => Vec::new(),
        }
    }

    /// Push a UTF-8 fragment into the stream for `(call_id, seq)`.
    pub fn push_str(&mut self, call_id: &str, seq: u64, chunk: &str) -> Vec<ArgStreamEvent> {
        self.push_bytes(call_id, seq, chunk.as_bytes())
    }

    /// Cancel `(call_id, seq)`. Drops the active stream if its epoch matches and records `seq`
    /// so late fragments from that epoch can never resurrect it.
    pub fn cancel(&mut self, call_id: &str, seq: u64) -> bool {
        let entry = self.highest_seq.entry(call_id.to_string()).or_insert(0);
        if seq > *entry {
            *entry = seq;
        }
        if self.active.get(call_id).is_some_and(|s| s.epoch().seq == seq) {
            self.active.remove(call_id);
            true
        } else {
            false
        }
    }

    /// Finish and remove the active stream for `(call_id, seq)`.
    /// Returns empty `Vec` if fenced/cancelled/unknown.
    pub fn finish(&mut self, call_id: &str, seq: u64) -> Vec<ArgStreamEvent> {
        if self.active.get(call_id).is_some_and(|s| s.epoch().seq == seq) {
            if let Some(mut stream) = self.active.remove(call_id) {
                return stream.finish();
            }
        }
        Vec::new()
    }

    pub fn is_active(&self, call_id: &str, seq: u64) -> bool {
        self.active.get(call_id).is_some_and(|s| s.epoch().seq == seq)
    }

    pub fn active_count(&self) -> usize {
        self.active.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn collect_lines_and_meta(events: &[ArgStreamEvent]) -> (Vec<String>, Option<ArgMeta>, bool) {
        let mut lines = Vec::new();
        let mut complete_meta = None;
        let mut saw_error = false;
        for ev in events {
            match ev {
                ArgStreamEvent::SourceLine { line, .. } => lines.push(line.clone()),
                ArgStreamEvent::Complete { meta, .. } => complete_meta = Some(meta.clone()),
                ArgStreamEvent::Error { .. } => saw_error = true,
                ArgStreamEvent::MetaReady { .. } => {}
            }
        }
        (lines, complete_meta, saw_error)
    }

    fn run_chunked(payload: &[u8], chunk_sizes: &[usize]) -> Vec<ArgStreamEvent> {
        let mut stream = ArgStream::new("call_1", 1);
        let mut events = Vec::new();
        let mut pos = 0;
        let mut ci = 0;
        while pos < payload.len() {
            let sz = chunk_sizes[ci % chunk_sizes.len()].max(1);
            let end = (pos + sz).min(payload.len());
            events.extend(stream.push_bytes(&payload[pos..end]));
            pos = end;
            ci += 1;
        }
        events.extend(stream.finish());
        events
    }

    #[test]
    fn streams_source_lines_before_closing_brace() {
        let mut stream = ArgStream::new("c1", 7);
        let ev1 = stream.push_str(r#"{"id":"orbit","edit":"append","aim":"Show gravity","source":"scene \"Orbit\"\nput sun \"Sun\"\nput earth"#);

        // Metadata was emitted early before source finished or `}` arrived.
        assert!(ev1.iter().any(|e| matches!(
            e,
            ArgStreamEvent::MetaReady { meta, .. }
                if meta.id.as_deref() == Some("orbit")
                && meta.edit == Some(EditMode::Append)
                && meta.aim.as_deref() == Some("Show gravity")
        )));

        // Completed `\n`-terminated lines emitted immediately before `}` arrived.
        let early_lines: Vec<&str> = ev1
            .iter()
            .filter_map(|e| match e {
                ArgStreamEvent::SourceLine { line, .. } => Some(line.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(early_lines, vec![r#"scene "Orbit""#, r#"put sun "Sun""#]);
        assert!(!stream.is_complete());

        // Closing the string + object, then finish() flushes the final unterminated line.
        let ev2 = stream.push_str(r#" \"Earth\""}"#);
        assert!(ev2.is_empty());
        assert!(stream.is_complete());

        let ev3 = stream.finish();
        assert_eq!(
            ev3,
            vec![
                ArgStreamEvent::SourceLine {
                    epoch: StreamEpoch::new("c1", 7),
                    line_no: 3,
                    line: r#"put earth "Earth""#.into(),
                },
                ArgStreamEvent::Complete {
                    epoch: StreamEpoch::new("c1", 7),
                    meta: ArgMeta {
                        id: Some("orbit".into()),
                        edit: Some(EditMode::Append),
                        aim: Some("Show gravity".into()),
                        form: None,
                    },
                    total_lines: 3,
                },
            ]
        );
    }

    #[test]
    fn handles_any_key_order_and_nested_unknown_fields() {
        let payload = br#"{
            "source": "line1\nline2",
            "extra_nested": {"a": [1, -2.5e+3, true, false, null, {"k": "v"}], "empty": {}},
            "form": "board",
            "aim": "check order",
            "edit": "replace",
            "id": "s9"
        }"#;

        for chunk_size in [1usize, 2, 3, 5, 17, payload.len()] {
            let events = run_chunked(payload, &[chunk_size]);
            let (lines, meta, saw_err) = collect_lines_and_meta(&events);
            assert!(!saw_err, "failed at chunk_size={chunk_size}: {events:?}");
            assert_eq!(lines, vec!["line1", "line2"]);
            assert_eq!(
                meta,
                Some(ArgMeta {
                    id: Some("s9".into()),
                    edit: Some(EditMode::Replace),
                    aim: Some("check order".into()),
                    form: Some("board".into()),
                })
            );
        }
    }

    #[test]
    fn handles_split_utf8_cjk_arabic_emoji_and_escapes_including_surrogate_pairs() {
        // Contains literal UTF-8 CJK, Arabic, Emoji, plus JSON escapes:
        // \n, \r\n, \t, \", \\, \/, \b, \f, BMP \u03C0 (π), and surrogate pair \uD83D\uDE00 (😀)
        // plus musical G-clef \uD834\uDD1E (𝄞).
        let payload = concat!(
            r#"{"id":"موجة-🌊","aim":"波形とπ","source":"scene \"日本語 \\ مرحبا 😀\"\r\n"#,
            r#"put a \"tab\there \/ \u03c0 \uD83D\uDE00 \uD834\uDD1E\"\n"#,
            r#"put b \"ctrl\b\fend\""}"#,
        );

        let expected_lines = vec![
            "scene \"日本語 \\ مرحبا 😀\"".to_string(),
            "put a \"tab\there / π 😀 𝄞\"".to_string(),
            "put b \"ctrl\x08\x0Cend\"".to_string(),
        ];

        for chunk_size in [1usize, 2, 3, 4, 7] {
            let events = run_chunked(payload.as_bytes(), &[chunk_size]);
            let (lines, meta, saw_err) = collect_lines_and_meta(&events);
            assert!(!saw_err, "chunk_size={chunk_size} events={events:?}");
            assert_eq!(lines, expected_lines, "chunk_size={chunk_size}");
            assert_eq!(meta.as_ref().and_then(|m| m.id.as_deref()), Some("موجة-🌊"));
            assert_eq!(meta.as_ref().and_then(|m| m.aim.as_deref()), Some("波形とπ"));
        }
    }

    #[test]
    fn round_trip_matches_serde_json_across_random_split_boundaries() {
        let source_text = "scene \"Wave Interference 🌊\"\nput k \"频率=2.5\"\nwrite \"α + β = γ\\n\\t\\\"ok\\\"\"\nbeat wait:bet1\nsay \"مرحبا بالعالم 🚀𝄞\"";
        let obj = serde_json::json!({
            "id": "wave_01",
            "edit": "replace",
            "aim": "Explore superposition & interference",
            "form": "board",
            "source": source_text,
        });
        let raw = serde_json::to_vec(&obj).unwrap();

        // Deterministic xorshift64 pseudo-random chunk splits across 200 seeds.
        for seed in 1u64..=200 {
            let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
            let mut sizes = Vec::new();
            for _ in 0..32 {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                sizes.push(((state % 11) + 1) as usize);
            }
            let events = run_chunked(&raw, &sizes);
            let (lines, meta, saw_err) = collect_lines_and_meta(&events);
            assert!(!saw_err, "seed={seed} events={events:?}");
            let expected: Vec<String> = source_text.lines().map(str::to_string).collect();
            assert_eq!(lines, expected, "seed={seed}");
            let meta = meta.expect("complete event emitted");
            assert_eq!(meta.id.as_deref(), Some("wave_01"));
            assert_eq!(meta.edit, Some(EditMode::Replace));
            assert_eq!(meta.form.as_deref(), Some("board"));
        }
    }

    #[test]
    fn epoch_fencing_isolates_parallel_restarted_and_cancelled_calls() {
        let mut pool = ArgStreamPool::new();
        assert!(pool.begin("call_a", 1));
        assert!(pool.begin("call_b", 1));
        assert_eq!(pool.active_count(), 2);

        // Stale seq cannot overwrite active call.
        assert!(!pool.begin("call_a", 1));

        // Interleave parallel calls.
        let ev_a1 = pool.push_str("call_a", 1, r#"{"id":"a","source":"a1\n"#);
        let ev_b1 = pool.push_str("call_b", 1, r#"{"id":"b","source":"b1\n"#);
        assert!(ev_a1.iter().any(|e| matches!(e, ArgStreamEvent::SourceLine { line, .. } if line == "a1")));
        assert!(ev_b1.iter().any(|e| matches!(e, ArgStreamEvent::SourceLine { line, .. } if line == "b1")));

        // Restart call_a with seq=2; late chunks for seq=1 must be fenced out.
        assert!(pool.begin("call_a", 2));
        assert!(pool.push_str("call_a", 1, r#"STALE\n"}"#).is_empty());
        assert!(pool.finish("call_a", 1).is_empty());

        // New seq=2 streams cleanly.
        let ev_a2 = pool.push_str("call_a", 2, r#"{"id":"a2","source":"fresh\n"}"#);
        assert!(ev_a2.iter().any(|e| matches!(e, ArgStreamEvent::SourceLine { line, .. } if line == "fresh")));
        let fin_a2 = pool.finish("call_a", 2);
        assert!(fin_a2.iter().any(|e| matches!(e, ArgStreamEvent::Complete { total_lines: 1, .. })));

        // Cancel call_b seq=1; subsequent pushes and finish are fenced out.
        assert!(pool.cancel("call_b", 1));
        assert!(!pool.is_active("call_b", 1));
        assert!(pool.push_str("call_b", 1, r#"late\n"}"#).is_empty());
        assert!(pool.finish("call_b", 1).is_empty());
        assert!(!pool.begin("call_b", 1));
        assert_eq!(pool.active_count(), 0);
    }

    #[test]
    fn hostile_and_malformed_inputs_never_panic_and_return_structured_errors() {
        let bad_cases: &[(&[u8], ArgStreamErrorKind)] = &[
            (b"[]", ArgStreamErrorKind::UnexpectedToken),
            (b"{", ArgStreamErrorKind::UnexpectedEof),
            (b"{\"source\":\"abc", ArgStreamErrorKind::UnexpectedEof),
            (b"{\"source\":\"a\\qb\"}", ArgStreamErrorKind::InvalidEscape),
            (b"{\"source\":\"\\u123\"}", ArgStreamErrorKind::InvalidEscape),
            (b"{\"source\":\"\\uD83D\"}", ArgStreamErrorKind::InvalidSurrogatePair),
            (b"{\"source\":\"\\uD83Dabc\"}", ArgStreamErrorKind::InvalidSurrogatePair),
            (b"{\"source\":\"\\uD83D\\u0041\"}", ArgStreamErrorKind::InvalidSurrogatePair),
            (b"{\"source\":\"\\uDE00\"}", ArgStreamErrorKind::InvalidSurrogatePair),
            (b"{\"source\":\"raw\nnewline\"}", ArgStreamErrorKind::InvalidControlChar),
            (b"{\"source\":123}", ArgStreamErrorKind::WrongFieldType),
            (b"{\"edit\":\"explode\"}", ArgStreamErrorKind::WrongFieldType),
            (b"{\"id\":\"a\",\"id\":\"b\"}", ArgStreamErrorKind::DuplicateKey),
            (b"{\"source\":\"ok\"} trailing", ArgStreamErrorKind::TrailingData),
            (b"{\"source\":\"\xFF\xFE\"}", ArgStreamErrorKind::InvalidUtf8),
            (b"{\"source\":\"\xF0\x9F\"}", ArgStreamErrorKind::InvalidUtf8),
            (b"{\"x\":01}", ArgStreamErrorKind::UnexpectedToken),
            (b"{\"x\":1.}", ArgStreamErrorKind::UnexpectedToken),
            (b"{\"x\":true,}", ArgStreamErrorKind::UnexpectedToken),
        ];

        for (payload, expected_kind) in bad_cases {
            for chunk_size in [1usize, 3, payload.len().max(1)] {
                let events = run_chunked(payload, &[chunk_size]);
                let err_kind = events.iter().find_map(|e| match e {
                    ArgStreamEvent::Error { error, .. } => Some(error.kind),
                    _ => None,
                });
                assert_eq!(
                    err_kind,
                    Some(*expected_kind),
                    "payload={:?} chunk_size={chunk_size} events={events:?}",
                    String::from_utf8_lossy(payload)
                );
            }
        }
    }

    #[test]
    fn enforces_depth_and_size_limits_against_hostile_payloads() {
        let mut deep = String::from("{\"x\":");
        deep.push_str(&"[".repeat(80));
        deep.push_str(&"]".repeat(80));
        deep.push('}');
        let events = run_chunked(deep.as_bytes(), &[3]);
        assert!(events.iter().any(|e| matches!(
            e,
            ArgStreamEvent::Error { error, .. } if error.kind == ArgStreamErrorKind::DepthLimitExceeded
        )));

        let mut small = ArgStream::with_limits(StreamEpoch::new("c", 1), 16, 8);
        let evs = small.push_str(r#"{"source":"01234567890123456789"}"#);
        assert!(evs.iter().any(|e| matches!(
            e,
            ArgStreamEvent::Error { error, .. } if error.kind == ArgStreamErrorKind::SizeLimitExceeded
        )));
    }

    #[test]
    fn exhaustive_two_way_split_across_surrogates_and_multibyte_utf8() {
        let payload = concat!(
            r#"{"id":"a","edit":null,"aim":null,"form":null,"source":"😀\uD83D\uDE00"#,
            "日本語مرحبا",
            r#"\nline2\n"}"#
        )
        .as_bytes();

        for split in 0..=payload.len() {
            let mut stream = ArgStream::new("split", split as u64);
            let mut events = stream.push_bytes(&payload[..split]);
            events.extend(stream.push_bytes(&payload[split..]));
            events.extend(stream.finish());
            let (lines, meta, saw_err) = collect_lines_and_meta(&events);
            assert!(!saw_err, "split={split} events={events:?}");
            assert_eq!(lines, vec!["😀😀日本語مرحبا", "line2"], "split={split}");
            assert_eq!(meta.as_ref().and_then(|m| m.id.as_deref()), Some("a"));
            assert_eq!(meta.as_ref().and_then(|m| m.edit), None);
        }
    }

    #[test]
    fn empty_source_and_trailing_newline_do_not_emit_phantom_lines() {
        let ev_empty = run_chunked(br#"{"source":""}"#, &[2]);
        let (lines_empty, meta_empty, err_empty) = collect_lines_and_meta(&ev_empty);
        assert!(!err_empty);
        assert!(meta_empty.is_some());
        assert!(lines_empty.is_empty());

        let ev_nl = run_chunked(br#"{"source":"a\nb\n"}"#, &[1]);
        let (lines_nl, meta_nl, err_nl) = collect_lines_and_meta(&ev_nl);
        assert!(!err_nl);
        assert!(meta_nl.is_some());
        assert_eq!(lines_nl, vec!["a", "b"]);
    }

    #[test]
    fn hostile_random_byte_fuzz_never_panics() {
        for seed in 1u64..=300 {
            let mut st = seed.wrapping_mul(0xD1B5_4A32_D192_ED03) | 1;
            let len = (st % 96) as usize;
            let mut buf = Vec::with_capacity(len);
            for _ in 0..len {
                st ^= st << 13;
                st ^= st >> 7;
                st ^= st << 17;
                // Bias half toward JSON-ish characters, half raw arbitrary bytes.
                let b = if (st & 1) == 0 {
                    const ALPHA: &[u8] = b"{}[]\":,\\untrfal01239-.e+ \n\t\x00\xF0\x9F\x98\x80D83DE00";
                    ALPHA[((st >> 8) as usize) % ALPHA.len()]
                } else {
                    (st >> 8) as u8
                };
                buf.push(b);
            }
            let _events = run_chunked(&buf, &[1, 3, 2, 5]);
        }
    }
}
