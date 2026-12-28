//! The closed instruction set. Wire, persistence, eyes and every client renderer know only this.
//! Forms are compilers that target it; a new form adds no variant here.
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

/// Bumped only when an existing op changes meaning. New ops are additive: players skip unknown ops.
pub const IR_VERSION: u16 = 1;

/// Wire alias for the closed stage instruction enum.
pub type WireOp = Op;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Layout {
    /// Relational placement (`right-of`, `below`...) with pinned positions.
    #[default]
    Flow,
    /// Layered graph (Sugiyama): architecture, dependency and state diagrams.
    Layered,
    /// Vertical lifelines with ordered messages: sequence diagrams, protocols.
    Lanes,
    /// One axis of time or magnitude.
    Axis,
    /// The form supplies `Place::Local` coordinates itself (molecules, circuits, geometry).
    Free,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(tag = "at", rename_all = "snake_case")]
pub enum Place {
    #[default]
    Auto,
    Rel { rel: Rel, of: String },
    /// Frame-local units, 0..1000 on both axes.
    Local { x: f32, y: f32 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Rel {
    RightOf,
    LeftOf,
    Above,
    Below,
    BelowRightOf,
    BelowLeftOf,
    AboveRightOf,
    AboveLeftOf,
    Inside,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PulseKind {
    Tick,
    Snap,
    Thud,
}

/// Semantic touch intent. The runtime maps this to Force Touch haptics, an audio click, or
/// pseudo-haptic pointer gain; models never author raw ms/Hz vibration specs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Feel {
    Heavy,
    Sticky,
    Snap,
    Detent,
}

impl Feel {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "heavy" => Some(Self::Heavy),
            "sticky" => Some(Self::Sticky),
            "snap" => Some(Self::Snap),
            "detent" => Some(Self::Detent),
            _ => None,
        }
    }

    pub fn pulse_kind(self) -> PulseKind {
        match self {
            Self::Heavy | Self::Sticky => PulseKind::Thud,
            Self::Snap => PulseKind::Snap,
            Self::Detent => PulseKind::Tick,
        }
    }
}

/// Character span of a `[word]{anchor}` hook inside the stripped narration text of `Op::Say`.
/// `start` (inclusive) and `end` (exclusive) are Unicode scalar (`char`) indices.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AnchorSpan {
    pub word: String,
    pub start: usize,
    pub end: usize,
}

/// The existing Study Kit elements (`runtime/src/kit.ts`, `labs.ts`). Closed: it names client code.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum KitTag {
    DidactumQuiz,
    DidactumFlashcards,
    DidactumStepper,
    DidactumPlot,
    DidactumLab,
    DidactumDeck,
    DidactumKinetic,
    DidactumStack,
    DidactumMotion,
    DidactumMathLab,
    DidactumScene3d,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", rename_all_fields = "camelCase")]
pub enum Op {
    // ---- kernel: structure and authored time ----
    Scene { title: String },
    Beat { n: u32 },
    /// Learner-gated hold (`beat wait:ID`): pauses cue progression until bet/action `wait` submits.
    Gate { n: u32, wait: String },
    Drop { id: String },
    /// Declares the frame a delta belongs to: one `@form` block, laid out against the others.
    Frame { form: String, layout: Layout },
    /// Everything this frame drew is stale; what follows in the same delta replaces it.
    Clear,
    /// A path-only symbol a form ships; sent once, before its first use.
    Glyph { name: String, view_box: [f32; 4], d: String },
    // ---- Scene renderer (retained SVG, tweened by id) ----
    Put {
        id: String,
        label: String,
        #[serde(default)]
        glyph: String,
        #[serde(default)]
        place: Place,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        feel: Option<Feel>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        at: Option<String>,
    },
    Link {
        id: String,
        from: String,
        to: String,
        #[serde(default)]
        label: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        at: Option<String>,
    },
    Text {
        id: String,
        text: String,
        #[serde(default)]
        place: Place,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        at: Option<String>,
    },
    /// Validated, self-contained SVG vector asset (RaTeX math, Mermaid diagram, inline SVG, plot).
    Svg {
        id: String,
        label: String,
        svg: String,
        width: f32,
        height: f32,
        #[serde(default)]
        place: Place,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        at: Option<String>,
    },
    Mark {
        target: String,
        mark: String,
        /// Misconception rationale carried for post-reveal resolution; hidden until revealed.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        why: Option<String>,
        /// True for `mark ID lie` targets before reveal so chat/visible labels never leak `why`.
        #[serde(default, skip_serializing_if = "is_false")]
        hidden: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        at: Option<String>,
    },
    /// An in-canvas handle bound to a named parameter; moves report through `stage_context`.
    Handle {
        id: String,
        param: String,
        min: f64,
        max: f64,
        value: f64,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        label: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        feel: Option<Feel>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        at: Option<String>,
    },
    /// Reactive attribute in the plot formula language (`runtime/src/expression.ts`).
    Bind { target: String, attr: String, expr: String },
    // ---- Score renderer (Web Audio) ----
    Note {
        id: String,
        at_ms: u32,
        dur_ms: u32,
        hz: f32,
        #[serde(default)]
        voice: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        at: Option<String>,
    },
    // ---- Field renderer (per-pixel formula, canvas or WebGL) ----
    Field { id: String, expr: String, #[serde(default)] params: Vec<(String, f64)> },
    // ---- Pulse renderer (host haptics, semantic allowlist) ----
    Pulse {
        at_ms: u32,
        kind: PulseKind,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        feel: Option<Feel>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        at: Option<String>,
    },
    // ---- Kit renderer (existing custom elements) ----
    Embed { id: String, tag: KitTag, json: Value },
    // ---- narration, any form ----
    Say {
        text: String,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        anchors: BTreeMap<String, AnchorSpan>,
    },
}

fn is_false(b: &bool) -> bool {
    !*b
}

impl Op {
    /// The identity an op upserts under. Ops without one append.
    pub fn key(&self) -> Option<&str> {
        match self {
            Op::Put { id, .. }
            | Op::Link { id, .. }
            | Op::Text { id, .. }
            | Op::Svg { id, .. }
            | Op::Handle { id, .. }
            | Op::Note { id, .. }
            | Op::Field { id, .. }
            | Op::Embed { id, .. } => Some(id),
            Op::Glyph { name, .. } => Some(name),
            _ => None,
        }
    }

