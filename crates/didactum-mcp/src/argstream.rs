//! `argstream` partial JSON preview compatibility.
//!
//! Thin wrapper over `stage::argstream::ArgStream`: accepts incomplete/truncated JSON tool
//! arguments cleanly (e.g., mid-stream `express` deltas arriving before closing quotes/braces)
//! and extracts complete fields + completed `source` lines WITHOUT committing any side effects
//! to a sheet or database.

use serde::{Deserialize, Serialize};
pub use stage::argstream::{
    ArgMeta, ArgStream, ArgStreamError, ArgStreamErrorKind, ArgStreamEvent, ArgStreamPool,
    StreamEpoch,
};
use stage::{EditMode, Session, StageDelta};

/// Non-committing preview parsed from an incomplete or complete `express` JSON argument buffer.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ArgStreamPreview {
    pub complete_json: bool,
    pub id: Option<String>,
    pub edit: Option<String>,
    pub form: Option<String>,
    /// All fully-terminated lines extracted from `source` so far (or full `source` if JSON ended).
    pub completed_source_lines: Vec<String>,
    /// Any trailing unfinished line inside `source` while streaming.
    pub partial_tail: Option<String>,
}

impl ArgStreamPreview {
    /// Compiles ONLY the completed lines into ephemeral preview `StageDelta`s using a throwaway
    /// `Session`, guaranteeing zero mutation to any live server state.
    pub fn dry_run_deltas(&self) -> Vec<StageDelta> {
        if self.completed_source_lines.is_empty() {
            return Vec::new();
        }
        let preview_id = self.id.clone().unwrap_or_else(|| "preview".to_string());
        let mut temp = Session::new(preview_id);
        let mut script = String::new();
        if let Some(form) = self
            .form
            .as_deref()
            .map(str::trim)
            .filter(|f| !f.is_empty() && !f.eq_ignore_ascii_case("board"))
        {
            let first_non_empty = self
                .completed_source_lines
                .iter()
                .map(|l| l.trim())
                .find(|l| !l.is_empty() && !l.starts_with('#'));
            if !first_non_empty.is_some_and(|l| l.starts_with('@')) {
                script.push('@');
                script.push_str(form);
                script.push('\n');
            }
        }
        for line in &self.completed_source_lines {
            script.push_str(line);
            script.push('\n');
        }
        temp.feed(&script)
    }
}

fn edit_mode_str(mode: EditMode) -> String {
    match mode {
        EditMode::Replace => "replace".to_string(),
        EditMode::Append => "append".to_string(),
        EditMode::Remove => "remove".to_string(),
    }
}

/// Parses a partial or complete JSON object string for `express` arguments in any key order
/// using `stage::argstream::ArgStream`. Never fails on truncated input and never commits side effects.
pub fn parse_argstream_preview(partial_json: &str) -> ArgStreamPreview {
    let mut stream = ArgStream::new("preview", 1);
    let mut events = stream.push_str(partial_json);
    let complete_json = stream.is_complete();
    if complete_json {
        events.extend(stream.finish());
    }

    let mut preview = ArgStreamPreview {
        complete_json,
        id: stream.meta().id.clone(),
        edit: stream.meta().edit.map(edit_mode_str),
        form: stream.meta().form.clone(),
        completed_source_lines: Vec::new(),
        partial_tail: None,
    };

    for ev in events {
        if let ArgStreamEvent::SourceLine { line, .. } = ev {
            preview.completed_source_lines.push(line);
        }
    }

    // If truncated mid-`"source"` string, probe a cloned `ArgStream` with a synthetic escaped
    // newline so `stage::argstream` itself decodes any unfinished tail without side effects.
    if !complete_json && !stream.is_faulted() {
        let mut probe = stream.clone();
        for ev in probe.push_str("\\n") {
            if let ArgStreamEvent::SourceLine { line, .. } = ev {
                if !line.is_empty() {
                    preview.partial_tail = Some(line);
                }
            }
        }
    }

    preview
}
