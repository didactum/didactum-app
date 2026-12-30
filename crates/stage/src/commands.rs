//! Typed, reversible edits of a stage. Applying a command yields its inverse, so every change is
//! auditable and can be undone and redone exactly.
use std::collections::VecDeque;
use std::fmt;

use render::motion::Camera3D;
use serde::{Deserialize, Serialize};

use crate::api::{MAX_SOURCE_BYTES, MAX_SOURCE_LINES};
use crate::doc::{FormBlock, StageDoc};
use crate::registry::registry;

/// Commands kept for undo, and the most memory they may hold together.
pub const HISTORY_LIMIT: usize = 64;
pub const HISTORY_BYTES: usize = 512 * 1024;
const BATCH_LIMIT: usize = 256;
const BATCH_DEPTH: usize = 4;
const EXPLAINER: &str = "explainer";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "command", content = "args", rename_all = "snake_case")]
pub enum StageCommand {
    /// Adds a form at `at`, or at the end.
    AddForm {
        form: FormBlock,
        #[serde(default)]
        at: Option<usize>,
    },
    /// Replaces a form's lines, and its header arguments when given.
    UpdateForm {
        id: String,
        #[serde(default)]
        args: Option<String>,
        source: String,
    },
    RemoveForm {
        id: String,
    },
    /// Moves a form to position `to`.
    ReorderForm {
        id: String,
        to: usize,
    },
    /// Writes an explainer: replaces the one called `id`, or adds it.
    ApplyExplainerScript {
        id: String,
        script: String,
    },
    /// Turns an explainer's 3D view; `None` goes back to the usual one.
    #[serde(rename = "set_camera_3d")]
    SetCamera3D {
        id: String,
        camera: Option<Camera3D>,
    },
    /// All of these or none.
    Batch(Vec<StageCommand>),
}

impl StageCommand {
    /// One line for a history listing.
    pub fn summary(&self) -> String {
        match self {
            Self::AddForm { form, .. } => format!("add {} \"{}\"", form.form, form.id),
            Self::UpdateForm { id, .. } => format!("update \"{id}\""),
            Self::RemoveForm { id } => format!("remove \"{id}\""),
            Self::ReorderForm { id, to } => format!("move \"{id}\" to {to}"),
            Self::ApplyExplainerScript { id, .. } => format!("write explainer \"{id}\""),
            Self::SetCamera3D { id, .. } => format!("turn the view of \"{id}\""),
            Self::Batch(all) => match all.as_slice() {
                [one] => one.summary(),
                [first, .., last] => format!("{} changes: {} … {}", all.len(), first.summary(), last.summary()),
                [] => "no change".into(),
            },
        }
    }

    fn bytes(&self) -> usize {
        match self {
            Self::AddForm { form, .. } => form.source.len() + form.args.len() + form.id.len() + 32,
            Self::UpdateForm { id, args, source } => id.len() + source.len() + args.as_ref().map_or(0, String::len),
            Self::ApplyExplainerScript { id, script } => id.len() + script.len(),
            Self::Batch(all) => all.iter().map(Self::bytes).sum(),
            _ => 32,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommandError {
    UnknownForm(String),
    NoSuchForm(String),
    DuplicateId(String),
    NotAnExplainer(String),
    Invalid(String),
    NothingToUndo,
    NothingToRedo,
}

impl fmt::Display for CommandError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownForm(form) => write!(f, "No form is called \"{form}\"."),
            Self::NoSuchForm(id) => write!(f, "This stage has nothing called \"{id}\"."),
            Self::DuplicateId(id) => write!(f, "This stage already has a \"{id}\"."),
            Self::NotAnExplainer(id) => write!(f, "\"{id}\" is not an explainer."),
            Self::Invalid(why) => f.write_str(why),
            Self::NothingToUndo => f.write_str("Nothing to undo."),
            Self::NothingToRedo => f.write_str("Nothing to redo."),
        }
    }
}

impl std::error::Error for CommandError {}

fn invalid(why: impl Into<String>) -> CommandError {
    CommandError::Invalid(why.into())
}

fn position(doc: &StageDoc, id: &str) -> Result<usize, CommandError> {
    doc.position(id).ok_or_else(|| CommandError::NoSuchForm(id.into()))
}

fn explainer_lines<'a>(doc: &'a StageDoc, id: &str) -> Result<&'a FormBlock, CommandError> {
    let block = &doc.forms[position(doc, id)?];
    if block.form == EXPLAINER {
        Ok(block)
    } else {
        Err(CommandError::NotAnExplainer(id.into()))
    }
}

