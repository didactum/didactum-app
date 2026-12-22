//! Tolerant streaming JSON + HTML outline scanner for live tool-call progress.
//!
//! Extracts only non-spoilery structure (tool kind, title, headings / slide titles, item count)
//! from partial JSON argument streams so the learner sees progress from the first second without
//! ever failing a turn on malformed input or leaking quiz questions/answers.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use protocol::TutorStreamEvent;

const MAX_OUTLINE_LINES: usize = 12;
const MAX_LINE_CHARS: usize = 80;
const MAX_KEY_CHARS: usize = 64;
const MAX_VALUE_CHARS: usize = 256;
const UNKNOWN_TOOL_THRESHOLD_BYTES: usize = 64;
const EMIT_THROTTLE: Duration = Duration::from_millis(250);

/// Structural progress extracted so far from a streaming tool call.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Sketch {
    pub kind: Option<String>,
    pub title: Option<String>,
    pub outline: Vec<String>,
    pub items: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Container {
    Object,
    Array,
}

#[derive(Debug, Clone)]
struct Frame {
    container: Container,
    key: String,
    last_string: String,
    expecting_value: bool,
    cell_type: Option<String>,
    pending_cell_heading: Option<String>,
}

impl Frame {
    fn new(container: Container) -> Self {
        Self {
            container,
            key: String::new(),
            last_string: String::new(),
            expecting_value: false,
            cell_type: None,
            pending_cell_heading: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EscapeState {
    None,
    Backslash,
    Unicode { digits: u8, value: u16 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StringMode {
    Key,
    ToolName,
    Kind,
    Title,
    HtmlBody,
    OutlineTitle,
    CellType,
    CellText,
    Skip,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HtmlState {
    Normal,
    TagName,
    TagAttrName,
    TagAttrEq { is_data_title: bool },
    TagAttrVal { quote: char, is_data_title: bool },
    TagAttrUnquoted,
}

#[derive(Debug, Default)]
struct EntityDecoder {
    in_entity: bool,
    buf: String,
}

impl EntityDecoder {
    fn reset(&mut self) {
        self.in_entity = false;
        self.buf.clear();
    }

    fn push_char(&mut self, ch: char, out: &mut String, max_len: usize) {
        if self.in_entity {
            if ch == ';' {
                let decoded = match self.buf.as_str() {
                    "amp" => Some('&'),
                    "lt" => Some('<'),
                    "gt" => Some('>'),
                    "quot" => Some('"'),
                    "#39" => Some('\''),
                    "nbsp" => Some(' '),
                    _ => None,
                };
                if let Some(c) = decoded {
                    push_capped(out, c, max_len);
                } else {
                    push_capped(out, '&', max_len);
                    for ec in self.buf.chars() {
                        push_capped(out, ec, max_len);
                    }
                    push_capped(out, ';', max_len);
                }
                self.buf.clear();
                self.in_entity = false;
                return;
            }
            if self.buf.len() < 8 && (ch.is_ascii_alphanumeric() || ch == '#') {
                self.buf.push(ch);
                return;
            }
            // Not a recognized entity: flush raw text and reprocess `ch`.
            push_capped(out, '&', max_len);
            for ec in self.buf.chars() {
                push_capped(out, ec, max_len);
            }
            self.buf.clear();
            self.in_entity = false;
        }
        if ch == '&' {
            self.in_entity = true;
            self.buf.clear();
        } else {
            push_capped(out, ch, max_len);
        }
    }

    fn finish(&mut self, out: &mut String, max_len: usize) {
        if self.in_entity {
            push_capped(out, '&', max_len);
            for ec in self.buf.chars() {
                push_capped(out, ec, max_len);
            }
            self.buf.clear();
            self.in_entity = false;
        }
    }
}

#[derive(Debug)]
struct HeadingReader {
    state: HtmlState,
    tag_name: String,
    attr_name: String,
    attr_val: String,
    opening_heading: bool,
    in_heading: bool,
    heading_buf: String,
    entity: EntityDecoder,
}

impl Default for HeadingReader {
    fn default() -> Self {
        Self {
            state: HtmlState::Normal,
            tag_name: String::new(),
            attr_name: String::new(),
            attr_val: String::new(),
            opening_heading: false,
            in_heading: false,
            heading_buf: String::new(),
            entity: EntityDecoder::default(),
        }
    }
}

impl HeadingReader {
    fn reset(&mut self) {
        self.state = HtmlState::Normal;
        self.tag_name.clear();
        self.attr_name.clear();
        self.attr_val.clear();
        self.opening_heading = false;
        self.in_heading = false;
        self.heading_buf.clear();
        self.entity.reset();
    }

    fn push_char(&mut self, ch: char, mut on_line: impl FnMut(&str)) {
        match self.state {
            HtmlState::Normal => {
                if ch == '<' {
                    if self.in_heading {
                        self.entity.finish(&mut self.heading_buf, MAX_VALUE_CHARS);
                    }
                    self.tag_name.clear();
                    self.opening_heading = false;
                    self.state = HtmlState::TagName;
                } else if self.in_heading {
                    self.entity.push_char(ch, &mut self.heading_buf, MAX_VALUE_CHARS);
                }
            }
            HtmlState::TagName => {
                if ch == '>' || ch.is_whitespace() {
                    let is_open_h = self.tag_name.eq_ignore_ascii_case("h1")
                        || self.tag_name.eq_ignore_ascii_case("h2")
                        || self.tag_name.eq_ignore_ascii_case("h3");
                    let is_close_h = self.tag_name.eq_ignore_ascii_case("/h1")
                        || self.tag_name.eq_ignore_ascii_case("/h2")
                        || self.tag_name.eq_ignore_ascii_case("/h3");
                    if is_open_h {
                        self.opening_heading = true;
                    } else if is_close_h && self.in_heading {
                        self.entity.finish(&mut self.heading_buf, MAX_VALUE_CHARS);
                        let line = std::mem::take(&mut self.heading_buf);
                        self.in_heading = false;
                        on_line(&line);
                    }
                    if ch == '>' {
                        self.finish_tag();
                    } else {
                        self.attr_name.clear();
                        self.state = HtmlState::TagAttrName;
                    }
                } else if self.tag_name.len() < 16 {
                    self.tag_name.push(ch);
                }
            }
            HtmlState::TagAttrName => {
                if ch == '>' {
                    self.finish_tag();
                } else if ch.is_whitespace() {
                    self.attr_name.clear();
                } else if ch == '=' {
                    let is_data_title = self.attr_name.eq_ignore_ascii_case("data-title");
                    self.state = HtmlState::TagAttrEq { is_data_title };
                } else if self.attr_name.len() < 32 {
                    self.attr_name.push(ch);
                }
            }
            HtmlState::TagAttrEq { is_data_title } => {
                if ch.is_whitespace() {
                    return;
                }
                if ch == '"' || ch == '\'' {
                    self.attr_val.clear();
                    self.entity.reset();
                    self.state = HtmlState::TagAttrVal { quote: ch, is_data_title };
                } else if ch == '>' {
                    self.finish_tag();
                } else {
                    self.state = HtmlState::TagAttrUnquoted;
                }
            }
            HtmlState::TagAttrVal { quote, is_data_title } => {
                if ch == quote {
                    if is_data_title {
                        self.entity.finish(&mut self.attr_val, MAX_VALUE_CHARS);
                        let line = std::mem::take(&mut self.attr_val);
                        on_line(&line);
                    }
                    self.attr_name.clear();
                    self.state = HtmlState::TagAttrName;
                } else if is_data_title {
                    self.entity.push_char(ch, &mut self.attr_val, MAX_VALUE_CHARS);
                }
            }
            HtmlState::TagAttrUnquoted => {
                if ch == '>' {
                    self.finish_tag();
                } else if ch.is_whitespace() {
                    self.attr_name.clear();
                    self.state = HtmlState::TagAttrName;
                }
            }
        }
    }

    fn finish_tag(&mut self) {
        if self.opening_heading {
            self.in_heading = true;
            self.heading_buf.clear();
            self.entity.reset();
            self.opening_heading = false;
        }
        self.state = HtmlState::Normal;
    }
}

fn push_capped(buf: &mut String, ch: char, max_chars: usize) {
    if buf.len() < max_chars * 4 && buf.chars().count() < max_chars {
        buf.push(ch);
    }
}

fn clean_line(raw: &str) -> String {
    let mut out = String::new();
    let mut pending_space = false;
    let mut count = 0usize;
    let mut truncated = false;

    for ch in raw.chars() {
        if ch.is_whitespace() {
            if !out.is_empty() {
                pending_space = true;
            }
            continue;
        }
        if ch.is_control() {
            continue;
        }
        if pending_space {
            if count >= MAX_LINE_CHARS {
                truncated = true;
                break;
            }
            out.push(' ');
            count += 1;
            pending_space = false;
        }
        if count >= MAX_LINE_CHARS {
            truncated = true;
            break;
        }
        out.push(ch);
        count += 1;
    }

    if truncated {
        // Cut to 80 chars total ending with `…`.
        let mut cut = String::new();
        for ch in out.chars().take(MAX_LINE_CHARS - 1) {
            cut.push(ch);
        }
        let trimmed = cut.trim_end().to_string();
        return format!("{trimmed}…");
    }

    out
}

/// Incremental, non-failing JSON + HTML sketch scanner.
pub struct SketchScanner {
    base: u32,
    sketch: Sketch,
    tool: Option<String>,
    stack: Vec<Frame>,
    in_string: bool,
    escape: EscapeState,
    string_mode: StringMode,
    string_buf: String,
    heading: HeadingReader,
}

impl SketchScanner {
    /// `base == 0` for a bare argument object (`{"title":…}`),
    /// `base == 1` for a wrapped tool call (`{"name":…,"arguments":{…}}`).
    pub fn new(base: u32) -> Self {
        Self {
            base,
            sketch: Sketch::default(),
            tool: None,
            stack: Vec::new(),
            in_string: false,
            escape: EscapeState::None,
            string_mode: StringMode::Skip,
            string_buf: String::new(),
            heading: HeadingReader::default(),
        }
    }

    pub fn sketch(&self) -> &Sketch {
        &self.sketch
    }

    pub fn tool(&self) -> Option<&str> {
        self.tool.as_deref()
    }

    fn key_at(&self, depth_1based: u32) -> &str {
        let idx = depth_1based.checked_sub(1).map(|i| i as usize);
        idx.and_then(|i| self.stack.get(i))
            .map(|f| f.key.as_str())
            .unwrap_or("")
    }

    fn push_outline(&mut self, raw: &str) -> bool {
        if self.sketch.outline.len() >= MAX_OUTLINE_LINES {
            return false;
        }
        let cleaned = clean_line(raw);
        if cleaned.is_empty() {
            return false;
        }
        if self.sketch.title.as_deref() == Some(cleaned.as_str()) {
            return false;
        }
        if self.sketch.outline.last().map(String::as_str) == Some(cleaned.as_str()) {
            return false;
        }
        self.sketch.outline.push(cleaned);
        true
    }

    fn start_string(&mut self) {
        self.in_string = true;
        self.escape = EscapeState::None;
        self.string_buf.clear();

        let depth = self.stack.len() as u32;
        let d = self.base + 1;
        let top = self.stack.last();
        let is_object_key = matches!(
            top,
            Some(Frame {
                container: Container::Object,
                expecting_value: false,
                ..
            })
        );

        if is_object_key {
            self.string_mode = StringMode::Key;
            return;
        }

        let is_object_val = matches!(
            top,
            Some(Frame {
                container: Container::Object,
                expecting_value: true,
                ..
            })
        );
        if !is_object_val {
            self.string_mode = StringMode::Skip;
            return;
        }

        if self.base == 1 && depth == 1 && self.key_at(1) == "name" && self.tool.is_none() {
            self.string_mode = StringMode::ToolName;
            return;
        }

        if depth == d {
            match self.key_at(d) {
                "title" | "goal" if self.sketch.title.is_none() => {
                    self.string_mode = StringMode::Title;
                    return;
                }
                "kind" if self.sketch.kind.is_none() => {
                    self.string_mode = StringMode::Kind;
                    return;
                }
                "html" | "content" | "body" | "source" => {
                    self.heading.reset();
                    self.string_mode = StringMode::HtmlBody;
                    return;
                }
                _ => {}
            }
        }

        if depth == d + 2 {
            let key1 = self.key_at(d);
            let key3 = self.key_at(d + 2);
            if matches!(key1, "slides" | "sections" | "steps") && key3 == "title" {
                self.string_mode = StringMode::OutlineTitle;
                return;
            }
            if key1 == "cells" {
                match key3 {
                    "type" => {
                        self.string_mode = StringMode::CellType;
                        return;
                    }
                    "text" => {
                        self.string_mode = StringMode::CellText;
                        return;
                    }
                    _ => {}
                }
            }
        }

        self.string_mode = StringMode::Skip;
    }

    fn emit_string_char(&mut self, ch: char, changed: &mut bool) {
        match self.string_mode {
            StringMode::Key | StringMode::ToolName | StringMode::Kind | StringMode::CellType => {
                push_capped(&mut self.string_buf, ch, MAX_KEY_CHARS);
            }
            StringMode::Title | StringMode::OutlineTitle | StringMode::CellText => {
                push_capped(&mut self.string_buf, ch, MAX_VALUE_CHARS);
            }
            StringMode::HtmlBody => {
                let mut completed = Vec::new();
                self.heading.push_char(ch, |line| {
                    completed.push(line.to_string());
                });
                for line in completed {
                    if self.push_outline(&line) {
                        *changed = true;
                    }
                }
            }
            StringMode::Skip => {}
        }
    }

    fn finish_string(&mut self, changed: &mut bool) {
        self.in_string = false;
        self.escape = EscapeState::None;
        let text = std::mem::take(&mut self.string_buf);
        match self.string_mode {
            StringMode::Key => {
                if let Some(frame) = self.stack.last_mut() {
                    frame.last_string = text;
                }
            }
            StringMode::ToolName => {
                let cleaned = clean_line(&text);
                if !cleaned.is_empty() && self.tool.is_none() {
                    self.tool = Some(cleaned);
                    *changed = true;
                }
            }
            StringMode::Kind => {
                let cleaned = clean_line(&text);
                if !cleaned.is_empty() && self.sketch.kind.is_none() {
                    self.sketch.kind = Some(cleaned);
                    *changed = true;
                }
            }
            StringMode::Title => {
                let cleaned = clean_line(&text);
                if !cleaned.is_empty() && self.sketch.title.is_none() {
                    self.sketch.title = Some(cleaned);
                    *changed = true;
                }
            }
            StringMode::OutlineTitle => {
                if self.push_outline(&text) {
                    *changed = true;
                }
            }
            StringMode::CellType => {
                let cleaned = clean_line(&text).to_ascii_lowercase();
                let pending = if let Some(frame) = self.stack.last_mut() {
                    frame.cell_type = Some(cleaned.clone());
                    frame.pending_cell_heading.take()
                } else {
                    None
                };
                if matches!(cleaned.as_str(), "worked" | "code") {
                    if let Some(heading) = pending {
                        if self.push_outline(&heading) {
                            *changed = true;
                        }
                    }
                }
            }
            StringMode::CellText => {
                let cell_type = self.stack.last().and_then(|f| f.cell_type.clone());
                match cell_type.as_deref() {
                    Some("worked" | "code") => {
                        if self.push_outline(&text) {
                            *changed = true;
                        }
                    }
                    None => {
                        if let Some(frame) = self.stack.last_mut() {
                            frame.pending_cell_heading = Some(text);
                        }
                    }
                    _ => {}
                }
            }
            StringMode::HtmlBody | StringMode::Skip => {}
        }
        self.string_mode = StringMode::Skip;
    }

    /// Feeds a chunk of partial JSON. Returns `true` when the sketch or tool name changed.
    pub fn push(&mut self, chunk: &str) -> bool {
        let mut changed = false;
        for ch in chunk.chars() {
            if self.in_string {
                match self.escape {
                    EscapeState::None => match ch {
                        '\\' => self.escape = EscapeState::Backslash,
                        '"' => self.finish_string(&mut changed),
                        c => self.emit_string_char(c, &mut changed),
                    },
                    EscapeState::Backslash => {
                        self.escape = EscapeState::None;
                        match ch {
                            '"' => self.emit_string_char('"', &mut changed),
                            '\\' => self.emit_string_char('\\', &mut changed),
                            '/' => self.emit_string_char('/', &mut changed),
                            'b' => self.emit_string_char('\x08', &mut changed),
                            'f' => self.emit_string_char('\x0c', &mut changed),
                            'n' => self.emit_string_char('\n', &mut changed),
                            'r' => self.emit_string_char('\r', &mut changed),
                            't' => self.emit_string_char('\t', &mut changed),
                            'u' => {
                                self.escape = EscapeState::Unicode { digits: 0, value: 0 };
                            }
                            other => self.emit_string_char(other, &mut changed),
                        }
                    }
                    EscapeState::Unicode { digits, value } => {
                        if let Some(hex) = ch.to_digit(16) {
                            let next_val = (value << 4) | (hex as u16);
                            let next_digits = digits + 1;
                            if next_digits == 4 {
                                self.escape = EscapeState::None;
                                // Surrogates (0xD800..=0xDFFF) yield None and are dropped.
                                if let Some(scalar) = char::from_u32(next_val as u32) {
                                    self.emit_string_char(scalar, &mut changed);
                                }
                            } else {
                                self.escape = EscapeState::Unicode {
                                    digits: next_digits,
                                    value: next_val,
                                };
                            }
                        } else {
                            // Tolerate malformed \u escape without failing.
                            self.escape = EscapeState::None;
                            if ch == '"' {
                                self.finish_string(&mut changed);
                            } else if ch == '\\' {
                                self.escape = EscapeState::Backslash;
                            } else {
                                self.emit_string_char(ch, &mut changed);
                            }
                        }
                    }
                }
                continue;
            }

            match ch {
                '"' => self.start_string(),
                ':' => {
                    if let Some(frame) = self.stack.last_mut() {
                        if frame.container == Container::Object {
                            frame.key = std::mem::take(&mut frame.last_string);
                            frame.expecting_value = true;
                        }
                    }
                }
                ',' => {
                    if let Some(frame) = self.stack.last_mut() {
                        if frame.container == Container::Object {
                            frame.expecting_value = false;
                            frame.key.clear();
                            frame.last_string.clear();
                        }
                    }
                }
                '{' => {
                    let depth = self.stack.len() as u32;
                    let d = self.base + 1;
                    if depth == d + 1
                        && matches!(
                            self.stack.last(),
                            Some(Frame {
                                container: Container::Array,
                                ..
                            })
                        )
                        && matches!(
                            self.key_at(d),
                            "questions" | "cards" | "slides" | "items" | "cells" | "sections" | "steps"
                        )
                    {
                        self.sketch.items = self.sketch.items.saturating_add(1);
                        changed = true;
                    }
                    self.stack.push(Frame::new(Container::Object));
                }
                '[' => {
                    self.stack.push(Frame::new(Container::Array));
                }
                '}' | ']' => {
                    self.stack.pop();
                }
                _ => {}
            }
        }
        changed
    }
}

struct DraftEntry {
    scanner: SketchScanner,
    bytes_seen: usize,
    emitted_once: bool,
    dirty: bool,
    last_emit: Option<Instant>,
}

/// Tracks active streaming drafts per `draft_id` and emits throttled `TutorStreamEvent::Drafting`
/// updates as structure becomes known.
#[derive(Default)]
pub struct DraftTracker {
    entries: HashMap<String, DraftEntry>,
}

impl DraftTracker {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(
        &mut self,
        conversation_id: &str,
        draft_id: &str,
        tool: &str,
        base: u32,
        chunk: &str,
    ) -> Option<TutorStreamEvent> {
        let entry = self
            .entries
            .entry(draft_id.to_string())
            .or_insert_with(|| DraftEntry {
                scanner: SketchScanner::new(base),
                bytes_seen: 0,
                emitted_once: false,
                dirty: false,
                last_emit: None,
            });

        entry.bytes_seen = entry.bytes_seen.saturating_add(chunk.len());
        if entry.scanner.push(chunk) {
            entry.dirty = true;
        }

        let resolved_tool = if !tool.is_empty() {
            Some(tool)
        } else {
            entry.scanner.tool()
        };

        if !entry.emitted_once {
            if base == 1 && resolved_tool.is_none() && entry.bytes_seen < UNKNOWN_TOOL_THRESHOLD_BYTES {
                return None;
            }
            let tool_name = resolved_tool.unwrap_or("working").to_string();
            entry.emitted_once = true;
            entry.dirty = false;
            entry.last_emit = Some(Instant::now());
            let sk = entry.scanner.sketch();
            return Some(TutorStreamEvent::Drafting {
                conversation_id: conversation_id.to_string(),
                draft_id: draft_id.to_string(),
                tool: tool_name,
                kind: sk.kind.clone(),
                title: sk.title.clone(),
                outline: sk.outline.clone(),
                items: sk.items,
            });
        }

        if entry.dirty && entry.last_emit.is_none_or(|t| t.elapsed() >= EMIT_THROTTLE) {
            let tool_name = resolved_tool.unwrap_or("working").to_string();
            entry.dirty = false;
            entry.last_emit = Some(Instant::now());
            let sk = entry.scanner.sketch();
            return Some(TutorStreamEvent::Drafting {
                conversation_id: conversation_id.to_string(),
                draft_id: draft_id.to_string(),
                tool: tool_name,
                kind: sk.kind.clone(),
                title: sk.title.clone(),
                outline: sk.outline.clone(),
                items: sk.items,
            });
        }

        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_lesson_split_at_every_byte_gives_its_title_and_headings() {
        let payload = concat!(
            r#"{"kind":"lesson","title":"Harmonic\u0020Waves","html":"#,
            r#""<h1>Harmonic Waves</h1>"#,
            r#"<h2><em>Nodes</em> &amp; Antinodes</h2>"#,
            r#"<section data-title=\"Standing &quot;Patterns&quot;\">"#,
            r#"<h3>Energy &nbsp; Transfer &#39;A&#39; &lt; B &gt;</h3>"#,
            r#"<h3>Energy Transfer &#39;A&#39; &lt; B &gt;</h3>"#,
            r#"</section>"}"#
        );

        let mut scanner = SketchScanner::new(0);
        for b in payload.as_bytes() {
            let s = std::str::from_utf8(std::slice::from_ref(b)).expect("ascii byte");
            scanner.push(s);
        }

        let sk = scanner.sketch();
        assert_eq!(sk.kind.as_deref(), Some("lesson"));
        assert_eq!(sk.title.as_deref(), Some("Harmonic Waves"));
        assert_eq!(
            sk.outline,
            vec![
                "Nodes & Antinodes".to_string(),
                "Standing \"Patterns\"".to_string(),
                "Energy Transfer 'A' < B >".to_string(),
            ]
        );
        assert_eq!(sk.items, 0);

        // Also verify base == 1 (<didactum_tool> envelope) + slide titles.
        let wrapped = r#"{"name":"create_slideshow","arguments":{"title":"Optics Deck","slides":[{"title":"Refraction"},{"title":"Snell's Law"}]}}"#;
        let mut wrapped_scanner = SketchScanner::new(1);
        for b in wrapped.as_bytes() {
            let s = std::str::from_utf8(std::slice::from_ref(b)).expect("ascii byte");
            wrapped_scanner.push(s);
        }
        assert_eq!(wrapped_scanner.tool(), Some("create_slideshow"));
        assert_eq!(wrapped_scanner.sketch().title.as_deref(), Some("Optics Deck"));
        assert_eq!(
            wrapped_scanner.sketch().outline,
            vec!["Refraction".to_string(), "Snell's Law".to_string()]
        );
        assert_eq!(wrapped_scanner.sketch().items, 2);
    }

    #[test]
    fn a_quiz_gives_a_count_and_none_of_its_words() {
        let payload = r#"{
            "kind": "quiz",
            "title": "Newton's Laws Check",
            "questions": [
                {
                    "q": "What is the net force on a 2 kg mass accelerating at 3 m/s^2?",
                    "options": ["6 N", "5 N", "1.5 N"],
                    "answer": 0,
                    "explanation": "By F = ma, 2 * 3 equals 6 newtons."
                },
                {
                    "q": "Which law explains why passengers lurch forward during braking?",
                    "options": ["First law of inertia", "Second law", "Third law"],
                    "answer": 0,
                    "explanation": "Inertia resists changes in motion."
                }
            ]
        }"#;

        let mut scanner = SketchScanner::new(0);
        for b in payload.as_bytes() {
            let s = std::str::from_utf8(std::slice::from_ref(b)).expect("ascii byte");
            scanner.push(s);
        }

        let sk = scanner.sketch();
        assert_eq!(sk.title.as_deref(), Some("Newton's Laws Check"));
        assert_eq!(sk.items, 2);
        assert!(sk.outline.is_empty(), "quiz outline must stay empty, got {:?}", sk.outline);

        let serialized = format!("{sk:?}");
        for forbidden in [
            "net force",
            "6 N",
            "F = ma",
            "lurch forward",
            "First law of inertia",
            "Inertia resists",
        ] {
            assert!(
                !serialized.contains(forbidden),
                "quiz sketch leaked {forbidden:?}: {serialized}"
            );
        }
    }

    #[test]
    fn a_streamed_make_notebook_shows_its_kind_and_title_before_it_runs() {
        // Stream a partial (unclosed) `make` notebook tool call through DraftTracker.
        let mut tracker = DraftTracker::new();
        let partial = concat!(
            r#"{"kind":"notebook","title":"Completing the Square","cells":["#,
            r#"{"id":"c1","type":"worked","text":"Worked: x^2 + 6x = 7","steps":["Add 9 to both sides"]},"#,
            r#"{"id":"c2","type":"try","text":"Solve x^2 + 4x = 5","answer":"1","why":"Add 4 to both sides"},"#,
            r#"{"id":"c3","text":"Quadratic solver","type":"code","code":"def solve(): pass""#
        );
        let ev = tracker
            .push("conv-nb", "t1-c0", "make", 0, partial)
            .expect("initial drafting event emitted before tool runs");
        match ev {
            TutorStreamEvent::Drafting {
                tool,
                kind,
                title,
                outline,
                items,
                ..
            } => {
                assert_eq!(tool, "make");
                assert_eq!(kind.as_deref(), Some("notebook"));
                assert_eq!(title.as_deref(), Some("Completing the Square"));
                assert_eq!(
                    outline,
                    vec![
                        "Worked: x^2 + 6x = 7".to_string(),
                        "Quadratic solver".to_string(),
                    ]
                );
                assert_eq!(items, 3);
                // Try-cell prompt/answer must never leak into the outline.
                let outline_joined = outline.join(" | ");
                assert!(!outline_joined.contains("Solve x^2 + 4x = 5"));
                assert!(!outline_joined.contains("Add 4"));
            }
            other => panic!("expected Drafting event, got {other:?}"),
        }

        // Also verify `make` cheatsheet (`sections`) and `plan` (`goal` + `steps`) in wrapped base=1 form.
        let cheatsheet = r#"{"name":"make","arguments":{"kind":"cheatsheet","title":"Derivatives","sections":[{"title":"Core Rules","items":[{"term":"Power","text":"nx^{n-1}"}]},{"title":"Chain Rule""#;
        let mut cs_scanner = SketchScanner::new(1);
        for b in cheatsheet.as_bytes() {
            cs_scanner.push(std::str::from_utf8(std::slice::from_ref(b)).unwrap());
        }
        assert_eq!(cs_scanner.tool(), Some("make"));
        assert_eq!(cs_scanner.sketch().kind.as_deref(), Some("cheatsheet"));
        assert_eq!(cs_scanner.sketch().title.as_deref(), Some("Derivatives"));
        assert_eq!(
            cs_scanner.sketch().outline,
            vec!["Core Rules".to_string(), "Chain Rule".to_string()]
        );
        assert_eq!(cs_scanner.sketch().items, 2);

        let plan = r#"{"name":"plan","arguments":{"goal":"Master recursion in Python","steps":[{"purpose":"explore","kind":"board","title":"Russian dolls"},{"purpose":"explain","kind":"notebook","title":"Base case & stack"}]}}"#;
        let mut plan_scanner = SketchScanner::new(1);
        for b in plan.as_bytes() {
            plan_scanner.push(std::str::from_utf8(std::slice::from_ref(b)).unwrap());
        }
        assert_eq!(plan_scanner.tool(), Some("plan"));
        assert_eq!(plan_scanner.sketch().kind, None);
        assert_eq!(
            plan_scanner.sketch().title.as_deref(),
            Some("Master recursion in Python")
        );
        assert_eq!(
            plan_scanner.sketch().outline,
            vec!["Russian dolls".to_string(), "Base case & stack".to_string()]
        );
        assert_eq!(plan_scanner.sketch().items, 2);
    }
}
