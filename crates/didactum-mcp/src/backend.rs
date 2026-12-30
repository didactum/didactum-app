//! `SheetHostBackend` trait + `InMemoryBackend` (standalone/file-backed) + `ControlSockBackend`
//! (live `control.sock` forwarder).

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use stage::layout::LayoutState;
use stage::registry::DEFAULT_FORM;
use stage::{
    registry, Finding, LookMode, Op, Senses, Session, Severity, StageDelta, StageHost,
    StageInteraction, StageRequest, Stages,
};
use tokio::sync::{broadcast, Notify};

use crate::eyes::{
    analyze_session_visuals, format_visual_tells, onion_beat_summary, redact_findings,
    render_filmstrip_png_b64, try_render_filmstrip_png_b64, try_render_onion_png_b64,
};
use crate::ipc::ControlSockClient;
use crate::pedagogy::Tier2Context;
use crate::spoilers::strip_spoilers;
use crate::tools::{
    ExpressArgs, ExpressEdit, FlashcardInput, LookArgs, QuizQuestionInput, ReadArgs, ReadView,
    RecordArgs, RecordKind,
};

/// Expand adjacent single-letter variables (`ab` -> `a*b`) inside a math segment.
fn expand_math_segment(segment: &str, single_vars: &std::collections::BTreeSet<char>) -> String {
    let base = segment.replace("\\cdot", "*").replace("\\times", "*");
    if single_vars.len() < 2 {
        return base;
    }
    let mut expanded = String::with_capacity(base.len() + 4);
    let chars: Vec<char> = base.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i].is_ascii_alphabetic() {
            let start = i;
            while i < chars.len() && chars[i].is_ascii_alphabetic() {
                i += 1;
            }
            let word: String = chars[start..i].iter().collect();
            let next_is_call = chars.get(i) == Some(&'(');
            let is_builtin = matches!(
                word.as_str(),
                "sin" | "cos" | "tan" | "log" | "ln" | "exp" | "abs" | "sqrt" | "pi"
            );
            if !next_is_call
                && !is_builtin
                && word.len() >= 2
                && word.chars().all(|c| single_vars.contains(&c))
            {
                for (idx, c) in word.chars().enumerate() {
                    if idx > 0 {
                        expanded.push('*');
                    }
                    expanded.push(c);
                }
            } else {
                expanded.push_str(&word);
            }
        } else {
            expanded.push(chars[i]);
            i += 1;
        }
    }
    expanded
}

/// Normalizes simple LaTeX math notation inside a quoted `write`/`step` line while preserving
/// `$...$` delimiters so `truth::cas` can decide annotated lines on their `$...$` span.
fn normalize_stage_math_line(raw: &str, single_vars: &std::collections::BTreeSet<char>) -> String {
    let Some(q1) = raw.find('"') else {
        return raw.replace("\\cdot", "*").replace("\\times", "*");
    };
    let Some(rel_q2) = raw[q1 + 1..].find('"') else {
        return raw.replace("\\cdot", "*").replace("\\times", "*");
    };
    let q2 = q1 + 1 + rel_q2;
    let body = &raw[q1 + 1..q2];
    let normalized = if body.contains('$') {
        let mut out = String::with_capacity(body.len() + 4);
        let bytes = body.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'$' {
                let dlen = if i + 1 < bytes.len() && bytes[i + 1] == b'$' { 2 } else { 1 };
                let start = i + dlen;
                let mut j = start;
                let mut end = None;
                while j + dlen <= bytes.len() {
                    if (dlen == 2 && bytes[j] == b'$' && bytes[j + 1] == b'$')
                        || (dlen == 1 && bytes[j] == b'$')
                    {
                        end = Some(j);
                        break;
                    }
                    j += 1;
                }
                if let Some(e) = end {
                    out.push_str(&body[i..start]);
                    out.push_str(&expand_math_segment(&body[start..e], single_vars));
                    out.push_str(&body[e..e + dlen]);
                    i = e + dlen;
                    continue;
                }
            }
            let ch = body[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
        out
    } else {
        expand_math_segment(body, single_vars)
    };
    format!("{}\"{normalized}\"{}", &raw[..q1], &raw[q2 + 1..])
}

fn collect_single_letter_vars_in(text: &str, out: &mut std::collections::BTreeSet<char>) {
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i].is_ascii_alphabetic() {
            let start = i;
            while i < chars.len() && chars[i].is_ascii_alphabetic() {
                i += 1;
            }
            if i - start == 1 {
                out.insert(chars[start]);
            }
        } else {
            i += 1;
        }
    }
}

fn collect_single_letter_vars(raw: &str, out: &mut std::collections::BTreeSet<char>) {
    if let Some(q1) = raw.find('"') {
        if let Some(rel_q2) = raw[q1 + 1..].find('"') {
            let body = &raw[q1 + 1..q1 + 1 + rel_q2];
            if body.contains('$') {
                let bytes = body.as_bytes();
                let mut i = 0;
                while i < bytes.len() {
                    if bytes[i] == b'$' {
                        let dlen = if i + 1 < bytes.len() && bytes[i + 1] == b'$' { 2 } else { 1 };
                        let start = i + dlen;
                        let mut j = start;
                        let mut end = None;
                        while j + dlen <= bytes.len() {
                            if (dlen == 2 && bytes[j] == b'$' && bytes[j + 1] == b'$')
                                || (dlen == 1 && bytes[j] == b'$')
                            {
                                end = Some(j);
                                break;
                            }
                            j += 1;
                        }
                        if let Some(e) = end {
                            collect_single_letter_vars_in(&body[start..e], out);
                            i = e + dlen;
                            continue;
                        }
                    }
                    i += 1;
                }
            } else {
                collect_single_letter_vars_in(body, out);
            }
        }
    }
}