/// Lines as a block body: no blank lines before the first or after the last.
fn trimmed<'a>(lines: impl Iterator<Item = &'a str>) -> String {
    let kept: Vec<&str> = lines.skip_while(|l| l.trim().is_empty()).collect();
    kept.join("\n").trim_end().to_string()
}

/// A script as a block body: no fences and no headers of its own.
fn body(script: &str) -> String {
    trimmed(script.lines().filter(|l| !l.trim_start().starts_with('@') && !l.trim_start().starts_with("```")))
}

/// Does `command` to `doc` and returns the command that takes it back. On an error `doc` may be
/// part-changed; the callers work on a copy.
fn apply(doc: &mut StageDoc, command: &StageCommand, depth: usize) -> Result<StageCommand, CommandError> {
    match command {
        StageCommand::AddForm { form, at } => {
            if form.id.is_empty() || form.id.len() > 96 || form.id.chars().any(char::is_whitespace) {
                return Err(invalid("A form id is one word of at most 96 characters."));
            }
            if doc.position(&form.id).is_some() {
                return Err(CommandError::DuplicateId(form.id.clone()));
            }
            let card = registry().get(&form.form).ok_or_else(|| CommandError::UnknownForm(form.form.clone()))?.card();
            let at = at.unwrap_or(doc.forms.len());
            if at > doc.forms.len() {
                return Err(invalid(format!("There are {} forms; {at} is past the end.", doc.forms.len())));
            }
            doc.forms.insert(at, FormBlock { form: card.id.into(), ..form.clone() });
            Ok(StageCommand::RemoveForm { id: form.id.clone() })
        }
        StageCommand::RemoveForm { id } => {
            let at = position(doc, id)?;
            let form = doc.forms.remove(at);
            Ok(StageCommand::AddForm { form, at: Some(at) })
        }
        StageCommand::UpdateForm { id, args, source } => {
            let at = position(doc, id)?;
            let block = &mut doc.forms[at];
            let inverse = StageCommand::UpdateForm { id: id.clone(), args: Some(block.args.clone()), source: block.source.clone() };
            if let Some(args) = args {
                block.args = args.trim().to_string();
            }
            block.source.clone_from(source);
            Ok(inverse)
        }
        StageCommand::ReorderForm { id, to } => {
            let from = position(doc, id)?;
            if *to >= doc.forms.len() {
                return Err(invalid(format!("Positions run from 0 to {}.", doc.forms.len() - 1)));
            }
            let form = doc.forms.remove(from);
            doc.forms.insert(*to, form);
            Ok(StageCommand::ReorderForm { id: id.clone(), to: from })
        }
        StageCommand::ApplyExplainerScript { id, script } => {
            let source = body(script);
            if source.trim().is_empty() {
                return Err(invalid("An explainer script needs at least one line."));
            }
            let next = if doc.position(id).is_some() {
                explainer_lines(doc, id)?;
                StageCommand::UpdateForm { id: id.clone(), args: None, source }
            } else {
                let form = FormBlock { id: id.clone(), form: EXPLAINER.into(), args: String::new(), source, bare: false };
                StageCommand::AddForm { form, at: None }
            };
            apply(doc, &next, depth)
        }
        StageCommand::SetCamera3D { id, camera } => {
            let is_camera = |l: &str| matches!(l.split_whitespace().next(), Some("camera" | "view"));
            let mut source = trimmed(explainer_lines(doc, id)?.source.lines().filter(|l| !is_camera(l)));
            if let Some(camera) = camera {
                let c = camera.sanitized();
                let lens = if c.perspective { " perspective" } else { "" };
                let turn = format!("camera yaw {} pitch {} zoom {}{lens}", c.yaw, c.pitch, c.zoom);
                source = if source.is_empty() { turn } else { format!("{turn}\n{source}") };
            }
            apply(doc, &StageCommand::UpdateForm { id: id.clone(), args: None, source }, depth)
        }
        StageCommand::Batch(commands) => {
            if depth >= BATCH_DEPTH || commands.len() > BATCH_LIMIT {
                return Err(invalid(format!("A batch holds at most {BATCH_LIMIT} commands, {BATCH_DEPTH} deep.")));
            }
            let mut inverses = commands.iter().map(|c| apply(doc, c, depth + 1)).collect::<Result<Vec<_>, _>>()?;
            inverses.reverse();
            Ok(StageCommand::Batch(inverses))
        }
    }
}

