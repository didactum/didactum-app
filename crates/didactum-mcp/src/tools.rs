//! T5 O(1) tool surface schemas + scope-gated `app` control schemas + typed flat argument models.
//!
//! Grounded directly in M0 eval measurements (`m0_eval.md`):
//! - `T5`: `express`, `find`, `look`, `read`, `record` (54/54 = 100% routing, 0% core over-search,
//!   0% spurious `record`).
//! - `express` uses NO-AIM parameter schema (`id`, `edit`, `form`, `source`, `wait_for_learner`),
//!   with `edit` optional (default `"create"`), `form` optional (allowing multi-sensory blends),
//!   and arbitrary JSON key order supported cleanly.
//! - `record` uses flat typed optional fields (never opaque `payload: object`) with clear 1-line
//!   repair hints on missing required fields for a given `kind`.
//! - `app_*` tools are physically omitted from `tools/list` unless `app:control` scope is held;
//!   `didactum_command` and `app_kiosk` require `kiosk:admin`.

use rmcp::model::Tool;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use stage::LookMode;

use crate::scopes::ScopeSet;

/// Core tutoring tool names visible in `tutor` scope (`express`, `find`, `look`, `read`,
/// `record`, plus `plan` and `make` per Ruling 13).
pub const T5_TOOL_NAMES: &[&str] = &["express", "find", "look", "read", "record", "plan", "make"];

/// Typed app control tool names visible only when `app:control` scope is granted.
pub const APP_CONTROL_TOOL_NAMES: &[&str] = &[
    "app_state",
    "app_engines",
    "app_select_engine",
    "app_settings",
    "app_profiles",
    "app_ui_inspect",
];

/// Privileged admin tool names visible only when `kiosk:admin` scope is granted.
pub const KIOSK_ADMIN_TOOL_NAMES: &[&str] = &["app_kiosk", "didactum_command"];

// ---------------------------------------------------------------------------
// Core T5 descriptions — tightened negative-constraint rubric from M0 eval
// ---------------------------------------------------------------------------

const EXPRESS_DESC: &str = "\
Draw on the learner's live board, or revise what is there. Use it for the explore step and whenever seeing, hearing or trying something beats prose; the board is saved as a `board` artifact.\n\n\
Choose `form` (or omit it and blend `@form` blocks in one script) by what the learner must perceive:\n\
- how parts connect or happen in order -> mermaid\n\
- a shape, labelled drawing or geometric argument -> svg (or board)\n\
- a derivation, line by line -> math (LaTeX)\n\
- how a quantity changes or compares -> plot (Vega-Lite JSON)\n\
- something to try by hand: drag, type, bet, predict -> html (or board handles)\n\
For these, call `express` straight away. For anything heard, felt, played, GPU-rendered, animated (`kinetic`), stacked in 2.5D (`stack`), simulated, or drawn in a field's notation, call `find` first; do not imitate it in svg, mermaid or html.\n\n\
Pass `id`, `edit`, `form` and `source` (`edit` defaults to \"create\"). When `source` holds a `beat wait:`, `lie` or `play` gate and `wait_for_learner` is not false, the reply names the gate the learner must act on.";

const FIND_DESC: &str = "\
Get the syntax card and a working example for a specialised board `@form` (kinetic motion, 2.5D `stack`, audio and rhythm, haptics, arcade games, GPU shaders, Kubernetes, molecules, circuits, staff notation) or a craft playbook (kit, slideshow, coach, material, packs, sound). Say what the learner needs to perceive or do. Not for core forms, and not for the learner's memory.";

const LOOK_DESC: &str = "\
Inspect what is currently on the learner's Living Sheet: active objects, rendered PNG filmstrip (default-on with labels, shapes, \
real `@kinetic`/`@stack` vector previews, overlap markers, contrast hints, and visual-tells linter), onion-skin cross-beat composite \
(`mode=\"onion\"`), revision delta report (`mode=\"diff\"`), layout audit findings, and learner interactions. Pre-reveal `lie why:` rationales \
are strictly redacted across ALL modes. Call before revising a sheet whose current state you do not have, or to self-critique visual quality. \
NEVER call `look` to query learner memory, due reviews, or saved library notes.";