/// Pre-flight Class-B verification of a Living Sheet / Stage script via `crates/truth`.
///
/// Checks:
/// - `mark <id> lie` derivation chains (`truth::verify_math_lie`)
/// - Molecular formula vs SMILES/atom declarations (`truth::verify_formula_match`, `truth::is_valid_element`)
/// - Chemical equation stoichiometry (`truth::verify_equation_balance`)
/// - SI unit equations & conversions (`truth::verify_equation_units`)
/// - Explicit `eq`/`assert`/`verify`/`conserve`/`bet` directives (`truth::verify_batch`)
///
/// Returns 1-indexed `Finding { severity: Severity::Error, line, message }` for every refuted
/// claim so broken lies, molecules, equations, or units are rejected with clear repair hints
/// before reaching the learner.
pub fn verify_stage_source_truth(source: &str) -> Vec<Finding> {
    let raw_lines: Vec<&str> = source.lines().collect();
    let has_lie_directive = raw_lines.iter().any(|l| {
        let t = l.trim();
        t.starts_with("mark ") && t.split_whitespace().any(|w| w.eq_ignore_ascii_case("lie"))
    });

    let mut findings = Vec::new();
    let mut normalized_lines: Vec<String> = Vec::with_capacity(raw_lines.len());
    let mut active_form: Option<String> = None;
    let mut single_vars = std::collections::BTreeSet::new();

    for (idx, &raw) in raw_lines.iter().enumerate() {
        let line_no = idx + 1;
        let trimmed = raw.trim();

        if let Some(rest) = trimmed.strip_prefix('@') {
            let tok = rest.split_whitespace().next().unwrap_or("");
            if tok.eq_ignore_ascii_case("end") {
                active_form = None;
            } else if !tok.is_empty() && !tok.eq_ignore_ascii_case("board") {
                active_form = Some(tok.to_ascii_lowercase());
            }
            normalized_lines.push(String::new());
            continue;
        }

        if let Some(form) = active_form.as_deref() {
            if form == "chem.molecule" {
                let parts: Vec<&str> = trimmed.split_whitespace().collect();
                if parts.first().is_some_and(|w| w.eq_ignore_ascii_case("atom")) && parts.len() >= 3 {
                    let elem = parts[2];
                    if !truth::is_valid_element(elem) {
                        findings.push(Finding {
                            severity: Severity::Error,
                            line: line_no as u32,
                            message: format!(
                                "Line {line_no}: unknown chemical element `{elem}` in `@chem.molecule`. Repair: use a valid IUPAC element symbol (e.g. C, H, N, O)."
                            ),
                        });
                    }
                    normalized_lines.push(String::new());
                    continue;
                }
                let first_lower = parts.first().map(|s| s.to_ascii_lowercase()).unwrap_or_default();
                if matches!(first_lower.as_str(), "formula" | "mol" | "molecule" | "smiles") {
                    normalized_lines.push(raw.to_string());
                    continue;
                }
            }
            // Non-truth form blocks (`@shader.*`, `@audio.*`, `@haptics.*`, `@arch.*`, `@study.*`)
            normalized_lines.push(String::new());
            continue;
        }

        let verb = trimmed
            .split_whitespace()
            .next()
            .unwrap_or("")
            .to_ascii_lowercase();
        if truth::classify_line(raw) != truth::TruthClass::ClassB {
            if has_lie_directive && matches!(verb.as_str(), "write" | "step" | "put") {
                normalized_lines.push(raw.to_string());
            } else {
                normalized_lines.push(String::new());
            }
            continue;
        }
        let should_verify = match verb.as_str() {
            "write" | "step" | "mark" => has_lie_directive,
            "eq" | "assert" | "verify" | "check" | "chem" | "rxn" | "reaction" | "balance"
            | "formula" | "mol" | "molecule" | "smiles" | "unit" | "units" | "dim" | "convert"
            | "conserve" | "conservation" | "bet" | "compute" | "readout" | "steepest" => true,
            _ => false,
        };
        if should_verify {
            if matches!(verb.as_str(), "write" | "step") {
                collect_single_letter_vars(raw, &mut single_vars);
                normalized_lines.push(normalize_stage_math_line(raw, &single_vars));
            } else {
                normalized_lines.push(raw.to_string());
            }
        } else {
            normalized_lines.push(String::new());
        }
    }

    let batch_refs: Vec<&str> = normalized_lines.iter().map(String::as_str).collect();
    let report = truth::verify_batch(&batch_refs);
    for verdict in report.refutations {
        if let truth::TruthVerdict::Refuted {
            line,
            reason,
            expected,
            got,
            fix_hint,
        } = verdict
        {
            findings.push(Finding {
                severity: Severity::Error,
                line: line as u32,
                message: format!(
                    "Line {line}: {reason} (expected {expected}, got {got}). Repair: {fix_hint}"
                ),
            });
        }
    }

    findings
}

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Distilled behavioral atom returned when `express` waits on a learner gate (`beat wait:` / `lie` / `play`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LearnerAtom {
    /// Atom category: `"prediction"`, `"lie"`, `"explore"`, or `"action"`.
    pub kind: String,
    /// Compact distilled representation (e.g. `prediction id=slope value=1.57 gap=1.57`).
    pub summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interaction: Option<StageInteraction>,
}

/// Output of `express`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExpressOutcome {
    pub ok: bool,
    pub sheet_id: String,
    pub rev: u32,
    pub summary: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub audit_findings: Vec<Finding>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub forms_used: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waiting_gate: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub learner_atoms: Vec<LearnerAtom>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub deltas: Vec<StageDelta>,
}

/// Output of `look`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LookOutcome {
    pub ok: bool,
    pub sheet_id: String,
    pub rev: u32,
    pub mode: LookMode,
    pub text: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub audit_findings: Vec<Finding>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filmstrip_png_b64: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub contrast_hint: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub overlap_pairs: Vec<(String, String)>,
}

/// Snapshot of a sheet's public, pre-reveal-safe state for resources (`didactum://sheet/{id}/log`
/// and `ui://didactum/sheet/preview`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SheetSnapshot {
    pub sheet_id: String,
    pub rev: u32,
    pub title: String,
    pub log: Vec<StageDelta>,
    pub text_summary: String,
    pub forms_used: Vec<String>,
}

/// Resource update notification emitted when sheets or study memory mutate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResourceUpdateEvent {
    pub uri: String,
}

/// Core async abstraction decoupling the MCP server from storage/runtime:
/// - `InMemoryBackend` runs standalone (in-memory or JSON file-backed) for tests and offline use.
/// - `ControlSockBackend` forwards to a running `Didactum.app` via `control.sock`.
pub trait SheetHostBackend: Send + Sync {
    fn express(&self, args: ExpressArgs) -> BoxFuture<'_, Result<ExpressOutcome, String>>;
    fn look(&self, args: LookArgs) -> BoxFuture<'_, Result<LookOutcome, String>>;
    fn read(&self, args: ReadArgs) -> BoxFuture<'_, Result<Value, String>>;
    fn record(&self, args: RecordArgs) -> BoxFuture<'_, Result<Value, String>>;
    fn plan(&self, args: Value) -> BoxFuture<'_, Result<Value, String>>;
    fn make(&self, args: Value) -> BoxFuture<'_, Result<Value, String>>;
    fn control(&self, method: &str, args: Value) -> BoxFuture<'_, Result<Value, String>>;
    fn set_client_name(&self, _name: Option<String>) {}
    fn sheet_snapshot(&self, sheet_id: Option<&str>) -> BoxFuture<'_, Option<SheetSnapshot>>;
    fn list_sheet_ids(&self) -> BoxFuture<'_, Vec<String>>;
    fn tier2_context(&self) -> BoxFuture<'_, Tier2Context>;
    fn subscribe_updates(&self) -> broadcast::Receiver<ResourceUpdateEvent>;
    /// Whether this backend holds the sheets itself and so can edit them by typed command.
    fn has_stage_commands(&self) -> bool {
        false
    }
    fn stage_command(&self, _name: &str, _args: Value) -> BoxFuture<'_, Result<Value, String>> {
        Box::pin(async { Err("Sheet history is not available while connected to the running app.".to_string()) })
    }
}

