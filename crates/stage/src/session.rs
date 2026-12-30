//! One stage being written. Form-agnostic: lines in, per-frame op deltas out.
use crate::commands::{CommandError, CommandHistory, StageCommand};
use crate::doc::StageDoc;
use crate::form::{Block, ExpressionForm};
use crate::ir::{Finding, Ir, Op, Severity, IR_VERSION};
use crate::layout::LayoutState;
use crate::registry::{registry, DEFAULT_FORM};
use crate::script::{option, words};
use serde::{Deserialize, Serialize};

/// The one payload on every transport: tutor event, MessagePort, loopback, MCP result, and the
/// saved page (which stores the log of these and replays it through the same player).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StageDelta {
    pub stage_id: String,
    /// Starts at 1 and never skips; a player that sees a gap reloads the saved page.
    pub seq: u32,
    pub ir: u16,
    /// The `@form` block these ops belong to; empty for the board and the kernel's own ops.
    pub frame: String,
    pub ops: Vec<Op>,
}

struct OpenBlock {
    form: &'static dyn ExpressionForm,
    name: String,
    args: String,
    body: String,
    /// Script line of the header, so findings carry the model's own line numbers.
    first_line: u32,
    emitted: Vec<Op>,
    findings: Vec<Finding>,
}

pub struct Session {
    stage_id: String,
    seq: u32,
    rev: u32,
    beat: u32,
    line_no: u32,
    /// The unfinished last line of what has arrived.
    tail: String,
    source: String,
    /// Bare lines all belong to this one block, so board ids persist across `@form` blocks.
    board: OpenBlock,
    block: Option<OpenBlock>,
    /// Findings of blocks that have closed, and of the kernel's own lines.
    closed: Vec<Finding>,
    /// How many blocks each form has opened, to name the unnamed ones apart.
    opened: Vec<(&'static str, u32)>,
    log: Vec<StageDelta>,
    /// Where the current `feed` call's deltas begin: earlier ones are already with the caller.
    feed_from: usize,
    /// `(frame, op)` after every delta is applied: what is on the stage now.
    scene: Vec<(String, Op)>,
    /// Bounded snapshot of the scene before the latest revision (at most 1 previous rev).
    prev_scene: Vec<(String, Op)>,
    /// True once `prev_scene` has been captured for the active `feed`/`reset_for_replace` revision.
    prev_locked: bool,
    /// Pinned incremental node layout (never jumps while streaming).
    layout: LayoutState,
    /// The typed edits made so far, for undo and redo. Survives a replace.
    history: CommandHistory,
    /// `finish` closed a block that `source` does not yet show as closed.
    sealed: bool,
}

impl Session {
    pub fn new(stage_id: impl Into<String>) -> Self {
        let board = registry().get(DEFAULT_FORM).expect("the default form is registered");
        Self {
            stage_id: stage_id.into(),
            seq: 0,
            rev: 0,
            beat: 0,
            line_no: 0,
            tail: String::new(),
            source: String::new(),
            board: OpenBlock {
                form: board,
                name: String::new(),
                args: String::new(),
                body: String::new(),
                first_line: 0,
                emitted: Vec::new(),
                findings: Vec::new(),
            },
            block: None,
            closed: Vec::new(),
            opened: Vec::new(),
            log: Vec::new(),
            feed_from: 0,
            scene: Vec::new(),
            prev_scene: Vec::new(),
            prev_locked: false,
            layout: LayoutState::new(),
            history: CommandHistory::default(),
            sealed: false,
        }
    }

    pub fn stage_id(&self) -> &str {
        &self.stage_id
    }

    pub fn rev(&self) -> u32 {
        self.rev
    }

    pub fn bump_rev(&mut self) -> u32 {
        self.rev += 1;
        self.rev
    }

    /// The script as written: what a later edit, or a newer IR, recompiles from.
    pub fn source(&self) -> &str {
        &self.source
    }

    /// Every delta sent so far, in order.
    pub fn log(&self) -> &[StageDelta] {
        &self.log
    }

    pub fn scene(&self) -> &[(String, Op)] {
        &self.scene
    }

    /// Snapshot of the scene immediately before the latest revision (bounded to 1 previous rev).
    pub fn prev_scene(&self) -> &[(String, Op)] {
        &self.prev_scene
    }