const READ_DESC: &str = "\
Read from the learner's persistent memory and study library: library search, explainers, due flashcards, open misconceptions, \
syllabus coverage, study stats, past conversations, learner profile, memory retrievability, exam readiness, or attachments. \
Call whenever the learner asks about due reviews, past misconceptions, progress, profile, or saved notes. \
Flashcard backs, quiz answers, and misconception corrections are stripped unconditionally. \
Do NOT call `read` to discover stage forms or create visuals.";

const RECORD_DESC: &str = "\
Save evidence you observed about the learner: a mastery update, a misconception with its correction, a link between two artifacts, where an artifact is filed, the learner profile, or a find-and-replace `patch` to one passage of a lesson. Artifacts are made with `make`; memory is read with `read`.";

/// Builds the exact `Vec<rmcp::model::Tool>` visible for the given caller scopes.
///
/// In default `tutor` scope, returns EXACTLY the 5 T5 tools (`express`, `find`, `look`, `read`,
/// `record`) and physically omits all `app_*` / `didactum_command` tools.
pub fn tools_for_scopes(scopes: &ScopeSet) -> Vec<Tool> {
    let mut specs = Vec::new();
    if scopes.has_tutor() {
        specs.extend(t5_tool_specs());
    }
    if scopes.has_app_control() {
        specs.extend(app_control_tool_specs());
    }
    if scopes.has_kiosk_admin() {
        specs.extend(kiosk_admin_tool_specs());
    }
    specs
        .into_iter()
        .map(|val| serde_json::from_value::<Tool>(val).expect("static tool spec must be valid rmcp Tool"))
        .collect()
}