// ---------------------------------------------------------------------------
// Standalone InMemoryBackend (with optional JSON file persistence)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredExplainer {
    id: String,
    title: String,
    subject: String,
    topic: String,
    summary: String,
    content: String,
    mastery: f64,
    links: Vec<StoredLink>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredLink {
    target_id: String,
    relation: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredFlashcard {
    id: String,
    explainer_id: Option<String>,
    subject: String,
    topic: String,
    front: String,
    back: String,
    hint: Option<String>,
    due: bool,
    retrievability: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredMisconception {
    id: String,
    concept: String,
    belief: String,
    correction: String,
    occurrences: u32,
    resolved: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredQuiz {
    id: String,
    title: String,
    subject: String,
    questions: Vec<QuizQuestionInput>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredProfile {
    configured: bool,
    learner_name: Option<String>,
    level: Option<String>,
    language: Option<String>,
    exam_date: Option<String>,
    goals: Option<String>,
}

impl Default for StoredProfile {
    fn default() -> Self {
        Self {
            configured: false,
            learner_name: None,
            level: None,
            language: Some("en".into()),
            exam_date: None,
            goals: None,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct MemoryStore {
    explainers: BTreeMap<String, StoredExplainer>,
    flashcards: Vec<StoredFlashcard>,
    misconceptions: Vec<StoredMisconception>,
    quizzes: Vec<StoredQuiz>,
    conversations: Vec<Value>,
    attachments: BTreeMap<String, Value>,
    profile: StoredProfile,
    recent_forms: VecDeque<String>,
    app_settings: Value,
    active_provider: String,
    active_model: String,
    kiosk_enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct InMemoryArcStep {
    purpose: String,
    kind: String,
    title: String,
    artifact_id: Option<String>,
    done: Option<String>,
    #[serde(default)]
    passive: bool,
}

fn in_memory_step_is_passive(kind: &str, html: Option<&str>) -> bool {
    match kind {
        "cheatsheet" | "explainer" | "board" => true,
        "lesson" => html.is_none_or(|h| {
            let lower = h.to_ascii_lowercase();
            !lower.contains("<didactum-stepper")
                && !lower.contains("<didactum-quiz")
                && !lower.contains("<didactum-test")
                && !lower.contains("<didactum-flashcards")
        }),
        _ => false,
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct InMemoryArc {
    goal: String,
    steps: Vec<InMemoryArcStep>,
}

impl InMemoryArc {
    fn next_unmade(&self) -> Option<usize> {
        self.steps
            .iter()
            .position(|s| s.artifact_id.is_none() && s.done.is_none())
    }

    fn as_view_steps(&self) -> Vec<protocol::arc_now::ArcStepView<'_>> {
        self.steps
            .iter()
            .map(|s| protocol::arc_now::ArcStepView {
                purpose: &s.purpose,
                kind: &s.kind,
                title: &s.title,
                has_artifact: s.artifact_id.is_some(),
                done: s.done.as_deref(),
                passive: s.passive || matches!(s.kind.as_str(), "cheatsheet" | "explainer" | "board"),
                // Outside agents receive the learner's messages in their own chat rather than
                // Didactum's composer, so passive steps always expose the passive-step NOW line.
                learner_replied: true,
                building: false,
            })
            .collect()
    }

    fn now_line(&self) -> String {
        let steps = self.as_view_steps();
        protocol::arc_now::compute_arc_now_line(&protocol::arc_now::ArcNowView {
            goal: &self.goal,
            steps: &steps,
            paused: false,
            closed: false,
        })
    }

    fn render_tail(&self) -> String {
        let steps = self.as_view_steps();
        protocol::arc_now::render_arc_tail(&protocol::arc_now::ArcNowView {
            goal: &self.goal,
            steps: &steps,
            paused: false,
            closed: false,
        })
    }
}

struct InMemoryState {
    stages: Stages,
    latest_sheet_id: Option<String>,
    memory: MemoryStore,
    arc: Option<InMemoryArc>,
    /// Queued learner interaction atoms per sheet_id for `wait_for_learner`.
    pending_atoms: HashMap<String, Vec<LearnerAtom>>,
    next_id: u64,
}

impl InMemoryState {
    fn new() -> Self {
        let mut memory = MemoryStore {
            app_settings: json!({
                "offlineMode": false,
                "telemetryEnabled": false,
                "theme": "dark",
                "skin": "modern",
                "thinkingEnabled": false,
                "onboardingCompleted": true
            }),
            active_provider: "local_engine".into(),
            active_model: "Qwen4-35B-A3B-oQ4e-mtp".into(),
            kiosk_enabled: false,
            ..MemoryStore::default()
        };
        // Seed one minimal conversation entry so `conversations` view is realistic out of the box.
        memory.conversations.push(json!({
            "id": "conv-welcome",
            "title": "Living Sheet Session",
            "messageCount": 0
        }));
        Self {
            stages: Stages::default(),
            latest_sheet_id: None,
            memory,
            arc: None,
            pending_atoms: HashMap::new(),
            next_id: 1,
        }
    }

    fn alloc_id(&mut self, prefix: &str) -> String {
        let id = format!("{prefix}-{}", self.next_id);
        self.next_id += 1;
        id
    }

    fn push_recent_form(&mut self, form: &str) {
        let mut history = sheet_log::FormHistory::new();
        for existing in &self.memory.recent_forms {
            history.record(existing);
        }
        let clean = form.trim();
        if clean.is_empty() || self.memory.recent_forms.back().map(String::as_str) == Some(clean) {
            return;
        }
        history.record(clean);
        self.memory.recent_forms = history.last_forms(8).into_iter().collect();
    }
}

#[derive(Default)]
struct DefaultEyesHost {
    deltas: Vec<StageDelta>,
}

impl StageHost for DefaultEyesHost {
    fn deliver(&mut self, delta: &StageDelta) {
        self.deltas.push(delta.clone());
    }

    fn senses(&self) -> Senses {
        Senses::ALL
    }

    fn film(&mut self, session: &Session, beat: Option<u32>) -> Option<String> {
        render_filmstrip_png_b64(session, beat)
    }
}

/// Standalone in-memory (and optionally JSON-file-persisted) backend for `DidactumMcpServer`.
pub struct InMemoryBackend {
    state: Arc<Mutex<InMemoryState>>,
    updates_tx: broadcast::Sender<ResourceUpdateEvent>,
    learner_notify: Arc<Notify>,
    wait_timeout: Duration,
    persist_path: Option<PathBuf>,
}

impl Default for InMemoryBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl InMemoryBackend {
    pub fn new() -> Self {
        let (updates_tx, _) = broadcast::channel(64);
        Self {
            state: Arc::new(Mutex::new(InMemoryState::new())),
            updates_tx,
            learner_notify: Arc::new(Notify::new()),
            wait_timeout: Duration::from_millis(50),
            persist_path: None,
        }
    }

    /// Creates a file-backed backend that loads existing study memory from `path` (if present)
    /// and flushes after every `record` write.
    pub fn with_persistence(path: PathBuf) -> Self {
        let backend = Self::new();
        if let Ok(raw) = std::fs::read(&path) {
            if let Ok(loaded) = serde_json::from_slice::<MemoryStore>(&raw) {
                if let Ok(mut guard) = backend.state.lock() {
                    guard.memory = loaded;
                }
            }
        }
        Self {
            persist_path: Some(path),
            ..backend
        }
    }

    /// Configures how long `express(wait_for_learner=true)` blocks awaiting learner atoms before
    /// returning in a resumable `waiting_gate` state.
    pub fn with_wait_timeout(mut self, timeout: Duration) -> Self {
        self.wait_timeout = timeout;
        self
    }

    /// Injects a learner interaction (prediction, lie hunt, slider trace, or action) for `sheet_id` and
    /// immediately wakes any `express` call currently waiting on that sheet's gate.
    pub fn submit_learner_interaction(&self, sheet_id: &str, interaction: StageInteraction) {
        let atom = distill_interaction(sheet_id, interaction);
        {
            let mut guard = self.state.lock().expect("backend state poisoned");
            guard
                .pending_atoms
                .entry(sheet_id.to_string())
                .or_default()
                .push(atom);
        }
        self.learner_notify.notify_waiters();
        let _ = self.updates_tx.send(ResourceUpdateEvent {
            uri: format!("didactum://sheet/{sheet_id}/log"),
        });
    }

    /// Seeds an attachment record (useful for tests and standalone demos).
    pub fn seed_attachment(&self, id: &str, payload: Value) {
        let mut guard = self.state.lock().expect("backend state poisoned");
        guard.memory.attachments.insert(id.to_string(), payload);
    }

    fn flush_if_persisted(&self, memory: &MemoryStore) {
        if let Some(path) = &self.persist_path {
            if let Some(parent) = path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            if let Ok(bytes) = serde_json::to_vec_pretty(memory) {
                let _ = std::fs::write(path, bytes);
            }
        }
    }

    fn notify_uri(&self, uri: impl Into<String>) {
        let _ = self.updates_tx.send(ResourceUpdateEvent { uri: uri.into() });
    }
}

impl SheetHostBackend for InMemoryBackend {
    fn has_stage_commands(&self) -> bool {
        true
    }

    fn stage_command(&self, name: &str, args: Value) -> BoxFuture<'_, Result<Value, String>> {
        let name = name.to_string();
        Box::pin(async move {
            let mut guard = self.state.lock().expect("backend state poisoned");
            let mut host = DefaultEyesHost::default();
            let reply = crate::commands::run(&mut guard.stages, &mut host, &name, args)?;
            let changed = reply["sheet_id"].as_str().filter(|_| crate::commands::mutates(&name));
            if let Some(sheet_id) = changed {
                guard.latest_sheet_id = Some(sheet_id.to_string());
                self.notify_uri(format!("didactum://sheet/{sheet_id}/log"));
                self.notify_uri("ui://didactum/sheet/preview");
            }
            Ok(reply)
        })
    }

    fn express(&self, args: ExpressArgs) -> BoxFuture<'_, Result<ExpressOutcome, String>> {
        Box::pin(async move {
            args.validate()?;

            // Class-B pre-flight Truth Kernel gate before mutating sheet state.
            if args.edit != ExpressEdit::Remove {
                let truth_errors = verify_stage_source_truth(&args.source);
                if !truth_errors.is_empty() {
                    let sheet_id = args.id.clone().unwrap_or_else(|| "uncommitted".to_string());
                    let summary = truth_errors
                        .iter()
                        .map(|f| f.message.as_str())
                        .collect::<Vec<_>>()
                        .join("\n");
                    return Ok(ExpressOutcome {
                        ok: false,
                        sheet_id,
                        rev: 0,
                        summary,
                        audit_findings: truth_errors,
                        forms_used: detect_forms_in_script(
                            args.form.as_deref().unwrap_or_default(),
                            &args.source,
                        ),
                        waiting_gate: None,
                        learner_atoms: Vec::new(),
                        deltas: Vec::new(),
                    });
                }
            }

            let should_wait = args.should_wait_for_learner() && args.edit != ExpressEdit::Remove;
            let requested_form = args.form.clone().unwrap_or_default();
            let detected_forms = detect_forms_in_script(&requested_form, &args.source);

            let (mut outcome, gate_id) = {
                let mut guard = self.state.lock().expect("backend state poisoned");
                let mut host = DefaultEyesHost::default();

                let stage_edit = match args.edit {
                    ExpressEdit::Create => Some(stage::EditMode::Replace),
                    ExpressEdit::Replace => Some(stage::EditMode::Replace),
                    ExpressEdit::Append => Some(stage::EditMode::Append),
                    ExpressEdit::Remove => Some(stage::EditMode::Remove),
                };

                // Map onto `stage::Stages::handle`. Notice `aim` is intentionally empty (NO-AIM).
                let req = StageRequest::StageShow {
                    aim: String::new(),
                    form: requested_form.clone(),
                    source: args.source.clone(),
                    id: args.id.clone(),
                    edit: stage_edit,
                };
                let resp = guard.stages.handle(req, &mut host);
                let sheet_id = resp.stage_id.clone().unwrap_or_default();
                let rev = resp.rev.unwrap_or(0);

                let (redacted_fix, gate_id) = if let Some(session) = guard.stages.session(&sheet_id)
                {
                    let fix = redact_findings(session.scene(), &resp.fix);
                    let gate = latest_gate_id(session.scene());
                    (fix, gate)
                } else {
                    (resp.fix.clone(), None)
                };

                if args.edit != ExpressEdit::Remove && !sheet_id.is_empty() {
                    guard.latest_sheet_id = Some(sheet_id.clone());
                    if resp.ok {
                        if let Some(arc) = guard.arc.as_mut() {
                            if let Some(idx) = arc.next_unmade() {
                                if arc.steps[idx].kind == "board" {
                                    if idx > 0 {
                                        let prev = &mut arc.steps[idx - 1];
                                        if prev.artifact_id.is_some()
                                            && prev.done.is_none()
                                            && (prev.passive || in_memory_step_is_passive(&prev.kind, None))
                                        {
                                            prev.done = Some("learner moved on".to_string());
                                        }
                                    }
                                    arc.steps[idx].artifact_id = Some(sheet_id.clone());
                                    arc.steps[idx].passive = true;
                                }
                            }
                        }
                    }
                }
                for f in &detected_forms {
                    guard.push_recent_form(f);
                }

                // Drain any learner atoms already queued for this sheet.
                let already_queued = guard
                    .pending_atoms
                    .remove(&sheet_id)
                    .unwrap_or_default();

                let outcome = ExpressOutcome {
                    ok: resp.ok,
                    sheet_id: sheet_id.clone(),
                    rev,
                    summary: resp.text,
                    audit_findings: redacted_fix,
                    forms_used: detected_forms.clone(),
                    waiting_gate: if should_wait && already_queued.is_empty() {
                        gate_id.clone()
                    } else {
                        None
                    },
                    learner_atoms: already_queued,
                    deltas: host.deltas,
                };
                (outcome, gate_id)
            };

            if !outcome.sheet_id.is_empty() {
                self.notify_uri(format!("didactum://sheet/{}/log", outcome.sheet_id));
                self.notify_uri("ui://didactum/sheet/preview");
            }

            // If a learner gate is active and we haven't received atoms yet, await up to `wait_timeout`
            // so live interactive sessions return distilled atoms directly when the learner acts.
            if should_wait
                && outcome.ok
                && outcome.learner_atoms.is_empty()
                && (gate_id.is_some() || args.has_learner_gate())
            {
                let notified = self.learner_notify.notified();
                let _ = tokio::time::timeout(self.wait_timeout, notified).await;
                let mut guard = self.state.lock().expect("backend state poisoned");
                if let Some(atoms) = guard.pending_atoms.remove(&outcome.sheet_id) {
                    if !atoms.is_empty() {
                        outcome.learner_atoms = atoms;
                        outcome.waiting_gate = None;
                    }
                }
            }

            Ok(outcome)
        })
    }

    fn look(&self, args: LookArgs) -> BoxFuture<'_, Result<LookOutcome, String>> {
        Box::pin(async move {
            let guard = self.state.lock().expect("backend state poisoned");
            let Some(session) = guard.stages.session(&args.sheet_id) else {
                return Ok(LookOutcome {
                    ok: false,
                    sheet_id: args.sheet_id,
                    rev: 0,
                    mode: args.mode,
                    text: "No such sheet. Create one with `express` first.".into(),
                    audit_findings: Vec::new(),
                    filmstrip_png_b64: None,
                    contrast_hint: None,
                    overlap_pairs: Vec::new(),
                });
            };

            let slice = scene_at_beat(session.scene(), args.beat);
            let mut findings = redact_findings(session.scene(), &session.findings());
            let diag = analyze_session_visuals(session, args.beat);
            let tells_text = format_visual_tells(&diag.tells);

            let (ok, text, film_png) = match args.mode {
                LookMode::Summary => {
                    let mut text = stage::eyes::text_map(&slice);
                    let occ = stage::eyes::occupancy_map(&LayoutState::from_scene(&slice));
                    if !occ.is_empty() {
                        text.push_str(&occ);
                    }
                    text.push_str(&format!("contrast: {}\n", diag.contrast_hint));
                    (true, text, None)
                }
                LookMode::Audit => {
                    let mut text = stage::eyes::audit_report(&findings, session.layout());
                    text.push_str(&format!("contrast: {}\n", diag.contrast_hint));
                    if !diag.overlap_pairs.is_empty() {
                        let pairs: Vec<String> = diag
                            .overlap_pairs
                            .iter()
                            .map(|(a, b)| format!("{a}<->{b}"))
                            .collect();
                        text.push_str(&format!("overlaps: {}\n", pairs.join(", ")));
                    }
                    if tells_text.is_empty() {
                        text.push_str("tells: none\n");
                    } else {
                        text.push_str(&tells_text);
                    }
                    (true, text, None)
                }
                LookMode::Filmstrip => {
                    let mut text = stage::eyes::text_map(&slice);
                    let occ = stage::eyes::occupancy_map(&LayoutState::from_scene(&slice));
                    if !occ.is_empty() {
                        text.push_str(&occ);
                    }
                    text.push_str(&format!("contrast: {}\n", diag.contrast_hint));
                    if !tells_text.is_empty() {
                        text.push_str(&tells_text);
                    }
                    match try_render_filmstrip_png_b64(session, args.beat) {
                        Ok(png) => (true, text, Some(png)),
                        Err(err) => {
                            let msg = format!("Failed to render filmstrip PNG: {err}");
                            text.push_str(&format!("error: {msg}\n"));
                            findings.push(Finding {
                                severity: Severity::Error,
                                line: 0,
                                message: msg,
                            });
                            (false, text, None)
                        }
                    }
                }
                LookMode::Onion => {
                    let mut text = onion_beat_summary(session, args.beat);
                    text.push_str(&stage::eyes::text_map(&slice));
                    let occ = stage::eyes::occupancy_map(&LayoutState::from_scene(&slice));
                    if !occ.is_empty() {
                        text.push_str(&occ);
                    }
                    text.push_str(&format!("contrast: {}\n", diag.contrast_hint));
                    if !tells_text.is_empty() {
                        text.push_str(&tells_text);
                    }
                    match try_render_onion_png_b64(session, args.beat) {
                        Ok(png) => (true, text, Some(png)),
                        Err(err) => {
                            let msg = format!("Failed to render onion PNG: {err}");
                            text.push_str(&format!("error: {msg}\n"));
                            findings.push(Finding {
                                severity: Severity::Error,
                                line: 0,
                                message: msg,
                            });
                            (false, text, None)
                        }
                    }
                }
                LookMode::Diff => {
                    let mut text = stage::eyes::diff_report(session.prev_scene(), session.scene());
                    text.push_str(&changed_beats_summary(session.prev_scene(), session.scene()));
                    (true, text, None)
                }
            };

            Ok(LookOutcome {
                ok,
                sheet_id: args.sheet_id,
                rev: session.rev(),
                mode: args.mode,
                text,
                audit_findings: findings,
                filmstrip_png_b64: film_png,
                contrast_hint: Some(diag.contrast_hint),
                overlap_pairs: diag.overlap_pairs,
            })
        })
    }

    fn read(&self, args: ReadArgs) -> BoxFuture<'_, Result<Value, String>> {
        Box::pin(async move {
            args.validate()?;
            let guard = self.state.lock().expect("backend state poisoned");
            let limit = args.limit.unwrap_or(50).min(500);
            let subject_filter = args.subject.as_deref().map(str::to_ascii_lowercase);
            let topic_filter = args.topic.as_deref().map(str::to_ascii_lowercase);
            let due_only = args.due_only.unwrap_or(false);

            let mut out = match args.view {
                ReadView::Search => {
                    let q = args
                        .query
                        .as_deref()
                        .unwrap_or("")
                        .trim()
                        .to_ascii_lowercase();
                    let mut hits = Vec::new();
                    for exp in guard.memory.explainers.values() {
                        if let Some(sub) = &subject_filter {
                            if !exp.subject.to_ascii_lowercase().contains(sub) {
                                continue;
                            }
                        }
                        if let Some(top) = &topic_filter {
                            if !exp.topic.to_ascii_lowercase().contains(top) {
                                continue;
                            }
                        }
                        if exp.title.to_ascii_lowercase().contains(&q)
                            || exp.summary.to_ascii_lowercase().contains(&q)
                            || exp.content.to_ascii_lowercase().contains(&q)
                        {
                            hits.push(json!({
                                "hitType": "explainer",
                                "id": exp.id,
                                "title": exp.title,
                                "subject": exp.subject,
                                "topic": exp.topic,
                                "snippet": exp.summary,
                                "mastery": exp.mastery
                            }));
                        }
                    }
                    for card in &guard.memory.flashcards {
                        if due_only && !card.due {
                            continue;
                        }
                        if card.front.to_ascii_lowercase().contains(&q)
                            || card.topic.to_ascii_lowercase().contains(&q)
                        {
                            hits.push(json!({
                                "hitType": "flashcard",
                                "id": card.id,
                                "subject": card.subject,
                                "topic": card.topic,
                                "front": card.front,
                                "back": card.back,
                                "snippet": card.back,
                                "due": card.due
                            }));
                        }
                    }
                    for quiz in &guard.memory.quizzes {
                        if quiz.title.to_ascii_lowercase().contains(&q)
                            || quiz.subject.to_ascii_lowercase().contains(&q)
                        {
                            hits.push(json!({
                                "hitType": "quiz",
                                "id": quiz.id,
                                "title": quiz.title,
                                "subject": quiz.subject,
                                "questions": quiz.questions
                            }));
                        }
                    }
                    hits.truncate(limit);
                    json!({ "view": "search", "query": args.query, "hits": hits })
                }
                ReadView::Explainer => {
                    let id = args.id.as_deref().unwrap_or("");
                    match guard.memory.explainers.get(id) {
                        Some(exp) => {
                            let cards: Vec<Value> = guard
                                .memory
                                .flashcards
                                .iter()
                                .filter(|c| c.explainer_id.as_deref() == Some(id))
                                .map(|c| serde_json::to_value(c).unwrap_or(Value::Null))
                                .collect();
                            json!({
                                "id": exp.id,
                                "title": exp.title,
                                "subject": exp.subject,
                                "topic": exp.topic,
                                "summary": exp.summary,
                                "content": exp.content,
                                "mastery": exp.mastery,
                                "links": exp.links,
                                "cards": cards
                            })
                        }
                        None => return Err(format!("explainer '{id}' not found")),
                    }
                }
                ReadView::DueCards => {
                    let cards: Vec<Value> = guard
                        .memory
                        .flashcards
                        .iter()
                        .filter(|c| c.due)
                        .filter(|c| {
                            subject_filter
                                .as_deref()
                                .is_none_or(|s| c.subject.to_ascii_lowercase().contains(s))
                        })
                        .filter(|c| {
                            topic_filter
                                .as_deref()
                                .is_none_or(|t| c.topic.to_ascii_lowercase().contains(t))
                        })
                        .take(limit)
                        .map(|c| serde_json::to_value(c).unwrap_or(Value::Null))
                        .collect();
                    json!({ "view": "due_cards", "count": cards.len(), "cards": cards })
                }
                ReadView::Misconceptions => {
                    let mut items: Vec<&StoredMisconception> = guard
                        .memory
                        .misconceptions
                        .iter()
                        .filter(|m| !m.resolved)
                        .filter(|m| {
                            topic_filter
                                .as_deref()
                                .is_none_or(|t| m.concept.to_ascii_lowercase().contains(t))
                        })
                        .collect();
                    items.sort_by_key(|m| std::cmp::Reverse(m.occurrences));
                    let list: Vec<Value> = items
                        .into_iter()
                        .take(limit)
                        .map(|m| serde_json::to_value(m).unwrap_or(Value::Null))
                        .collect();
                    json!({ "view": "misconceptions", "count": list.len(), "misconceptions": list })
                }
                ReadView::Syllabus => {
                    let mut by_subject: BTreeMap<&str, Vec<Value>> = BTreeMap::new();
                    for exp in guard.memory.explainers.values() {
                        by_subject.entry(&exp.subject).or_default().push(json!({
                            "id": exp.id,
                            "title": exp.title,
                            "topic": exp.topic,
                            "mastery": exp.mastery
                        }));
                    }
                    json!({ "view": "syllabus", "subjects": by_subject })
                }
                ReadView::Stats => {
                    let explainer_count = guard.memory.explainers.len();
                    let due_count = guard.memory.flashcards.iter().filter(|c| c.due).count();
                    let open_misconceptions = guard
                        .memory
                        .misconceptions
                        .iter()
                        .filter(|m| !m.resolved)
                        .count();
                    let avg_mastery = if explainer_count == 0 {
                        0.0
                    } else {
                        guard.memory.explainers.values().map(|e| e.mastery).sum::<f64>()
                            / (explainer_count as f64)
                    };
                    json!({
                        "view": "stats",
                        "explainers": explainer_count,
                        "flashcards": guard.memory.flashcards.len(),
                        "dueCards": due_count,
                        "openMisconceptions": open_misconceptions,
                        "quizzes": guard.memory.quizzes.len(),
                        "averageMastery": avg_mastery
                    })
                }
                ReadView::Conversations => {
                    let items: Vec<Value> = guard
                        .memory
                        .conversations
                        .iter()
                        .rev()
                        .take(limit)
                        .cloned()
                        .collect();
                    json!({ "view": "conversations", "conversations": items })
                }
                ReadView::Profile => serde_json::to_value(&guard.memory.profile).unwrap_or(Value::Null),
                ReadView::Retrievability => {
                    let items: Vec<Value> = guard
                        .memory
                        .flashcards
                        .iter()
                        .take(limit)
                        .map(|c| {
                            json!({
                                "id": c.id,
                                "topic": c.topic,
                                "front": c.front,
                                "back": c.back,
                                "retrievability": c.retrievability,
                                "due": c.due
                            })
                        })
                        .collect();
                    json!({ "view": "retrievability", "items": items })
                }
                ReadView::ExamReadiness => {
                    let avg_mastery = if guard.memory.explainers.is_empty() {
                        0.0
                    } else {
                        guard.memory.explainers.values().map(|e| e.mastery).sum::<f64>()
                            / (guard.memory.explainers.len() as f64)
                    };
                    let open_misconceptions = guard
                        .memory
                        .misconceptions
                        .iter()
                        .filter(|m| !m.resolved)
                        .count();
                    let quizzes: Vec<Value> = guard
                        .memory
                        .quizzes
                        .iter()
                        .map(|q| serde_json::to_value(q).unwrap_or(Value::Null))
                        .collect();
                    json!({
                        "view": "exam_readiness",
                        "examDate": guard.memory.profile.exam_date,
                        "averageMastery": avg_mastery,
                        "openMisconceptions": open_misconceptions,
                        "quizzes": quizzes
                    })
                }
                ReadView::Attachment => {
                    let id = args.id.as_deref().unwrap_or("");
                    match guard.memory.attachments.get(id) {
                        Some(att) => att.clone(),
                        None => return Err(format!("attachment '{id}' not found")),
                    }
                }
            };

            // Unconditional recursive spoiler stripping across EVERY read view!
            strip_spoilers(&mut out);
            Ok(out)
        })
    }

    fn record(&self, args: RecordArgs) -> BoxFuture<'_, Result<Value, String>> {
        Box::pin(async move {
            args.validate()?;
            let mut guard = self.state.lock().expect("backend state poisoned");
            let mut notify_uris = Vec::new();

            let result = match args.kind {
                RecordKind::Mastery => {
                    let concept = args
                        .concept
                        .clone()
                        .or_else(|| args.topic.clone())
                        .unwrap_or_default();
                    let mut misconception_id = None;
                    if let Some(belief) = args.belief.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                        if let Some(existing) = guard
                            .memory
                            .misconceptions
                            .iter_mut()
                            .find(|m| m.concept.eq_ignore_ascii_case(&concept) && !m.resolved)
                        {
                            existing.occurrences += 1;
                            existing.belief = belief.to_string();
                            if let Some(corr) = &args.correction {
                                existing.correction = corr.clone();
                            }
                            misconception_id = Some(existing.id.clone());
                        } else {
                            let id = guard.alloc_id("misc");
                            guard.memory.misconceptions.push(StoredMisconception {
                                id: id.clone(),
                                concept: concept.clone(),
                                belief: belief.to_string(),
                                correction: args.correction.clone().unwrap_or_default(),
                                occurrences: 1,
                                resolved: false,
                            });
                            misconception_id = Some(id);
                        }
                        notify_uris.push("didactum://study/misconceptions");
                    }
                    if let (Some(id), Some(score)) = (&args.id, args.mastery) {
                        if let Some(exp) = guard.memory.explainers.get_mut(id) {
                            exp.mastery = score;
                        }
                    }
                    notify_uris.push("didactum://study/stats");
                    json!({
                        "ok": true,
                        "kind": "mastery",
                        "concept": concept,
                        "misconceptionId": misconception_id,
                        "mastery": args.mastery
                    })
                }
                RecordKind::Patch => {
                    let id = args.id.unwrap_or_default();
                    let find = args.patch_find.unwrap_or_default();
                    let replace = args.patch_replace.unwrap_or_default();
                    let Some(exp) = guard.memory.explainers.get_mut(&id) else {
                        return Err(format!("explainer '{id}' not found for patch"));
                    };
                    if !exp.content.contains(&find) {
                        return Err(format!(
                            "Repair: patch_find snippet was not found in explainer '{id}'."
                        ));
                    }
                    exp.content = exp.content.replacen(&find, &replace, 1);
                    json!({ "ok": true, "kind": "patch", "id": id })
                }
                RecordKind::Link => {
                    let id = args.id.unwrap_or_default();
                    let target_id = args.target_id.unwrap_or_default();
                    let relation = args.relation.unwrap_or_default();
                    let Some(exp) = guard.memory.explainers.get_mut(&id) else {
                        return Err(format!("explainer '{id}' not found for link"));
                    };
                    exp.links.push(StoredLink {
                        target_id: target_id.clone(),
                        relation: relation.clone(),
                    });
                    json!({ "ok": true, "kind": "link", "id": id, "target_id": target_id, "relation": relation })
                }
                RecordKind::Organize => {
                    let id = args.id.unwrap_or_default();
                    let Some(exp) = guard.memory.explainers.get_mut(&id) else {
                        return Err(format!("explainer '{id}' not found for organize"));
                    };
                    if let Some(s) = args.subject {
                        exp.subject = s;
                    }
                    if let Some(t) = args.topic {
                        exp.topic = t;
                    }
                    notify_uris.push("didactum://study/syllabus");
                    json!({ "ok": true, "kind": "organize", "id": id, "subject": exp.subject, "topic": exp.topic })
                }
                RecordKind::Profile => {
                    let p = &mut guard.memory.profile;
                    if let Some(v) = args.learner_name {
                        p.learner_name = Some(v);
                    }
                    if let Some(v) = args.level {
                        p.level = Some(v);
                    }
                    if let Some(v) = args.language {
                        p.language = Some(v);
                    }
                    if let Some(v) = args.exam_date {
                        p.exam_date = Some(v);
                    }
                    if let Some(v) = args.goals {
                        p.goals = Some(v);
                    }
                    p.configured = true;
                    json!({ "ok": true, "kind": "profile", "profile": p })
                }
            };

            self.flush_if_persisted(&guard.memory);
            drop(guard);
            for uri in notify_uris {
                self.notify_uri(uri);
            }
            Ok(result)
        })
    }

    fn plan(&self, args: Value) -> BoxFuture<'_, Result<Value, String>> {
        Box::pin(async move {
            let goal = args
                .get("goal")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "Repair: `plan` requires non-empty `goal`.".to_string())?
                .to_string();
            let raw_steps = args
                .get("steps")
                .and_then(Value::as_array)
                .ok_or_else(|| "Repair: `plan` requires `steps` array (2 to 6 items).".to_string())?;
            if raw_steps.len() < 2 || raw_steps.len() > 6 {
                return Ok(json!({
                    "ok": false,
                    "error": format!("A plan needs 2 to 6 steps (got {}).", raw_steps.len()),
                    "fix": "Pass 2 to 6 steps, each with `purpose`, `kind`, and `title`."
                }));
            }
            let mut new_steps = Vec::with_capacity(raw_steps.len());
            for (idx, item) in raw_steps.iter().enumerate() {
                let purpose = item
                    .get("purpose")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| format!("Step {} missing `purpose`.", idx + 1))?
                    .to_string();
                let kind = item
                    .get("kind")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| format!("Step {} missing `kind`.", idx + 1))?
                    .to_string();
                let title = item
                    .get("title")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| format!("Step {} missing `title`.", idx + 1))?
                    .to_string();
                new_steps.push(InMemoryArcStep {
                    purpose,
                    kind,
                    title,
                    artifact_id: None,
                    done: None,
                    passive: false,
                });
            }
            let mut guard = self.state.lock().expect("backend state poisoned");
            let mut steps = Vec::new();
            if let Some(prev) = &guard.arc {
                for s in &prev.steps {
                    if s.artifact_id.is_some() || s.done.is_some() {
                        steps.push(s.clone());
                    }
                }
            }
            steps.extend(new_steps);
            let arc = InMemoryArc { goal: goal.clone(), steps };
            let step_count = arc.steps.len();
            let now = arc.now_line();
            guard.arc = Some(arc);
            Ok(json!({
                "ok": true,
                "goal": goal,
                "stepCount": step_count,
                "now": now,
            }))
        })
    }

    fn make(&self, args: Value) -> BoxFuture<'_, Result<Value, String>> {
        Box::pin(async move {
            let Some(kind) = args
                .get("kind")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                return Ok(json!({
                    "ok": false,
                    "error": "Missing `kind`.",
                    "fix": "Pass `kind` (lesson, explainer, slideshow, notebook, quiz, test, flashcards, cheatsheet)."
                }));
            };
            let title = args
                .get("title")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("Untitled")
                .to_string();
            let expected = match kind {
                "lesson" | "explainer" => "html",
                "slideshow" => "slides",
                "notebook" => "cells",
                "quiz" | "test" => "questions",
                "flashcards" => "cards",
                "cheatsheet" => "sections",
                _ => {
                    return Ok(json!({
                        "ok": false,
                        "error": format!("Unsupported kind `{kind}`."),
                        "fix": "Use lesson, explainer, slideshow, notebook, quiz, test, flashcards, or cheatsheet (boards use `express`)."
                    }));
                }
            };
            if args.get(expected).is_none_or(Value::is_null) {
                return Ok(json!({
                    "ok": false,
                    "error": format!("Kind `{kind}` requires `{expected}`."),
                    "fix": format!("Pass `{expected}` for kind `{kind}`.")
                }));
            }

            let mut guard = self.state.lock().expect("backend state poisoned");
            let mut notify_uris = Vec::new();
            let subject = args
                .get("subject")
                .and_then(Value::as_str)
                .unwrap_or("General")
                .to_string();
            let topic = args
                .get("topic")
                .and_then(Value::as_str)
                .unwrap_or(&title)
                .to_string();
            let summary = args
                .get("summary")
                .and_then(Value::as_str)
                .unwrap_or(&title)
                .to_string();
            let update_id = args
                .get("update")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let id = update_id
                .clone()
                .or_else(|| {
                    args.get("id")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                })
                .unwrap_or_else(|| guard.alloc_id(kind));

            match kind {
                "flashcards" => {
                    let raw_cards = args.get("cards").and_then(Value::as_array).cloned().unwrap_or_default();
                    let mut saved_ids = Vec::with_capacity(raw_cards.len());
                    for cv in raw_cards {
                        if let Ok(FlashcardInput { front, back, hint }) = serde_json::from_value(cv) {
                            let cid = guard.alloc_id("card");
                            guard.memory.flashcards.push(StoredFlashcard {
                                id: cid.clone(),
                                explainer_id: Some(id.clone()),
                                subject: subject.clone(),
                                topic: topic.clone(),
                                front,
                                back,
                                hint,
                                due: true,
                                retrievability: 0.45,
                            });
                            saved_ids.push(cid);
                        }
                    }
                    notify_uris.push("didactum://study/due-cards");
                    notify_uris.push("didactum://study/stats");
                }
                "quiz" => {
                    let questions: Vec<QuizQuestionInput> = args
                        .get("questions")
                        .and_then(|v| serde_json::from_value(v.clone()).ok())
                        .unwrap_or_default();
                    guard.memory.quizzes.push(StoredQuiz {
                        id: id.clone(),
                        title: title.clone(),
                        subject: subject.clone(),
                        questions,
                    });
                    notify_uris.push("didactum://study/stats");
                }
                _ => {
                    let content = args
                        .get("html")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                        .unwrap_or_else(|| args.get(expected).map(Value::to_string).unwrap_or_default());
                    guard.memory.explainers.insert(
                        id.clone(),
                        StoredExplainer {
                            id: id.clone(),
                            title: title.clone(),
                            subject: subject.clone(),
                            topic: topic.clone(),
                            summary,
                            content,
                            mastery: 0.0,
                            links: Vec::new(),
                        },
                    );
                    notify_uris.push("didactum://study/syllabus");
                    notify_uris.push("didactum://study/stats");
                }
            }

            if update_id.is_none() {
                let html_for_passive = args.get("html").and_then(Value::as_str);
                let step_passive = in_memory_step_is_passive(kind, html_for_passive);
                if let Some(arc) = guard.arc.as_mut() {
                    if let Some(idx) = arc.next_unmade() {
                        if idx > 0 {
                            let prev = &mut arc.steps[idx - 1];
                            if prev.artifact_id.is_some()
                                && prev.done.is_none()
                                && (prev.passive || in_memory_step_is_passive(&prev.kind, None))
                            {
                                prev.done = Some("learner moved on".to_string());
                            }
                        }
                        arc.steps[idx].artifact_id = Some(id.clone());
                        arc.steps[idx].passive = step_passive;
                    }
                }
            }

            self.flush_if_persisted(&guard.memory);
            drop(guard);
            for uri in notify_uris {
                self.notify_uri(uri);
            }
            Ok(json!({
                "ok": true,
                "kind": kind,
                "explainerId": id,
                "title": title,
            }))
        })
    }

    fn control(&self, _method: &str, _args: Value) -> BoxFuture<'_, Result<Value, String>> {
        Box::pin(async move { Err("no running app".to_string()) })
    }

    fn sheet_snapshot(&self, sheet_id: Option<&str>) -> BoxFuture<'_, Option<SheetSnapshot>> {
        let req_id = sheet_id.map(str::to_string);
        Box::pin(async move {
            let guard = self.state.lock().expect("backend state poisoned");
            let target_id = req_id.or_else(|| guard.latest_sheet_id.clone())?;
            let session = guard.stages.session(&target_id)?;
            let title = session
                .scene()
                .iter()
                .rev()
                .find_map(|(_, op)| match op {
                    Op::Scene { title } => Some(title.clone()),
                    _ => None,
                })
                .unwrap_or_else(|| target_id.clone());
            // Strip any pre-reveal hidden lie rationale from log ops returned via resources!
            let safe_log = redact_delta_log(session.log(), session.scene());
            let forms_used = collect_scene_forms(session.scene());
            Some(SheetSnapshot {
                sheet_id: target_id,
                rev: session.rev(),
                title,
                log: safe_log,
                text_summary: stage::eyes::text_map(session.scene()),
                forms_used,
            })
        })
    }

    fn list_sheet_ids(&self) -> BoxFuture<'_, Vec<String>> {
        Box::pin(async move {
            let guard = self.state.lock().expect("backend state poisoned");
            guard
                .latest_sheet_id
                .iter()
                .cloned()
                .collect()
        })
    }

    fn tier2_context(&self) -> BoxFuture<'_, Tier2Context> {
        Box::pin(async move {
            let guard = self.state.lock().expect("backend state poisoned");
            let due_count = guard.memory.flashcards.iter().filter(|c| c.due).count();
            let level = guard
                .memory
                .profile
                .level
                .as_deref()
                .unwrap_or("unspecified");
            let exam = guard
                .memory
                .profile
                .exam_date
                .as_deref()
                .map(|d| format!(", exam={d}"))
                .unwrap_or_default();
            let learner_state = if guard.memory.profile.configured
                || due_count > 0
                || !guard.memory.explainers.is_empty()
            {
                Some(format!(
                    "level={level}, lessons={}, due_cards={due_count}{exam}",
                    guard.memory.explainers.len()
                ))
            } else {
                None
            };
            let active_misconceptions: Vec<String> = guard
                .memory
                .misconceptions
                .iter()
                .filter(|m| !m.resolved)
                .take(3)
                .map(|m| format!("{} (belief: {})", m.concept, m.belief))
                .collect();
            let lesson_arc = guard.arc.as_ref().map(InMemoryArc::render_tail);
            Tier2Context {
                recent_forms: guard.memory.recent_forms.iter().cloned().collect(),
                learner_state,
                active_misconceptions,
                lesson_arc,
            }
        })
    }

    fn subscribe_updates(&self) -> broadcast::Receiver<ResourceUpdateEvent> {
        self.updates_tx.subscribe()
    }
}