    pub fn renderer(&self) -> Option<crate::form::RendererKind> {
        use crate::form::RendererKind::*;
        Some(match self {
            Op::Put { .. }
            | Op::Link { .. }
            | Op::Text { .. }
            | Op::Svg { .. }
            | Op::Mark { .. }
            | Op::Handle { .. }
            | Op::Bind { .. } => Scene,
            Op::Note { .. } => Score,
            Op::Field { .. } => Field,
            Op::Pulse { .. } => Pulse,
            Op::Embed { .. } => Kit,
            // Structure, glyphs and narration belong to every form.
            _ => return None,
        })
    }

    /// True when this op carries a hidden misconception-hunt target whose `why` must not leak.
    pub fn is_hidden_lie(&self) -> bool {
        matches!(self, Op::Mark { hidden: true, .. })
    }

    /// Attach a trailing `@anchor` cue hook to ops that fire on a narration word.
    pub fn with_anchor(mut self, anchor: Option<String>) -> Self {
        if let Some(a) = anchor {
            match &mut self {
                Op::Put { at, .. }
                | Op::Link { at, .. }
                | Op::Text { at, .. }
                | Op::Svg { at, .. }
                | Op::Mark { at, .. }
                | Op::Handle { at, .. }
                | Op::Note { at, .. }
                | Op::Pulse { at, .. } => *at = Some(a),
                _ => {}
            }
        }
        self
    }

    pub fn anchor(&self) -> Option<&str> {
        match self {
            Op::Put { at, .. }
            | Op::Link { at, .. }
            | Op::Text { at, .. }
            | Op::Svg { at, .. }
            | Op::Mark { at, .. }
            | Op::Handle { at, .. }
            | Op::Note { at, .. }
            | Op::Pulse { at, .. } => at.as_deref(),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    /// Fixed silently.
    Repaired,
    /// Worth a look; the stage still reads.
    Warn,
    /// The learner would see something broken.
    Error,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Finding {
    pub severity: Severity,
    /// Line of the script the finding is about, 1-based; 0 when it concerns the whole stage.
    pub line: u32,
    pub message: String,
}

/// What a form writes into: ops, plus findings about its own source.
pub struct Ir {
    pub(crate) frame: String,
    pub(crate) ops: Vec<Op>,
    pub(crate) findings: Vec<Finding>,
}

impl Ir {
    pub(crate) fn new(frame: &str) -> Self {
        Self { frame: frame.to_string(), ops: Vec::new(), findings: Vec::new() }
    }

    /// A block-local name as a stage-wide id. The default board owns the bare namespace.
    pub fn id(&self, local: &str) -> String {
        if self.frame.is_empty() {
            local.to_string()
        } else {
            format!("{}.{local}", self.frame)
        }
    }

    pub fn frame(&self) -> &str {
        &self.frame
    }

    pub fn push(&mut self, op: Op) {
        self.ops.push(op);
    }

    pub fn warn(&mut self, line: u32, message: impl Into<String>) {
        self.findings.push(Finding { severity: Severity::Warn, line, message: message.into() });
    }

    pub fn error(&mut self, line: u32, message: impl Into<String>) {
        self.findings.push(Finding { severity: Severity::Error, line, message: message.into() });
    }
}