fn t5_tool_specs() -> Vec<Value> {
    let mut specs = vec![
        json!({
            "name": "express",
            "description": EXPRESS_DESC,
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "required": ["source"],
                "properties": {
                    "id": {
                        "type": "string",
                        "description": "Stable slug for this sheet (e.g. 'sine-slope'). Reuse an existing id to edit it, or omit to auto-mint one."
                    },
                    "edit": {
                        "type": "string",
                        "enum": ["create", "replace", "append", "remove"],
                        "description": "Operation: 'create' (default) for a new sheet, 'replace' to overwrite an existing id, 'append' to add lines, 'remove' to delete it."
                    },
                    "form": {
                        "type": "string",
                        "description": "Optional form id (board, mermaid, svg, math, plot, html, or a specialized form id from `find`). Omit for multi-sensory blends using inline `@form` blocks."
                    },
                    "source": {
                        "type": "string",
                        "description": "The sheet script or form body. May blend bare board lines with `@form` blocks, `beat wait:ID`, and `mark ID lie why:\"...\"`."
                    },
                    "wait_for_learner": {
                        "type": "boolean",
                        "description": "When true (default if `source` includes a `beat wait:` / `lie` / `play` gate), waits for learner interaction atoms (`bet ...`, `lie ...`, `explore ...`) before returning."
                    }
                }
            }
        }),
        json!({
            "name": "find",
            "description": FIND_DESC,
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "required": ["need"],
                "properties": {
                    "need": {
                        "type": "string",
                        "description": "What the learner needs to perceive, hear, feel, play, or simulate in plain words (or a form/playbook id)."
                    }
                }
            }
        }),
        json!({
            "name": "look",
            "description": LOOK_DESC,
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "required": ["sheet_id"],
                "properties": {
                    "sheet_id": {
                        "type": "string",
                        "description": "Identifier of the sheet to inspect."
                    },
                    "mode": {
                        "type": "string",
                        "enum": ["summary", "audit", "filmstrip", "onion", "diff"],
                        "description": "Inspection mode: 'filmstrip' (default — text map + visual tells + rendered resvg PNG contact sheet), 'onion' (target beat composited over ghosted prev/next beats), 'diff' (revision delta: added/removed/modified IDs, changedBounds, percentChanged), 'summary' (text + occupancy grid), or 'audit' (findings + overlap/contrast/visual tells)."
                    },
                    "beat": {
                        "type": "integer",
                        "minimum": 1,
                        "description": "Optional 1-based beat index to inspect."
                    }
                }
            }
        }),
        json!({
            "name": "read",
            "description": READ_DESC,
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "required": ["view"],
                "properties": {
                    "view": {
                        "type": "string",
                        "enum": [
                            "search",
                            "explainer",
                            "due_cards",
                            "misconceptions",
                            "syllabus",
                            "stats",
                            "conversations",
                            "profile",
                            "retrievability",
                            "exam_readiness",
                            "attachment"
                        ],
                        "description": "Which spoiler-stripped learner memory view to read."
                    },
                    "query": {
                        "type": "string",
                        "description": "Search query (required for view='search'; optional filter for other views)."
                    },
                    "id": {
                        "type": "string",
                        "description": "Specific item id (explainer id, attachment id, or conversation id)."
                    },
                    "subject": {
                        "type": "string",
                        "description": "Optional subject filter."
                    },
                    "topic": {
                        "type": "string",
                        "description": "Optional topic or concept filter."
                    },
                    "dueOnly": {
                        "type": "boolean",
                        "description": "Restrict results to items currently due for review."
                    },
                    "limit": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": 500,
                        "description": "Maximum number of items to return."
                    }
                }
            }
        }),
        json!({
            "name": "record",
            "description": RECORD_DESC,
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "required": ["kind"],
                "properties": {
                    "kind": {
                        "type": "string",
                        "enum": [
                            "mastery",
                            "patch",
                            "link",
                            "organize",
                            "profile"
                        ],
                        "description": "Type of pedagogical evidence to save. Artifacts are made with `make`."
                    },
                    "id": { "type": "string", "description": "Target explainer/item id (required for 'patch', 'link', 'organize'; optional for others)." },
                    "title": { "type": "string", "description": "Optional updated title." },
                    "subject": { "type": "string", "description": "Subject name (e.g. 'Physics', 'Calculus')." },
                    "topic": { "type": "string", "description": "Topic or concept slug." },
                    "concept": { "type": "string", "description": "Concept being assessed (required for 'mastery')." },
                    "belief": { "type": "string", "description": "Learner's stated or demonstrated belief / wrong bet." },
                    "correction": { "type": "string", "description": "Private ground-truth correction stored for future probing (never leaked by `read`)." },
                    "mastery": { "type": "number", "minimum": 0.0, "maximum": 1.0, "description": "Estimated mastery score in 0.0..=1.0." },
                    "confidence": { "type": "number", "minimum": 0.0, "maximum": 1.0, "description": "Confidence in 0.0..=1.0." },
                    "summary": { "type": "string", "description": "Optional summary note." },
                    "content": { "type": "string", "description": "Optional note body." },
                    "target_id": { "type": "string", "description": "Destination explainer/concept id (required for kind='link')." },
                    "relation": { "type": "string", "description": "Link relationship such as 'prerequisite', 'related', or 'builds_on' (required for kind='link')." },
                    "patch_find": { "type": "string", "description": "Exact snippet to replace inside an existing explainer (required for kind='patch')." },
                    "patch_replace": { "type": "string", "description": "Replacement snippet for kind='patch'." },
                    "learner_name": { "type": "string", "description": "Learner display name (for kind='profile')." },
                    "level": { "type": "string", "description": "Learner level, e.g. 'high school', 'undergrad', 'expert' (for kind='profile')." },
                    "language": { "type": "string", "description": "Preferred tutoring language/locale (for kind='profile')." },
                    "exam_date": { "type": "string", "description": "Upcoming exam date in YYYY-MM-DD format (for kind='profile')." },
                    "goals": { "type": "string", "description": "Learning goals (for kind='profile')." },
                    "detail": { "type": "string", "description": "Additional concise evidence note." }
                }
            }
        }),
    ];
    for (name, description, input_schema) in crate::pedagogy::artifact_tools() {
        specs.push(json!({
            "name": name,
            "description": description,
            "inputSchema": input_schema,
        }));
    }
    specs
}