// ---------------------------------------------------------------------------
// Live `control.sock` forwarder backend
// ---------------------------------------------------------------------------

/// Live backend forwarding RPCs over `~/Library/Application Support/didactum/control.sock`
/// to a running `Didactum.app`, while keeping local fallback read-only safety checks (such as
/// unconditional spoiler stripping on every `read` response).
pub struct ControlSockBackend {
    client: ControlSockClient,
    updates_tx: broadcast::Sender<ResourceUpdateEvent>,
}

impl ControlSockBackend {
    pub fn new(client: ControlSockClient) -> Self {
        let (updates_tx, _) = broadcast::channel(64);
        Self { client, updates_tx }
    }

    pub fn canonical() -> Self {
        Self::new(ControlSockClient::canonical())
    }

    pub fn client(&self) -> &ControlSockClient {
        &self.client
    }
}

impl SheetHostBackend for ControlSockBackend {
    fn express(&self, args: ExpressArgs) -> BoxFuture<'_, Result<ExpressOutcome, String>> {
        Box::pin(async move {
            args.validate()?;
            let params = serde_json::to_value(&args).map_err(|e| e.to_string())?;
            let reply = self
                .client
                .call("express", params)
                .await
                .map_err(|e| e.to_string())?;
            let outcome: ExpressOutcome =
                serde_json::from_value(reply).map_err(|e| format!("invalid express reply: {e}"))?;
            let _ = self.updates_tx.send(ResourceUpdateEvent {
                uri: format!("didactum://sheet/{}/log", outcome.sheet_id),
            });
            Ok(outcome)
        })
    }

    fn look(&self, args: LookArgs) -> BoxFuture<'_, Result<LookOutcome, String>> {
        Box::pin(async move {
            let params = serde_json::to_value(&args).map_err(|e| e.to_string())?;
            let reply = self
                .client
                .call("look", params)
                .await
                .map_err(|e| e.to_string())?;
            serde_json::from_value(reply).map_err(|e| format!("invalid look reply: {e}"))
        })
    }

    fn read(&self, args: ReadArgs) -> BoxFuture<'_, Result<Value, String>> {
        Box::pin(async move {
            args.validate()?;
            let params = serde_json::to_value(&args).map_err(|e| e.to_string())?;
            let mut reply = self
                .client
                .call("read", params)
                .await
                .map_err(|e| e.to_string())?;
            // Defense in depth: ALWAYS strip spoilers locally even on live IPC replies.
            strip_spoilers(&mut reply);
            Ok(reply)
        })
    }

    fn record(&self, args: RecordArgs) -> BoxFuture<'_, Result<Value, String>> {
        Box::pin(async move {
            args.validate()?;
            let params = serde_json::to_value(&args).map_err(|e| e.to_string())?;
            self.client
                .call("record", params)
                .await
                .map_err(|e| e.to_string())
        })
    }

    fn plan(&self, args: Value) -> BoxFuture<'_, Result<Value, String>> {
        Box::pin(async move {
            self.client
                .call("plan", args)
                .await
                .map_err(|e| e.to_string())
        })
    }

    fn make(&self, args: Value) -> BoxFuture<'_, Result<Value, String>> {
        Box::pin(async move {
            self.client
                .call("make", args)
                .await
                .map_err(|e| e.to_string())
        })
    }

    fn set_client_name(&self, name: Option<String>) {
        self.client.set_client_name(name);
    }

    fn control(&self, method: &str, args: Value) -> BoxFuture<'_, Result<Value, String>> {
        let rpc_method = format!("control_{method}");
        let rpc_timeout = match method {
            "act" => std::time::Duration::from_secs(75),
            "wait" => {
                let timeout_s = args
                    .get("timeout_s")
                    .and_then(Value::as_u64)
                    .unwrap_or(30)
                    .min(120);
                std::time::Duration::from_secs(timeout_s + 5)
            }
            _ => self.client.timeout(),
        };
        Box::pin(async move {
            self.client
                .call_with_timeout(&rpc_method, args, rpc_timeout)
                .await
                .map_err(|e| e.to_string())
        })
    }

    fn sheet_snapshot(&self, sheet_id: Option<&str>) -> BoxFuture<'_, Option<SheetSnapshot>> {
        let id = sheet_id.map(str::to_string);
        Box::pin(async move {
            let reply = self
                .client
                .call("sheet_snapshot", json!({ "sheet_id": id }))
                .await
                .ok()?;
            serde_json::from_value(reply).ok()
        })
    }

    fn list_sheet_ids(&self) -> BoxFuture<'_, Vec<String>> {
        Box::pin(async move {
            let Ok(reply) = self.client.call("list_sheets", json!({})).await else {
                return Vec::new();
            };
            serde_json::from_value(reply).unwrap_or_default()
        })
    }

    fn tier2_context(&self) -> BoxFuture<'_, Tier2Context> {
        Box::pin(async move {
            let Ok(reply) = self.client.call("tier2_context", json!({})).await else {
                return Tier2Context::default();
            };
            serde_json::from_value(reply).unwrap_or_default()
        })
    }

    fn subscribe_updates(&self) -> broadcast::Receiver<ResourceUpdateEvent> {
        self.updates_tx.subscribe()
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn distill_interaction(sheet_id: &str, interaction: StageInteraction) -> LearnerAtom {
    let kind = match &interaction {
        StageInteraction::Bet { .. } => "prediction",
        StageInteraction::LieHunt { .. } => "lie",
        StageInteraction::SliderTrace { .. } => "explore",
        StageInteraction::Action { .. } => "action",
    }
    .to_string();
    let formatted = stage::format_stage_interaction(sheet_id, &interaction);
    let summary = formatted
        .strip_prefix("[STAGE] ")
        .unwrap_or(&formatted)
        .to_string();
    LearnerAtom {
        kind,
        summary,
        interaction: Some(interaction),
    }
}

fn detect_forms_in_script(explicit_form: &str, source: &str) -> Vec<String> {
    let mut forms = Vec::new();
    let f = explicit_form.trim();
    if !f.is_empty() {
        let canonical = registry()
            .get(f)
            .map(|entry| entry.card().id.to_string())
            .unwrap_or_else(|| f.to_string());
        forms.push(canonical);
    }
    for raw in source.lines() {
        let line = raw.trim();
        if let Some(rest) = line.strip_prefix('@') {
            let token = rest.split_whitespace().next().unwrap_or("");
            if !token.is_empty() && token != "end" && token != "form" {
                let canonical = registry()
                    .get(token)
                    .map(|entry| entry.card().id.to_string())
                    .unwrap_or_else(|| token.to_string());
                if !forms.contains(&canonical) {
                    forms.push(canonical);
                }
            }
        }
    }
    if forms.is_empty() {
        forms.push(DEFAULT_FORM.to_string());
    }
    forms
}

fn latest_gate_id(scene: &[(String, Op)]) -> Option<String> {
    scene.iter().rev().find_map(|(_, op)| match op {
        Op::Gate { wait, .. } => Some(wait.clone()),
        _ => None,
    })
}

fn scene_at_beat(scene: &[(String, Op)], beat: Option<u32>) -> Vec<(String, Op)> {
    let Some(target) = beat else {
        return scene.to_vec();
    };
    let mut out = Vec::new();
    for item in scene {
        out.push(item.clone());
        match &item.1 {
            Op::Beat { n } | Op::Gate { n, .. } if *n >= target => break,
            _ => {}
        }
    }
    out
}

fn collect_scene_forms(scene: &[(String, Op)]) -> Vec<String> {
    let mut forms = Vec::new();
    for (_, op) in scene {
        if let Op::Frame { form, .. } = op {
            if !forms.contains(form) {
                forms.push(form.clone());
            }
        }
    }
    if forms.is_empty() {
        forms.push(DEFAULT_FORM.to_string());
    }
    forms
}

/// Redacts pre-reveal hidden `Op::Mark { hidden: true, why: ... }` from delta logs exposed via
/// `didactum://sheet/{id}/log` so resources never leak hidden lie answers either.
fn redact_delta_log(log: &[StageDelta], scene: &[(String, Op)]) -> Vec<StageDelta> {
    let revealed: std::collections::BTreeSet<&str> = scene
        .iter()
        .filter_map(|(_, op)| match op {
            Op::Mark {
                target,
                mark,
                hidden: false,
                ..
            } if mark == "reveal" => Some(target.as_str()),
            _ => None,
        })
        .collect();

    log.iter()
        .map(|delta| StageDelta {
            stage_id: delta.stage_id.clone(),
            seq: delta.seq,
            ir: delta.ir,
            frame: delta.frame.clone(),
            ops: delta
                .ops
                .iter()
                .filter(|op| match op {
                    Op::Mark {
                        target,
                        hidden: true,
                        ..
                    } => revealed.contains(target.as_str()),
                    _ => true,
                })
                .cloned()
                .collect(),
        })
        .collect()
}

fn bucket_ops_by_beat<'a>(
    scene: &'a [(String, Op)],
    revealed: &std::collections::BTreeSet<&str>,
) -> BTreeMap<u32, Vec<&'a Op>> {
    let mut buckets: BTreeMap<u32, Vec<&'a Op>> = BTreeMap::new();
    let mut beat = 0u32;
    for (_, op) in scene {
        if let Op::Mark {
            target,
            hidden: true,
            ..
        } = op
        {
            if !revealed.contains(target.as_str()) {
                continue;
            }
        }
        match op {
            Op::Beat { n } | Op::Gate { n, .. } => {
                beat = *n;
                buckets.entry(beat).or_default().push(op);
            }
            _ => {
                buckets.entry(beat).or_default().push(op);
            }
        }
    }
    buckets
}

