//! The one request/response pair. The MCP tool arguments, the loopback body the standalone
//! server forwards to a running app, and the in-app call are this same enum.
use crate::form::Senses;
use crate::ir::{Finding, Op, Severity};
use crate::registry::{registry, DEFAULT_FORM};
use crate::session::{Session, StageDelta};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};

/// Hard cap on live in-memory stage sessions (LRU eviction prevents unbounded growth).
pub const MAX_SESSIONS: usize = 64;
/// Maximum caller-supplied stage identifier length in Unicode scalar values.
pub const MAX_STAGE_ID_CHARS: usize = 128;
/// Maximum stage script payload size in bytes (64 KiB).
pub const MAX_SOURCE_BYTES: usize = 64 * 1024;
/// Maximum stage script line count per request.
pub const MAX_SOURCE_LINES: usize = 500;

/// `tools/list`, verbatim. A literal: it cannot grow with the registry.
pub const TOOLS_JSON: &str = include_str!("tools.json");

/// Sent once as the MCP server's `instructions`; use `primer("load_skill")` in-app.
pub const PRIMER: &str = "The stage is where you show instead of tell. Write plain lines, one action each. `scene \"Title\"` starts a picture, `beat` pauses, `beat wait:ID` holds for the learner, and `@form` switches how you express the idea: a diagram, a sound, a motion, a touch, a game. Bare lines draw on the board. Before specialized forms, call stage_find to pick the best form, and prefer one the learner has not just had. Give every object a short id and reuse it to change that object later.";