fn app_control_tool_specs() -> Vec<Value> {
    vec![
        json!({
            "name": "app_state",
            "description": "Read live Didactum desktop app state: version, active profile, locale, kiosk status, offline mode, active engine/model, and window bounds.",
            "inputSchema": { "type": "object", "properties": {}, "additionalProperties": false }
        }),
        json!({
            "name": "app_engines",
            "description": "Inspect detected local and CLI inference engines (omlx, agy, claude), discovered models, and active selection.",
            "inputSchema": { "type": "object", "properties": {}, "additionalProperties": false }
        }),
        json!({
            "name": "app_select_engine",
            "description": "Select the active inference provider ('omlx', 'agy', or 'claude'), model, and reasoning effort.",
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "required": ["provider"],
                "properties": {
                    "provider": { "type": "string", "enum": ["omlx", "agy", "claude"] },
                    "model": { "type": "string" },
                    "effort": { "type": "string", "enum": ["low", "medium", "high", "xhigh", "max"] }
                }
            }
        }),
        json!({
            "name": "app_settings",
            "description": "Read or update typed desktop app settings (offlineMode, telemetryEnabled, theme, skin, thinkingEnabled, onboardingCompleted).",
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "offlineMode": { "type": "boolean" },
                    "telemetryEnabled": { "type": "boolean" },
                    "theme": { "type": "string", "enum": ["light", "dark", "system"] },
                    "skin": { "type": "string", "enum": ["classic", "modern", "minimalist"] },
                    "thinkingEnabled": { "type": "boolean" },
                    "onboardingCompleted": { "type": "boolean" }
                }
            }
        }),
        json!({
            "name": "app_profiles",
            "description": "Manage learner profiles: list, create, switch, rename, or delete.",
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "action": { "type": "string", "enum": ["list", "create", "switch", "rename", "delete"] },
                    "id": { "type": "string" },
                    "name": { "type": "string" },
                    "color": { "type": "string" },
                    "switchTo": { "type": "boolean" }
                }
            }
        }),
        json!({
            "name": "app_ui_inspect",
            "description": "Inspect live desktop WebView bounds and overflow/clipping, or evaluate a diagnostic expression.",
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "expression": { "type": "string" },
                    "timeoutMs": { "type": "integer", "minimum": 250, "maximum": 30000 }
                }
            }
        }),
    ]
}

fn kiosk_admin_tool_specs() -> Vec<Value> {
    vec![
        json!({
            "name": "app_kiosk",
            "description": "Inspect or administer Didactum Kiosk Mode (requires kiosk:admin scope).",
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "action": { "type": "string", "enum": ["status", "set_password", "set_auto_enter", "enable", "disable"] },
                    "password": { "type": "string" },
                    "currentPassword": { "type": "string" },
                    "newPassword": { "type": "string" },
                    "autoEnter": { "type": "boolean" }
                }
            }
        }),
        json!({
            "name": "didactum_command",
            "description": "Privileged kiosk:admin escape hatch to invoke a Didactum backend command by name.",
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "required": ["name"],
                "properties": {
                    "name": { "type": "string" },
                    "args": { "type": "object" }
                }
            }
        }),
    ]
}