    /// Prefix of the current scene up through `beat` (inclusive), or the full scene when `None`.
    pub fn beat_slice(&self, beat: Option<u32>) -> Vec<(String, Op)> {
        let Some(target) = beat else {
            return self.scene.clone();
        };
        let mut out = Vec::new();
        for item in &self.scene {
            out.push(item.clone());
            match &item.1 {
                Op::Beat { n } | Op::Gate { n, .. } if *n >= target => break,
                _ => {}
            }
        }
        out
    }

    /// Pinned node coordinates accumulated incrementally as ops arrived.
    pub fn layout(&self) -> &LayoutState {
        &self.layout
    }

    /// Reset all frames in preparation for replacing the stage content while keeping `seq` monotonic.
    pub fn reset_for_replace(&mut self) -> Vec<StageDelta> {
        self.prev_scene = self.scene.clone();
        self.prev_locked = true;
        self.feed_from = self.log.len();
        self.tail.clear();
        self.source.clear();
        self.sealed = false;
        self.beat = 0;
        self.line_no = 0;
        self.board.body.clear();
        self.board.emitted.clear();
        self.board.findings.clear();
        self.block = None;
        self.closed.clear();
        self.opened.clear();
        let frames: Vec<String> = {
            let mut seen = Vec::new();
            for (frame, _) in &self.scene {
                if !seen.contains(frame) {
                    seen.push(frame.clone());
                }
            }
            seen
        };
        for frame in frames {
            self.emit(&frame, vec![Op::Clear]);
        }
        self.layout = LayoutState::new();
        self.log[self.feed_from..].to_vec()
    }

    /// The script as the list of forms a [`StageCommand`] edits.
    pub fn document(&self) -> StageDoc {
        StageDoc::from_source(&self.source)
    }

    pub fn history(&self) -> &CommandHistory {
        &self.history
    }

    /// Does a typed command and redraws the stage. A refused command changes nothing.
    pub fn execute(&mut self, command: StageCommand) -> Result<Vec<StageDelta>, CommandError> {
        let mut doc = self.document();
        self.history.execute(&mut doc, command)?;
        Ok(self.redraw(&doc))
    }

    pub fn undo(&mut self) -> Result<(String, Vec<StageDelta>), CommandError> {
        let mut doc = self.document();
        let undone = self.history.undo(&mut doc)?;
        Ok((undone, self.redraw(&doc)))
    }

    pub fn redo(&mut self) -> Result<(String, Vec<StageDelta>), CommandError> {
        let mut doc = self.document();
        let redone = self.history.redo(&mut doc)?;
        Ok((redone, self.redraw(&doc)))
    }

    /// Records what writing lines changed since `before`, so it can be undone too.
    pub(crate) fn record_since(&mut self, before: &StageDoc) {
        let after = self.document();
        self.history.record(before, &after);
    }

    fn redraw(&mut self, doc: &StageDoc) -> Vec<StageDelta> {
        let mut deltas = self.reset_for_replace();
        deltas.extend(self.feed(&doc.to_source()));
        deltas.extend(self.finish());
        self.bump_rev();
        deltas
    }

    /// What the model should fix: each form's findings on its own lines, then generic checks
    /// (dangling links/marks, overlap, clipping, timing) deduplicated against form findings.
    pub fn findings(&self) -> Vec<Finding> {
        let mut all = self.closed.clone();
        all.extend(self.board.findings.iter().cloned());
        all.extend(self.block.iter().flat_map(|b| b.findings.iter().cloned()));
        let generic = crate::audit::generic_with_layout(&self.scene, &self.layout, &all);
        all.extend(generic);
        all
    }

    /// Feed text as it arrives, cut anywhere. Only whole lines run; the rest waits.
    pub fn feed(&mut self, chunk: &str) -> Vec<StageDelta> {
        if chunk.is_empty() {
            return Vec::new();
        }
        if !self.prev_locked {
            self.prev_scene = self.scene.clone();
            self.prev_locked = true;
        }
        self.tail.push_str(chunk);
        self.feed_from = self.log.len();
        while let Some(end) = self.tail.find('\n') {
            let line: String = self.tail.drain(..=end).collect();
            self.line(line.trim_end_matches(['\n', '\r']));
        }
        self.log[self.feed_from..].to_vec()
    }

    /// The stream ended: the last line counts even without its newline.
    pub fn finish(&mut self) -> Vec<StageDelta> {
        self.feed_from = self.log.len();
        let last = std::mem::take(&mut self.tail);
        if !last.trim().is_empty() {
            if !self.prev_locked {
                self.prev_scene = self.scene.clone();
            }
            self.line(&last);
        }
        self.prev_locked = false;
        self.sealed |= self.block.is_some();
        self.close_block();
        self.log[self.feed_from..].to_vec()
    }