/// Renders the shared stage primer naming whichever help tool the host exposes (`stage_find` or `load_skill`).
pub fn primer(help_tool: &str) -> String {
    PRIMER.replace("stage_find", help_tool)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LookMode {
    #[default]
    Summary,
    Audit,
    Filmstrip,
    Onion,
    Diff,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EditMode {
    #[default]
    Replace,
    Append,
    Remove,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "tool", rename_all = "snake_case")]
pub enum StageRequest {
    StageShow {
        aim: String,
        form: String,
        source: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        edit: Option<EditMode>,
    },
    StageFind {
        need: String,
    },
    StageLook {
        stage_id: String,
        #[serde(default)]
        mode: LookMode,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        beat: Option<u32>,
    },
}

impl StageRequest {
    /// From an MCP `tools/call`: the tool name is the tag.
    pub fn from_call(name: &str, arguments: Value) -> Result<Self, String> {
        let mut object = match arguments {
            Value::Object(map) => map,
            Value::Null => Default::default(),
            _ => return Err("arguments must be an object".into()),
        };
        object.insert("tool".into(), Value::String(name.into()));
        serde_json::from_value(Value::Object(object)).map_err(|e| e.to_string())
    }

    /// Validates caller-supplied bounds (stage ID length, script size, line count).
    pub fn validate(&self) -> Result<(), String> {
        match self {
            StageRequest::StageShow { id, source, .. } => {
                if let Some(stage_id) = id {
                    let chars = stage_id.chars().count();
                    if chars > MAX_STAGE_ID_CHARS {
                        return Err(format!(
                            "stage id exceeds maximum length of {MAX_STAGE_ID_CHARS} characters ({chars})"
                        ));
                    }
                }
                if source.len() > MAX_SOURCE_BYTES {
                    return Err(format!(
                        "stage source exceeds maximum size of {MAX_SOURCE_BYTES} bytes ({})",
                        source.len()
                    ));
                }
                let lines = source.lines().count();
                if lines > MAX_SOURCE_LINES {
                    return Err(format!(
                        "stage source exceeds maximum of {MAX_SOURCE_LINES} lines ({lines})"
                    ));
                }
                Ok(())
            }
            StageRequest::StageLook { stage_id, .. } => {
                let chars = stage_id.chars().count();
                if chars > MAX_STAGE_ID_CHARS {
                    return Err(format!(
                        "stage_id exceeds maximum length of {MAX_STAGE_ID_CHARS} characters ({chars})"
                    ));
                }
                Ok(())
            }
            StageRequest::StageFind { .. } => Ok(()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StageResponse {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stage_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rev: Option<u32>,
    /// What the model reads back: a compact summary, a text/occupancy map, an audit report, or help.
    pub text: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fix: Vec<Finding>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub better_form_hint: Option<String>,
    /// A PNG filmstrip, base64. Only a host with eyes fills it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub film_png: Option<String>,
}

/// Where a session's output goes. The app sends tutor events and saves versions; the standalone
/// server pushes to its `ui://` view or forwards the request to a running app.
pub trait StageHost {
    fn deliver(&mut self, delta: &StageDelta);
    /// What this host can make a learner perceive.
    fn senses(&self) -> Senses {
        Senses::ALL
    }
    /// A PNG filmstrip of the stage as drawn, base64. `None` where nothing can rasterize.
    fn film(&mut self, _session: &Session, _beat: Option<u32>) -> Option<String> {
        None
    }
}

#[derive(Default)]
pub struct Stages {
    sessions: HashMap<String, Session>,
    lru: VecDeque<String>,
    next: u32,
}

impl Stages {
    pub fn session(&self, id: &str) -> Option<&Session> {
        self.sessions.get(id)
    }

    pub fn session_count(&self) -> usize {
        self.sessions.len()
    }

    pub fn session_mut(&mut self, id: &str) -> Option<&mut Session> {
        if self.sessions.contains_key(id) {
            self.touch(id);
        }
        self.sessions.get_mut(id)
    }

    /// The stage called `id`, or a new one under it or under a fresh id.
    pub fn open(&mut self, id: Option<String>) -> &mut Session {
        // A generated id never lands on a sheet someone else named.
        let id = id.unwrap_or_else(|| loop {
            self.next += 1;
            let id = format!("s{}", self.next);
            if !self.sessions.contains_key(&id) {
                break id;
            }
        });
        if !self.sessions.contains_key(&id) {
            self.evict_if_full();
        }
        self.touch(&id);
        self.sessions.entry(id.clone()).or_insert_with(|| Session::new(id))
    }

    fn touch(&mut self, id: &str) {
        if let Some(pos) = self.lru.iter().position(|k| k == id) {
            self.lru.remove(pos);
        }
        self.lru.push_back(id.to_string());
    }

    fn evict_if_full(&mut self) {
        while self.sessions.len() >= MAX_SESSIONS {
            if let Some(oldest) = self.lru.pop_front() {
                self.sessions.remove(&oldest);
            } else {
                break;
            }
        }
    }

    pub fn handle(&mut self, request: StageRequest, host: &mut dyn StageHost) -> StageResponse {
        if let Err(err) = request.validate() {
            return StageResponse {
                ok: false,
                stage_id: None,
                rev: None,
                text: err,
                fix: Vec::new(),
                better_form_hint: None,
                film_png: None,
            };
        }
        match request {
            StageRequest::StageFind { need } => StageResponse {
                ok: true,
                stage_id: None,
                rev: None,
                text: registry().help(Some(&need), host.senses()),
                fix: Vec::new(),
                better_form_hint: None,
                film_png: None,
            },
            StageRequest::StageShow { aim, form, source, id, edit } => {
                let requested_edit = if id.is_some() {
                    edit.unwrap_or(EditMode::Replace)
                } else {
                    EditMode::Append
                };
                if matches!(requested_edit, EditMode::Remove) {
                    let Some(target) = id else {
                        return StageResponse {
                            ok: false,
                            stage_id: None,
                            rev: None,
                            text: "edit:remove requires an existing stage id.".into(),
                            fix: Vec::new(),
                            better_form_hint: None,
                            film_png: None,
                        };
                    };
                    if let Some(mut session) = self.sessions.remove(&target) {
                        if let Some(pos) = self.lru.iter().position(|k| k == &target) {
                            self.lru.remove(pos);
                        }
                        for delta in session.reset_for_replace() {
                            host.deliver(&delta);
                        }
                        let rev = session.bump_rev();
                        return StageResponse {
                            ok: true,
                            stage_id: Some(target),
                            rev: Some(rev),
                            text: "Removed stage.".into(),
                            fix: Vec::new(),
                            better_form_hint: None,
                            film_png: None,
                        };
                    }
                    return StageResponse {
                        ok: false,
                        stage_id: Some(target),
                        rev: None,
                        text: "No such stage.".into(),
                        fix: Vec::new(),
                        better_form_hint: None,
                        film_png: None,
                    };
                }

                let is_existing = id.as_ref().is_some_and(|id| self.sessions.contains_key(id));
                let session = self.open(id);
                let stage_id = session.stage_id().to_string();
                let before = session.document();

                let mut drawn = 0;
                if is_existing && matches!(requested_edit, EditMode::Replace) {
                    for delta in session.reset_for_replace() {
                        drawn += delta.ops.len();
                        host.deliver(&delta);
                    }
                }
                let script = wrap_with_form(&form, &source);
                // A tool call is a complete thought: its last line counts without a trailing newline.
                for delta in session.feed(&script).into_iter().chain(session.finish()) {
                    drawn += delta.ops.len();
                    host.deliver(&delta);
                }
                session.record_since(&before);
                let rev = session.bump_rev();
                let fix: Vec<Finding> = session
                    .findings()
                    .into_iter()
                    .filter(|f| f.severity != Severity::Repaired)
                    .collect();
                let object_count = session
                    .scene()
                    .iter()
                    .filter(|(_, op)| op.key().is_some())
                    .count();
                let better_form_hint = if form.trim().is_empty() || form.trim().eq_ignore_ascii_case(DEFAULT_FORM) {
                    registry()
                        .suggest_better_form(&aim, host.senses())
                        .map(|better| format!("Consider form \"{better}\" (call stage_find)."))
                } else {
                    None
                };
                StageResponse {
                    ok: !fix.iter().any(|f| f.severity == Severity::Error),
                    stage_id: Some(stage_id.clone()),
                    rev: Some(rev),
                    text: format!(
                        "{drawn} changes, {object_count} objects on stage \"{stage_id}\" (rev {rev})."
                    ),
                    fix,
                    better_form_hint,
                    film_png: None,
                }
            }
            StageRequest::StageLook { stage_id, mode, beat } => {
                if self.sessions.contains_key(&stage_id) {
                    self.touch(&stage_id);
                }
                let Some(session) = self.sessions.get(&stage_id) else {
                    return StageResponse {
                        ok: false,
                        stage_id: Some(stage_id),
                        rev: None,
                        text: "No such stage. Start one with stage_show.".into(),
                        fix: Vec::new(),
                        better_form_hint: None,
                        film_png: None,
                    };
                };
                let slice = session.beat_slice(beat);
                let findings = session.findings();
                let (text, film) = match mode {
                    LookMode::Summary => {
                        let mut text = crate::eyes::text_map(&slice);
                        let occ = crate::eyes::occupancy_map(&crate::layout::LayoutState::from_scene(&slice));
                        if !occ.is_empty() {
                            text.push_str(&occ);
                        }
                        (text, None)
                    }
                    LookMode::Audit => (
                        crate::eyes::audit_report(&findings, session.layout()),
                        None,
                    ),
                    LookMode::Filmstrip => {
                        let mut text = crate::eyes::text_map(&slice);
                        let occ = crate::eyes::occupancy_map(&crate::layout::LayoutState::from_scene(&slice));
                        if !occ.is_empty() {
                            text.push_str(&occ);
                        }
                        (text, host.film(session, beat))
                    }
                    LookMode::Onion => {
                        let max_beat = session
                            .scene()
                            .iter()
                            .filter_map(|(_, op)| match op {
                                Op::Beat { n } | Op::Gate { n, .. } => Some(*n),
                                _ => None,
                            })
                            .max()
                            .unwrap_or(0);
                        let header = match beat {
                            Some(b) => {
                                let prev = b.checked_sub(1).filter(|p| *p >= 1);
                                let next = (max_beat > b).then_some(b + 1);
                                let prev_s = prev.map_or_else(|| "none".into(), |p| p.to_string());
                                let next_s = next.map_or_else(|| "none".into(), |n| n.to_string());
                                format!("onion: beat {b} (prev: {prev_s}, next: {next_s})\n")
                            }
                            None => format!("onion: latest (beats: {max_beat})\n"),
                        };
                        let mut text = format!("{header}{}", crate::eyes::text_map(&slice));
                        let occ = crate::eyes::occupancy_map(&crate::layout::LayoutState::from_scene(&slice));
                        if !occ.is_empty() {
                            text.push_str(&occ);
                        }
                        (text, host.film(session, beat))
                    }
                    LookMode::Diff => (
                        crate::eyes::diff_report(session.prev_scene(), session.scene()),
                        None,
                    ),
                };
                StageResponse {
                    ok: true,
                    stage_id: Some(stage_id),
                    rev: Some(session.rev()),
                    text,
                    fix: findings,
                    better_form_hint: None,
                    film_png: film,
                }
            }
        }
    }
}

fn wrap_with_form(form: &str, source: &str) -> String {
    let f = form.trim();
    if f.is_empty() || f.eq_ignore_ascii_case(DEFAULT_FORM) {
        return source.to_string();
    }
    let first_non_empty = source
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty() && !l.starts_with('#'));
    if first_non_empty.is_some_and(|l| l.starts_with('@')) {
        return source.to_string();
    }
    let header_id = registry().get(f).map_or(f, |entry| entry.card().id);
    // Keep any leading `scene "..."` lines outside the `@form` block.
    let mut out = String::new();
    let mut inserted = false;
    for line in source.lines() {
        let trimmed = line.trim();
        if !inserted && !trimmed.is_empty() && !trimmed.starts_with('#') && !trimmed.starts_with("scene ") {
            out.push('@');
            out.push_str(header_id);
            out.push('\n');
            inserted = true;
        }
        out.push_str(line);
        out.push('\n');
    }
    if !inserted {
        out.push('@');
        out.push_str(header_id);
        out.push('\n');
    }
    out
}

/// The tools as a host wants them: `{"tools":[...]}`.
pub fn tools_list() -> Value {
    json!({ "tools": serde_json::from_str::<Value>(TOOLS_JSON).expect("tools.json is valid JSON") })
}