/// A command may only leave a stage that reads back as written and is of a bounded size.
fn check(doc: &StageDoc) -> Result<(), CommandError> {
    let source = doc.to_source();
    if source.len() > MAX_SOURCE_BYTES * 4 || source.lines().count() > MAX_SOURCE_LINES * 4 {
        return Err(invalid("The stage would be too large."));
    }
    if StageDoc::from_source(&source) != *doc {
        let why = "Those lines would not stay inside their form. Keep `@` headers and board verbs out of a form's lines.";
        return Err(invalid(why));
    }
    Ok(())
}

#[derive(Debug, Clone)]
struct Entry {
    seq: u32,
    forward: StageCommand,
    inverse: StageCommand,
}

impl Entry {
    fn bytes(&self) -> usize {
        self.forward.bytes() + self.inverse.bytes()
    }
}

/// One line of the audit trail.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct HistoryEntry {
    pub seq: u32,
    pub summary: String,
    pub command: StageCommand,
    /// Undone, and waiting for redo.
    pub undone: bool,
}

/// What was done to one stage, bounded, newest last.
#[derive(Debug, Clone, Default)]
pub struct CommandHistory {
    done: VecDeque<Entry>,
    undone: Vec<Entry>,
    seq: u32,
}

impl CommandHistory {
    pub fn can_undo(&self) -> bool {
        !self.done.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.undone.is_empty()
    }

    /// Does `command`, all of it or none, and forgets what could have been redone.
    pub fn execute(&mut self, doc: &mut StageDoc, command: StageCommand) -> Result<(), CommandError> {
        let mut next = doc.clone();
        let inverse = apply(&mut next, &command, 0)?;
        check(&next)?;
        *doc = next;
        self.push(command, inverse);
        Ok(())
    }

    /// Returns what was taken back. A failure leaves both the stage and the history as they were.
    pub fn undo(&mut self, doc: &mut StageDoc) -> Result<String, CommandError> {
        let entry = self.done.back().ok_or(CommandError::NothingToUndo)?;
        let mut next = doc.clone();
        apply(&mut next, &entry.inverse, 0)?;
        *doc = next;
        let summary = entry.forward.summary();
        self.undone.extend(self.done.pop_back());
        Ok(summary)
    }

    pub fn redo(&mut self, doc: &mut StageDoc) -> Result<String, CommandError> {
        let entry = self.undone.last().ok_or(CommandError::NothingToRedo)?;
        let mut next = doc.clone();
        apply(&mut next, &entry.forward, 0)?;
        *doc = next;
        let summary = entry.forward.summary();
        self.done.extend(self.undone.pop());
        Ok(summary)
    }

    /// Records a change made by writing lines, as the commands that would have made it.
    pub fn record(&mut self, before: &StageDoc, after: &StageDoc) {
        let same = before.forms.iter().zip(&after.forms).take_while(|(a, b)| a == b).count();
        let removes = before.forms[same..].iter().rev().map(|b| StageCommand::RemoveForm { id: b.id.clone() });
        let adds = after.forms[same..]
            .iter()
            .enumerate()
            .map(|(i, form)| StageCommand::AddForm { form: form.clone(), at: Some(same + i) });
        let commands: Vec<StageCommand> = removes.chain(adds).collect();
        if commands.is_empty() {
            return;
        }
        let forward = StageCommand::Batch(commands);
        let mut replay = before.clone();
        // Past the batch limit there is nothing to replay, and older entries no longer fit.
        match apply(&mut replay, &forward, 0) {
            Ok(inverse) => self.push(forward, inverse),
            Err(_) => *self = Self { seq: self.seq, ..Self::default() },
        }
    }

    /// The newest `limit` entries, oldest first; what was undone comes last, next redo first.
    pub fn entries(&self, limit: usize) -> Vec<HistoryEntry> {
        let line = |e: &Entry, undone| HistoryEntry { seq: e.seq, summary: e.forward.summary(), command: e.forward.clone(), undone };
        let all: Vec<HistoryEntry> =
            self.done.iter().map(|e| line(e, false)).chain(self.undone.iter().rev().map(|e| line(e, true))).collect();
        all[all.len().saturating_sub(limit)..].to_vec()
    }

    fn push(&mut self, forward: StageCommand, inverse: StageCommand) {
        self.undone.clear();
        self.seq += 1;
        self.done.push_back(Entry { seq: self.seq, forward, inverse });
        let mut bytes: usize = self.done.iter().map(Entry::bytes).sum();
        while self.done.len() > HISTORY_LIMIT || (bytes > HISTORY_BYTES && self.done.len() > 1) {
            bytes -= self.done.pop_front().map_or(0, |e| e.bytes());
        }
    }
}