    fn close_block(&mut self) {
        if let Some(block) = self.block.take() {
            self.closed.extend(block.findings);
        }
    }

    /// Apply ops to the scene and pinned layout, extending the last delta when the frame matches
    /// and that delta has not been handed out yet.
    fn emit(&mut self, frame: &str, ops: Vec<Op>) {
        if ops.is_empty() {
            return;
        }
        for op in &ops {
            match op {
                Op::Clear => self.scene.retain(|(owner, _)| owner != frame),
                Op::Drop { id } => {
                    self.scene.retain(|(_, held)| held.key() != Some(id.as_str()));
                }
                _ => match op
                    .key()
                    .and_then(|key| self.scene.iter_mut().find(|(_, held)| held.key() == Some(key)))
                {
                    Some(held) => *held = (frame.to_string(), op.clone()),
                    None => self.scene.push((frame.to_string(), op.clone())),
                },
            }
            self.layout.apply(frame, op);
        }
        if self.log.len() > self.feed_from {
            if let Some(last) = self.log.last_mut().filter(|last| last.frame == frame) {
                // A frame that starts over makes what it had queued stale: nobody saw it yet.
                if !frame.is_empty() && ops[0] == Op::Clear {
                    last.ops.clear();
                }
                last.ops.extend(ops);
                return;
            }
        }
        self.seq += 1;
        self.log.push(StageDelta {
            stage_id: self.stage_id.clone(),
            seq: self.seq,
            ir: IR_VERSION,
            frame: frame.to_string(),
            ops,
        });
    }

    fn line(&mut self, raw: &str) {
        self.line_no += 1;
        // Keep `source` drawing the same when replayed in one go.
        if std::mem::take(&mut self.sealed) && !raw.trim_start().starts_with('@') {
            self.source.push_str("@end\n");
        }
        self.source.push_str(raw);
        self.source.push('\n');
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            return;
        }
        // The kernel owns three words: `@`, `scene` and `beat`. Every other line belongs to a form.
        if let Some(rest) = line.strip_prefix('@') {
            self.close_block();
            // Strip accidental leading `@form ` prefix emitted by models (e.g. `@form math.derivation`).
            let rest = rest
                .trim_start()
                .strip_prefix("form")
                .filter(|after| after.starts_with(char::is_whitespace))
                .map_or(rest.trim_start(), str::trim_start);
            let mut parts = rest.splitn(3, char::is_whitespace);
            let id = parts.next().unwrap_or("");
            if id.is_empty() || id == "end" {
                return;
            }
            let name = parts.next().unwrap_or("").to_string();
            let args = parts.next().unwrap_or("").to_string();
            match registry().get(id) {
                Some(form) => {
                    let card = form.card();
                    let name = if name.is_empty() {
                        self.default_name(card.id)
                    } else {
                        name
                    };
                    self.emit(
                        &name,
                        vec![Op::Frame { form: card.id.to_string(), layout: Default::default() }],
                    );
                    self.block = Some(OpenBlock {
                        form,
                        name,
                        args,
                        body: String::new(),
                        first_line: self.line_no,
                        emitted: Vec::new(),
                        findings: Vec::new(),
                    });
                }
                None => {
                    let near = registry().nearest(id);
                    let hint = if near.is_empty() {
                        String::new()
                    } else {
                        format!(" Did you mean {}?", near.join(", "))
                    };
                    self.closed.push(Finding {
                        severity: Severity::Error,
                        line: self.line_no,
                        message: format!("No form \"{id}\".{hint} Its lines were drawn on the board."),
                    });
                }
            }
            return;
        }
        if line == "beat" {
            self.beat += 1;
            return self.emit("", vec![Op::Beat { n: self.beat }]);
        }
        if let Some(rest) = line.strip_prefix("beat ") {
            let toks = words(rest);
            if let Some(wait) = option(&toks, "wait") {
                if wait.is_empty() {
                    self.closed.push(Finding {
                        severity: Severity::Error,
                        line: self.line_no,
                        message: "beat wait: requires the ID of a handle or action, e.g. beat wait:guess."
                            .into(),
                    });
                } else {
                    self.beat += 1;
                    self.emit("", vec![Op::Gate { n: self.beat, wait: wait.to_string() }]);
                }
            } else {
                self.closed.push(Finding {
                    severity: Severity::Warn,
                    line: self.line_no,
                    message: format!(
                        "Unrecognized beat modifier \"{rest}\". Use `beat` or `beat wait:ID`."
                    ),
                });
            }
            return;
        }
        if let Some(title) = line.strip_prefix("scene ") {
            return self.emit(
                "",
                vec![Op::Scene { title: title.trim().trim_matches('"').to_string() }],
            );
        }
        if let Some(active) = self.block.as_ref() {
            if let Some(kind) = overlay_verb_kind(line) {
                if !form_accepts_line(active.form, &active.name, &active.args, line) {
                    if matches!(kind, OverlayVerb::Board) {
                        // Auto-close code/shader/specialized blocks when the model omits `@end`
                        // and resumes drawing board objects (`put`, `link`, `write`, `set`, `drop`).
                        self.close_block();
                    }
                    self.board.body.push_str(line);
                    self.board.body.push('\n');
                    let (frame, ops) = Self::recompile(&mut self.board);
                    self.emit(&frame, ops);
                    return;
                }
            }
        }
        let block = self.block.as_mut().unwrap_or(&mut self.board);
        block.body.push_str(line);
        block.body.push('\n');
        let (frame, ops) = Self::recompile(block);
        self.emit(&frame, ops);
    }