pub fn changed_beats_summary(prev: &[(String, Op)], curr: &[(String, Op)]) -> String {
    let revealed: std::collections::BTreeSet<&str> = curr
        .iter()
        .filter_map(|(_, op)| match op {
            Op::Mark {
                target,
                mark,
                hidden: false,
                ..
            } if mark == "reveal" => Some(target.as_str()),
            _ => None,
        })
        .collect();

    let prev_b = bucket_ops_by_beat(prev, &revealed);
    let curr_b = bucket_ops_by_beat(curr, &revealed);
    let mut keys: std::collections::BTreeSet<u32> = std::collections::BTreeSet::new();
    keys.extend(prev_b.keys().copied());
    keys.extend(curr_b.keys().copied());

    let changed: Vec<String> = keys
        .into_iter()
        .filter(|k| prev_b.get(k) != curr_b.get(k))
        .map(|k| {
            if k == 0 {
                "0(intro)".to_string()
            } else {
                k.to_string()
            }
        })
        .collect();

    if changed.is_empty() {
        "changedBeats: none\n".to_string()
    } else {
        format!("changedBeats: {}\n", changed.join(", "))
    }
}

/// Returns true when any finding has `Severity::Error`.
pub fn has_error_findings(findings: &[Finding]) -> bool {
    findings.iter().any(|f| f.severity == Severity::Error)
}