// ---------------------------------------------------------------------------
// Typed request models for T5 tools
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExpressEdit {
    #[default]
    Create,
    Replace,
    #[serde(alias = "patch")]
    Append,
    Remove,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExpressArgs {
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub edit: ExpressEdit,
    #[serde(default)]
    pub form: Option<String>,
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub wait_for_learner: Option<bool>,
}

impl ExpressArgs {
    pub fn validate(&self) -> Result<(), String> {
        if let Some(id) = &self.id {
            let chars = id.chars().count();
            if chars > stage::api::MAX_STAGE_ID_CHARS {
                return Err(format!(
                    "express `id` exceeds maximum length of {} characters ({chars})",
                    stage::api::MAX_STAGE_ID_CHARS
                ));
            }
        }
        if self.edit == ExpressEdit::Remove {
            if self.id.as_deref().map(str::trim).unwrap_or("").is_empty() {
                return Err(
                    "express(edit=\"remove\") requires `id`. Example: {\"id\":\"wave-1\",\"edit\":\"remove\",\"source\":\"\"}".into(),
                );
            }
            return Ok(());
        }
        if self.source.trim().is_empty() {
            return Err(
                "express requires non-empty `source`. Example: {\"id\":\"intro\",\"source\":\"scene \\\"Title\\\"\\nput a \\\"Idea\\\"\"}".into(),
            );
        }
        if self.source.len() > stage::api::MAX_SOURCE_BYTES {
            return Err(format!(
                "express `source` exceeds maximum size of {} bytes ({})",
                stage::api::MAX_SOURCE_BYTES,
                self.source.len()
            ));
        }
        let lines = self.source.lines().count();
        if lines > stage::api::MAX_SOURCE_LINES {
            return Err(format!(
                "express `source` exceeds maximum of {} lines ({lines})",
                stage::api::MAX_SOURCE_LINES
            ));
        }
        Ok(())
    }

    /// Returns true if the script includes an interactive learner gate (`beat wait:`, `mark ... lie`,
    /// or `play` gate).
    pub fn has_learner_gate(&self) -> bool {
        self.source.lines().any(|raw| {
            let line = raw.trim();
            if line.starts_with("beat ") && line.contains("wait:") {
                return true;
            }
            if line.starts_with("mark ") && line.split_whitespace().any(|w| w == "lie") {
                return true;
            }
            if line == "play" || line.starts_with("play ") {
                return true;
            }
            false
        })
    }

    /// Whether this call should wait for learner behavioral atoms before returning.
    pub fn should_wait_for_learner(&self) -> bool {
        match self.wait_for_learner {
            Some(explicit) => explicit,
            None => self.has_learner_gate(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FindArgs {
    pub need: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LookArgs {
    #[serde(alias = "stage_id", alias = "id")]
    pub sheet_id: String,
    #[serde(default = "default_look_mode")]
    pub mode: LookMode,
    #[serde(default)]
    pub beat: Option<u32>,
}

fn default_look_mode() -> LookMode {
    LookMode::Filmstrip
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReadView {
    Search,
    Explainer,
    DueCards,
    Misconceptions,
    Syllabus,
    Stats,
    Conversations,
    Profile,
    Retrievability,
    ExamReadiness,
    Attachment,
}

impl ReadView {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Search => "search",
            Self::Explainer => "explainer",
            Self::DueCards => "due_cards",
            Self::Misconceptions => "misconceptions",
            Self::Syllabus => "syllabus",
            Self::Stats => "stats",
            Self::Conversations => "conversations",
            Self::Profile => "profile",
            Self::Retrievability => "retrievability",
            Self::ExamReadiness => "exam_readiness",
            Self::Attachment => "attachment",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReadArgs {
    pub view: ReadView,
    #[serde(default)]
    pub query: Option<String>,
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub subject: Option<String>,
    #[serde(default)]
    pub topic: Option<String>,
    #[serde(default, rename = "dueOnly", alias = "due_only")]
    pub due_only: Option<bool>,
    #[serde(default)]
    pub limit: Option<usize>,
}

impl ReadArgs {
    pub fn validate(&self) -> Result<(), String> {
        match self.view {
            ReadView::Search if non_empty(&self.query).is_none() => Err(
                "read(view=\"search\") requires non-empty `query`. Example: {\"view\":\"search\",\"query\":\"Bayes\"}".into(),
            ),
            ReadView::Explainer if non_empty(&self.id).is_none() => Err(
                "read(view=\"explainer\") requires `id`. Example: {\"view\":\"explainer\",\"id\":\"calc-derivatives\"}".into(),
            ),
            ReadView::Attachment if non_empty(&self.id).is_none() => Err(
                "read(view=\"attachment\") requires `id`. Example: {\"view\":\"attachment\",\"id\":\"att-1\"}".into(),
            ),
            _ => Ok(()),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecordKind {
    Mastery,
    Patch,
    Link,
    Organize,
    Profile,
}

impl RecordKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Mastery => "mastery",
            Self::Patch => "patch",
            Self::Link => "link",
            Self::Organize => "organize",
            Self::Profile => "profile",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FlashcardInput {
    pub front: String,
    pub back: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QuizQuestionInput {
    pub prompt: String,
    pub choices: Vec<String>,
    pub correct_index: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub explanation: Option<String>,
}

/// Flat typed `record` payload (never an opaque `payload: object`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecordArgs {
    pub kind: RecordKind,
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub subject: Option<String>,
    #[serde(default)]
    pub topic: Option<String>,
    #[serde(default)]
    pub concept: Option<String>,
    #[serde(default)]
    pub belief: Option<String>,
    #[serde(default)]
    pub correction: Option<String>,
    #[serde(default)]
    pub mastery: Option<f64>,
    #[serde(default)]
    pub confidence: Option<f64>,
    #[serde(default)]
    pub summary: Option<String>,
    #[serde(default)]
    pub content: Option<String>,
    #[serde(default)]
    pub target_id: Option<String>,
    #[serde(default)]
    pub relation: Option<String>,
    #[serde(default)]
    pub patch_find: Option<String>,
    #[serde(default)]
    pub patch_replace: Option<String>,
    #[serde(default)]
    pub learner_name: Option<String>,
    #[serde(default)]
    pub level: Option<String>,
    #[serde(default)]
    pub language: Option<String>,
    #[serde(default)]
    pub exam_date: Option<String>,
    #[serde(default)]
    pub goals: Option<String>,
    #[serde(default)]
    pub detail: Option<String>,
}

impl RecordArgs {
    /// Validates required flat fields for `self.kind` and returns a concise 1-line repair hint on
    /// any missing or out-of-range field.
    pub fn validate(&self) -> Result<(), String> {
        if let Some(m) = self.mastery {
            if !m.is_finite() || !(0.0..=1.0).contains(&m) {
                return Err(
                    "record `mastery` must be between 0.0 and 1.0 (e.g. 0.75).".into(),
                );
            }
        }
        if let Some(c) = self.confidence {
            if !c.is_finite() || !(0.0..=1.0).contains(&c) {
                return Err(
                    "record `confidence` must be between 0.0 and 1.0 (e.g. 0.8).".into(),
                );
            }
        }

        match self.kind {
            RecordKind::Mastery => {
                if non_empty(&self.concept).is_none() && non_empty(&self.topic).is_none() {
                    return Err(
                        "Repair: record(kind=\"mastery\") requires `concept` (plus optional `belief`, `correction`, `mastery`). Example: {\"kind\":\"mastery\",\"concept\":\"chain_rule\",\"belief\":\"...\",\"correction\":\"...\"}".into(),
                    );
                }
            }
            RecordKind::Patch => {
                if non_empty(&self.id).is_none()
                    || non_empty(&self.patch_find).is_none()
                    || self.patch_replace.is_none()
                {
                    return Err(
                        "Repair: record(kind=\"patch\") requires `id`, `patch_find`, and `patch_replace`. Example: {\"kind\":\"patch\",\"id\":\"exp-1\",\"patch_find\":\"old\",\"patch_replace\":\"new\"}".into(),
                    );
                }
            }
            RecordKind::Link => {
                if non_empty(&self.id).is_none()
                    || non_empty(&self.target_id).is_none()
                    || non_empty(&self.relation).is_none()
                {
                    return Err(
                        "Repair: record(kind=\"link\") requires `id`, `target_id`, and `relation`. Example: {\"kind\":\"link\",\"id\":\"a\",\"target_id\":\"b\",\"relation\":\"prerequisite\"}".into(),
                    );
                }
            }
            RecordKind::Organize => {
                if non_empty(&self.id).is_none()
                    || (non_empty(&self.subject).is_none() && non_empty(&self.topic).is_none())
                {
                    return Err(
                        "Repair: record(kind=\"organize\") requires `id` and at least one of `subject` or `topic`. Example: {\"kind\":\"organize\",\"id\":\"exp-1\",\"subject\":\"Physics\"}".into(),
                    );
                }
            }
            RecordKind::Profile => {
                let any_profile_field = non_empty(&self.learner_name).is_some()
                    || non_empty(&self.level).is_some()
                    || non_empty(&self.language).is_some()
                    || non_empty(&self.exam_date).is_some()
                    || non_empty(&self.goals).is_some();
                if !any_profile_field {
                    return Err(
                        "Repair: record(kind=\"profile\") requires at least one of `learner_name`, `level`, `language`, `exam_date`, or `goals`.".into(),
                    );
                }
                if let Some(date) = non_empty(&self.exam_date) {
                    if !is_valid_iso_date(date) {
                        return Err(format!(
                            "Repair: record(kind=\"profile\") `exam_date` must be YYYY-MM-DD, got \"{date}\"."
                        ));
                    }
                }
            }
        }
        Ok(())
    }
}

fn non_empty(opt: &Option<String>) -> Option<&str> {
    opt.as_deref().map(str::trim).filter(|s| !s.is_empty())
}

fn is_valid_iso_date(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    if bytes.len() != 10 || bytes[4] != b'-' || bytes[7] != b'-' {
        return false;
    }
    let y: Option<u32> = raw[0..4].parse().ok();
    let m: Option<u32> = raw[5..7].parse().ok();
    let d: Option<u32> = raw[8..10].parse().ok();
    matches!((y, m, d), (Some(1900..=2200), Some(1..=12), Some(1..=31)))
}