    /// `strudel`, then `strudel2`, `strudel3`: an unnamed block never takes a name in use.
    fn default_name(&mut self, form_id: &'static str) -> String {
        loop {
            let name = self.counted_name(form_id);
            if !self.scene.iter().any(|(frame, _)| *frame == name) {
                return name;
            }
        }
    }

    fn counted_name(&mut self, form_id: &'static str) -> String {
        let base = form_id.rsplit('.').next().unwrap_or(form_id);
        let count = match self.opened.iter_mut().find(|(id, _)| *id == form_id) {
            Some((_, n)) => {
                *n += 1;
                *n
            }
            None => {
                self.opened.push((form_id, 1));
                1
            }
        };
        if count == 1 {
            base.to_string()
        } else {
            format!("{base}{count}")
        }
    }

    /// Compile the block so far. If what it emitted before is a prefix of what it emits now (the
    /// usual case: each line adds ops), send only the new ops. Otherwise an earlier line's output
    /// changed, so replace the frame in one delta: `Clear`, then everything.
    fn recompile(block: &mut OpenBlock) -> (String, Vec<Op>) {
        let view = Block { name: &block.name, args: &block.args, body: &block.body };
        let mut ir = Ir::new(&block.name);
        block.form.compile_to_ir(&view, &mut ir);
        block.form.audit(&view, &ir.ops, &mut ir.findings);

        let first = block.first_line;
        block.findings = ir
            .findings
            .into_iter()
            .map(|f| Finding { line: if f.line == 0 { 0 } else { f.line + first }, ..f })
            .collect();

        let appended = ir.ops.len() >= block.emitted.len()
            && ir.ops[..block.emitted.len()] == block.emitted[..];
        let ops = if appended {
            ir.ops[block.emitted.len()..].to_vec()
        } else {
            let mut all = vec![
                Op::Clear,
                Op::Frame { form: block.form.card().id.to_string(), layout: Default::default() },
            ];
            all.extend(ir.ops.iter().cloned());
            all
        };
        block.emitted = ir.ops;
        (block.name.clone(), ops)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum OverlayVerb {
    /// Universal stage overlays that leave an open `@form` block active.
    Overlay,
    /// Board drawing verbs that auto-close an open `@form` block when `@end` was omitted.
    Board,
}

pub(crate) fn overlay_verb_kind(line: &str) -> Option<OverlayVerb> {
    let verb = line.split_whitespace().next()?;
    match verb {
        "say" | "sound" | "mark" => Some(OverlayVerb::Overlay),
        "put" | "link" | "write" | "set" | "drop" => Some(OverlayVerb::Board),
        _ => None,
    }
}

pub(crate) fn form_accepts_line(form: &dyn ExpressionForm, name: &str, args: &str, line: &str) -> bool {
    let view = Block { name, args, body: line };
    let mut probe = Ir::new(name);
    form.compile_to_ir(&view, &mut probe);
    let skipped = probe.ops.is_empty()
        && probe
            .findings
            .iter()
            .any(|f| f.severity == Severity::Warn && f.message.starts_with("Skipped "));
    !skipped
}
