//! Unified `make` and `plan` tool executors shared by the in-app tutor engine and MCP.

use protocol::constants::limits;
use protocol::locale::Locale;
use protocol::text::truncate_chars;
use protocol::types::{Difficulty, ExplainerKind, LinkRelation, ToolCallRecord};
use serde_json::{json, Value};

use crate::arc::Arc;
use crate::capabilities::{parse_archetype, parse_blend, richness_problem, Richness};
use crate::tools::{
    BuildQueue, BuildReceipt, BuildRequest,
    compile_cheatsheet_html, compile_flashcards_html, compile_notebook_html,
    compile_slideshow_html, compile_test_html, normalize_slug, optional_str, optional_trimmed,
    optional_trimmed_alias, parse_create_flashcards_args, parse_create_quiz_args,
    parse_create_slideshow_args_tallied, parse_patch_explainer_args_tallied, parse_tags,
    may_draw, producer_kinds, producer_tool_definitions, required_str, sanitize_model_html, CheatSection, CreateExplainerRequest,
    CreateFlashcardsRequest, CreateQuizRequest, ExplainerReadResult, LinkConceptsRequest,
    NotebookCell, PatchExplainerRequest, SanitizerTally, SlideInput, TestQuestion, TutorHost,
    WriteCheckVerdict, MAX_SLIDES, TOOL_MAKE, TOOL_PLAN,
};

/// Result of executing one tool call, used by both the tutor engine and MCP.
#[derive(Debug, Clone)]
pub struct ToolOutcome {
    pub compact_json: String,
    pub record: ToolCallRecord,
    pub updated_explainer: Option<(String, String, i64)>,
    pub library_changed: bool,
}

/// What the current turn has made (the quick-question structure guard) and what a queued
/// `make` hands the builder about it.
#[derive(Debug, Clone, Default)]
pub struct TurnMade {
    pub new_artifacts: u8,
    /// The learner's words this turn.
    pub user_text: String,
    /// The lesson open when the turn began.
    pub open_explainer_id: Option<String>,
    /// The elements the brief asked the page to blend.
    pub blend: Vec<String>,
    /// How rich a page still has to be to be saved; eased by every refusal.
    pub richness: Richness,
}

impl TurnMade {
    pub fn new() -> Self {
        Self::default()
    }

    /// Refuses a page that is only text, or that drops the blend it was asked for.
    fn check_richness(&mut self, kind: ExplainerKind, html: &str, args: &Value) -> Result<(), String> {
        let subject = optional_trimmed(args, "subject");
        // A page sent whole carries its blend with it.
        let asked = if self.blend.is_empty() { parse_blend(args.get("blend")) } else { self.blend.clone() };
        match richness_problem(kind, html, &asked, subject.as_deref(), self.richness) {
            Some(problem) => {
                self.richness = self.richness.eased();
                Err(problem)
            }
            None => Ok(()),
        }
    }
}

pub(crate) const BODY_FIELDS: &[&str] = &["html", "slides", "cells", "questions", "cards", "sections"];

fn expected_body_field(kind: ExplainerKind) -> Option<&'static str> {
    match kind {
        ExplainerKind::Lesson | ExplainerKind::Explainer => Some("html"),
        ExplainerKind::Slideshow => Some("slides"),
        ExplainerKind::Notebook => Some("cells"),
        ExplainerKind::Quiz | ExplainerKind::Test => Some("questions"),
        ExplainerKind::Flashcards => Some("cards"),
        ExplainerKind::Cheatsheet => Some("sections"),
        ExplainerKind::Board => None,
    }
}

fn make_refusal(fix: impl Into<String>) -> ToolOutcome {
    let fix = fix.into();
    ToolOutcome {
        compact_json: json!({
            "ok": false,
            "error": fix,
            "fix": fix,
        })
        .to_string(),
        record: ToolCallRecord {
            id: String::new(),
            name: TOOL_MAKE.to_string(),
            summary: fix,
            explainer_id: None,
            ok: false,
            build: None,
        },
        updated_explainer: None,
        library_changed: false,
    }
}

fn plan_refusal(fix: impl Into<String>) -> ToolOutcome {
    let fix = fix.into();
    ToolOutcome {
        compact_json: json!({
            "ok": false,
            "error": fix,
            "fix": fix,
        })
        .to_string(),
        record: ToolCallRecord {
            id: String::new(),
            name: TOOL_PLAN.to_string(),
            summary: fix,
            explainer_id: None,
            ok: false,
            build: None,
        },
        updated_explainer: None,
        library_changed: false,
    }
}

fn tallied<T>(host: &dyn TutorHost, parse: impl FnOnce(&mut Option<SanitizerTally>) -> T) -> T {
    let mut tally = None;
    let parsed = parse(&mut tally);
    if let Some(tally) = tally {
        host.record_sanitizer(tally);
    }
    parsed
}

/// Execute `plan`: validate and persist the conversation's lesson arc, returning the `NOW:` line.
pub async fn execute_plan(host: &dyn TutorHost, args: &Value) -> ToolOutcome {
    let previous = host.load_arc().await;
    let arc = match Arc::from_plan(args, previous.as_ref()) {
        Ok(arc) => arc,
        Err(fix) => return plan_refusal(fix),
    };
    host.save_arc(&arc).await;
    let now = arc.now_line();
    let step_count = arc.steps.len();
    ToolOutcome {
        compact_json: json!({
            "ok": true,
            "goal": arc.goal,
            "stepCount": step_count,
            "now": now,
        })
        .to_string(),
        record: ToolCallRecord {
            id: String::new(),
            name: TOOL_PLAN.to_string(),
            summary: format!("Planned {step_count}-step lesson: {}", arc.goal),
            explainer_id: None,
            ok: true,
            build: None,
        },
        updated_explainer: None,
        library_changed: false,
    }
}

/// Where a new artifact lands in the plan.
#[derive(Debug, Default)]
struct Gate {
    /// The arc step it fulfils.
    step: Option<usize>,
    /// A read-only step before it that this completes.
    finishes_prev: Option<usize>,
}

/// The plan and quick-question guards a new artifact passes before it is written or queued.
async fn gate_make(
    host: &dyn TutorHost,
    kind: ExplainerKind,
    requested_step: Option<usize>,
    arc: Option<&Arc>,
    turn: &TurnMade,
) -> Result<Gate, Box<ToolOutcome>> {
    let refuse = |fix: String| Err(Box::new(make_refusal(fix)));
    let companion = matches!(kind, ExplainerKind::Flashcards | ExplainerKind::Cheatsheet);
    let mut gate = Gate::default();

    let Some(arc_ref) = arc else {
        if turn.new_artifacts >= 1 && !companion {
            return refuse("One artifact answers a question. For a lesson, call plan first.".to_string());
        }
        return Ok(gate);
    };
    // A board is drawn in the reply, not made here: unless it is asked for by number, or nothing
    // follows it, a `make` goes to the first step after it that a build can still write.
    let next = arc_ref.next_unmade();
    let target = next.and_then(|idx| {
        let past_board = arc_ref.steps[idx].kind == "board"
            && requested_step != Some(idx + 1)
            && idx + 1 < arc_ref.steps.len();
        if !past_board {
            return Some(idx);
        }
        (idx + 1..arc_ref.steps.len()).find(|&i| {
            let s = &arc_ref.steps[i];
            s.kind != "board" && s.artifact_id.is_none() && s.done.is_none()
        })
    });
    if let Some((idx, step)) = target.map(|i| (i, &arc_ref.steps[i])) {
        // A companion that does not stand for that step may still come beside it.
        if step.build_id.is_some() && (!companion || requested_step.is_some() || step.kind == kind.as_str()) {
            return refuse(format!("Step {} is already being built.", idx + 1));
        }
    }
    let waits = |idx: usize| format!("Step {} waits until they finish step {idx}.", idx + 1);
    let nothing_left = || match (next, target) {
        (Some(board), None) => format!(
            "Step {} is a board: draw it with <stage> in your reply. No other step is left to make.",
            board + 1
        ),
        _ => "All steps in the plan are already made. Use `update` to revise one, or call `plan` again."
            .to_string(),
    };

    if let Some(step_1based) = requested_step {
        let Some(idx) = target else {
            return refuse(nothing_left());
        };
        if step_1based != idx + 1 {
            return refuse(format!("Step {} comes first.", idx + 1));
        }
        match finishes_before(host, arc_ref, idx).await {
            Ok(finishes_prev) => gate.finishes_prev = finishes_prev,
            Err(()) => return refuse(waits(idx)),
        }
        gate.step = Some(idx);
    } else if let Some(idx) = target {
        if !companion {
            match finishes_before(host, arc_ref, idx).await {
                Ok(finishes_prev) => gate.finishes_prev = finishes_prev,
                Err(()) => return refuse(waits(idx)),
            }
            gate.step = Some(idx);
        } else if arc_ref.steps[idx].kind == kind.as_str() {
            if let Ok(finishes_prev) = finishes_before(host, arc_ref, idx).await {
                gate.finishes_prev = finishes_prev;
                gate.step = Some(idx);
            }
        }
    } else if !companion {
        return refuse(nothing_left());
    }
    Ok(gate)
}

/// Whether step `idx` may be made now: `Ok` with the passive step before it that this finishes.
/// An unanswered board stays open while the next step is made.
async fn finishes_before(host: &dyn TutorHost, arc: &Arc, idx: usize) -> Result<Option<usize>, ()> {
    let Some(prev_idx) = idx.checked_sub(1) else {
        return Ok(None);
    };
    let prev = &arc.steps[prev_idx];
    let Some(artifact) = prev.artifact_id.as_deref().filter(|_| prev.done.is_none()) else {
        return Ok(None);
    };
    let html = if prev.kind == "lesson" && !prev.passive {
        host.get_explainer(artifact).await.ok().map(|r| r.html)
    } else {
        None
    };
    if arc.can_advance_past_passive(prev_idx, html.as_deref()) {
        Ok(Some(prev_idx))
    } else if prev.kind == "board" {
        Ok(None)
    } else {
        Err(())
    }
}

/// The longest brief kept with a build.
const BRIEF_MAX_CHARS: usize = 2_000;

/// A `make` with no body: check it, then hand it to the builder and return at once.
pub(crate) async fn queue_make(
    host: &dyn TutorHost,
    queue: &dyn BuildQueue,
    args: &Value,
    arc: Option<&mut Arc>,
    turn: &mut TurnMade,
) -> ToolOutcome {
    let kind = match parse_make_kind(args) {
        Ok(kind) => kind,
        Err(refusal) => return *refusal,
    };
    let Some(title) = optional_trimmed(args, "title").map(|t| truncate_chars(&t, limits::TITLE_MAX)) else {
        return make_refusal("Missing `title`. Name the idea, not the medium.");
    };
    let Some(brief) = optional_trimmed(args, "brief").map(|b| truncate_chars(&b, BRIEF_MAX_CHARS)) else {
        return make_refusal(
            "Missing `brief`. Say in at most 120 words what to teach, their level, the misconception to hit and what to show.",
        );
    };
    let update = optional_trimmed_alias(args, &["update", "explainer_id", "explainerId"]);
    let requested_step = args.get("step").and_then(Value::as_u64).map(|n| n as usize);
    let gate = if update.is_some() {
        Gate::default()
    } else {
        match gate_make(host, kind, requested_step, arc.as_deref(), turn).await {
            Ok(gate) => gate,
            Err(refusal) => return *refusal,
        }
    };
    let is_update = update.is_some();
    let step_title = gate
        .step
        .and_then(|i| arc.as_deref().and_then(|a| a.steps.get(i)))
        .map(|s| s.title.clone());
    let request = BuildRequest {
        kind: kind.as_str().to_string(),
        title: title.clone(),
        brief,
        step: gate.step.map(|i| i + 1),
        step_title,
        update,
        source: optional_trimmed_alias(args, &["source", "source_explainer_id"]),
        difficulty: optional_trimmed(args, "difficulty"),
        subject: optional_trimmed_alias(args, &["subject", "subject_name"]),
        topic: optional_trimmed_alias(args, &["topic", "topic_name"]),
        minutes: args.get("minutes").and_then(Value::as_u64),
        user_text: truncate_chars(turn.user_text.trim(), BRIEF_MAX_CHARS),
        attachment_ids: Vec::new(),
        source_refs: Vec::new(),
        open_explainer_id: turn.open_explainer_id.clone(),
        archetype: parse_archetype(args.get("archetype")),
        blend: parse_blend(args.get("blend")),
    };
    let receipt = match queue.enqueue(request).await {
        Ok(receipt) => receipt,
        Err(refusal) => return make_refusal(refusal),
    };
    let (status, id, card) = match &receipt {
        BuildReceipt::Queued { id } => ("queued", id, true),
        BuildReceipt::AlreadyBuilding { id } => ("already_building", id, false),
        BuildReceipt::Changed { id } => ("changed", id, false),
        BuildReceipt::Steered { id } => ("steered", id, false),
    };
    if card && !is_update {
        turn.new_artifacts = turn.new_artifacts.saturating_add(1);
        if let (Some(arc_ref), Some(step_idx)) = (arc, gate.step) {
            if let Some(prev_idx) = gate.finishes_prev {
                arc_ref.complete_passive_step(prev_idx);
            }
            if let Some(step) = arc_ref.steps.get_mut(step_idx) {
                step.kind = kind.as_str().to_string();
                step.build_id = Some(id.clone());
            }
            host.save_arc(arc_ref).await;
        }
    }
    ToolOutcome {
        compact_json: json!({
            "ok": true,
            "status": status,
            "build_id": id,
            "title": title,
            "kind": kind.as_str(),
        })
        .to_string(),
        record: ToolCallRecord {
            id: String::new(),
            name: TOOL_MAKE.to_string(),
            summary: if card { title.clone() } else { String::new() },
            explainer_id: None,
            ok: true,
            build: card.then(|| id.clone()),
        },
        updated_explainer: None,
        library_changed: false,
    }
}

/// The kind a `make` asks for, or the refusal that says how to fix it.
fn parse_make_kind(args: &Value) -> Result<ExplainerKind, Box<ToolOutcome>> {
    let refuse = |fix: String| Err(Box::new(make_refusal(fix)));
    let Some(raw_kind) = optional_str(args, "kind").map(str::trim).filter(|s| !s.is_empty()) else {
        return refuse(
            "Missing `kind`. Pass one of: lesson, explainer, slideshow, notebook, quiz, test, flashcards, cheatsheet."
                .to_string(),
        );
    };
    let Some(kind) = ExplainerKind::parse(raw_kind) else {
        return refuse(format!(
            "Unknown kind `{raw_kind}`. Choose one of: lesson, explainer, slideshow, notebook, quiz, test, flashcards, cheatsheet."
        ));
    };
    if kind == ExplainerKind::Board {
        return refuse(
            "A board is not made with `make`: write a <stage> block (in-app) or call `express` (MCP)."
                .to_string(),
        );
    }
    Ok(kind)
}

/// Execute `make`: create or update any study artifact (except `board`), enforcing structural
/// plan/quick-question guards and sanitizing all HTML before it reaches the host.
pub async fn execute_make(
    host: &dyn TutorHost,
    args: &Value,
    locale: Locale,
    arc: Option<&mut Arc>,
    turn: &mut TurnMade,
) -> ToolOutcome {
    let kind = match parse_make_kind(args) {
        Ok(kind) => kind,
        Err(refusal) => return *refusal,
    };

    let expected_field = expected_body_field(kind).expect("non-board kind has a body field");
    for field in BODY_FIELDS {
        if *field != expected_field && args.get(*field).is_some_and(|v| !v.is_null()) {
            return make_refusal(format!(
                "Kind `{}` uses `{expected_field}`, not `{field}`.",
                kind.as_str()
            ));
        }
    }
    if args.get(expected_field).is_none_or(Value::is_null) {
        return make_refusal(format!(
            "Kind `{}` requires `{expected_field}`.",
            kind.as_str()
        ));
    }

    let update_id = optional_trimmed_alias(args, &["update", "explainer_id", "explainerId"]);
    let is_update = update_id.is_some();

    let requested_step = args.get("step").and_then(Value::as_u64).map(|n| n as usize);
    let gate = if is_update {
        Gate::default()
    } else {
        match gate_make(host, kind, requested_step, arc.as_deref(), turn).await {
            Ok(gate) => gate,
            Err(refusal) => return *refusal,
        }
    };

    let (outcome, saved_as_update) = if let Some(target_id) = update_id {
        execute_make_update(host, &target_id, kind, args, locale, turn).await
    } else {
        execute_make_new(host, kind, args, locale, turn).await
    };

    if outcome.record.ok && !saved_as_update {
        turn.new_artifacts = turn.new_artifacts.saturating_add(1);
        if let (Some(arc_ref), Some(step_idx), Some(explainer_id)) =
            (arc, gate.step, outcome.record.explainer_id.as_deref())
        {
            if let Some(prev_idx) = gate.finishes_prev {
                arc_ref.complete_passive_step(prev_idx);
            }
            if let Some(step) = arc_ref.steps.get_mut(step_idx) {
                step.kind = kind.as_str().to_string();
            }
            let is_passive = crate::arc::step_has_nothing_to_complete(
                kind.as_str(),
                args.get("html").and_then(Value::as_str),
            );
            arc_ref.mark_made_with_passive(step_idx, explainer_id, is_passive);
            host.save_arc(arc_ref).await;
        }
    }

    outcome
}

/// A page written outside a chat, ready to be saved as a file of its own.
#[derive(Debug, Clone)]
pub struct CompiledPage {
    pub title: String,
    pub kind: ExplainerKind,
    pub html: String,
}

/// What a folder task is told about the pages these producers let it write; empty for none.
pub fn page_prompt(producers: &[String]) -> String {
    let mut out = String::new();
    if let [make] = producer_tool_definitions(producers).as_slice() {
        let schema = serde_json::to_string(&make.function.parameters).unwrap_or_default();
        out.push_str(&format!(
            "\n\n<page path=\"Name.html\">\n{{\"kind\":\"...\",\"title\":\"...\", ...}}\n</page>\nA laid-out page that opens in any browser. The body is one JSON object of this schema:\n{schema}"
        ));
    }
    if may_draw(producers) {
        out.push_str(
            "\n\n<page kind=\"stage\" path=\"Name.html\">\nscene \"title\"\n@mermaid\nflowchart LR\n  A --> B\n@end\n</page>\n\
             A drawing. After `scene`, one block: `@mermaid` (flow, sequence, state, class and ER diagrams) or `@plot` (Vega-Lite JSON with inline `data.values`), closed by `@end`.",
        );
    }
    out
}

/// Lay out a `<page>` of a folder task, if these producers allow its kind.
pub fn compile_page(kind: Option<&str>, body: &str, producers: &[String], locale: Locale) -> Result<CompiledPage, String> {
    if kind == Some("stage") {
        if !may_draw(producers) {
            return Err("drawings are off".into());
        }
        if let Some(finding) = crate::engine::verify_stage_truth(body).first() {
            return Err(finding.message.clone());
        }
        let mut session = stage::Session::new("page");
        session.feed(body);
        session.finish();
        if session.log().is_empty() {
            return Err("the drawing is empty".into());
        }
        let title = crate::engine::stage_session_title(&session);
        let html = stage::page::stage_html(&session, &title, locale.code, locale.dir());
        return Ok(CompiledPage { title, kind: ExplainerKind::Board, html });
    }
    let args: Value = serde_json::from_str(body.trim())
        .or_else(|_| serde_json::from_str(&crate::tools::repair_lesson_json(body.trim())))
        .map_err(|e| format!("the page is not valid JSON: {e}"))?;
    let asked = args["kind"].as_str().unwrap_or_default().trim();
    if !producer_kinds(producers).contains(&asked) {
        return Err(format!("`{asked}` pages are off"));
    }
    let (kind, request) = match asked {
        "slideshow" => (ExplainerKind::Slideshow, parse_create_slideshow_args_tallied(&args, locale, &mut None)?.request),
        "notebook" => (ExplainerKind::Notebook, parse_make_notebook_args(&args, locale, &mut None)?.0),
        _ => (ExplainerKind::Cheatsheet, parse_make_cheatsheet_args(&args, locale, &mut None)?.0),
    };
    Ok(CompiledPage { title: request.title, kind, html: request.html })
}

fn rerouted_as_new_note(instead_of_title: &str) -> String {
    format!("Saved as a new artifact: it did not match \"{instead_of_title}\", which is unchanged.")
}

fn rerouted_as_update_note(title: &str) -> String {
    format!("Saved as the next state of \"{title}\", already in this conversation.")
}

fn with_rerouted(mut payload: Value, rerouted: Option<&str>) -> String {
    if let (Some(note), Some(obj)) = (rerouted, payload.as_object_mut()) {
        obj.insert("rerouted".to_string(), Value::String(note.to_string()));
    }
    payload.to_string()
}

fn write_summary(kind: ExplainerKind, title: &str, version: i64, detail: Option<&str>) -> String {
    let verb = if version == 1 { "Created" } else { "Updated" };
    match detail {
        Some(extra) => format!("{verb} {} \"{title}\" ({extra})", kind.as_str()),
        None if version == 1 => format!("{verb} {} \"{title}\" (v{version})", kind.as_str()),
        None => format!("{verb} {} \"{title}\" to v{version}", kind.as_str()),
    }
}

fn patch_from_create(explainer_id: String, req: CreateExplainerRequest) -> PatchExplainerRequest {
    PatchExplainerRequest {
        explainer_id,
        title: Some(req.title),
        summary: Some(req.summary),
        difficulty: Some(req.difficulty),
        tags: Some(req.tags),
        html: req.html,
        version_note: req.version_note,
    }
}

fn create_from_patch(
    existing: Option<&ExplainerReadResult>,
    kind: ExplainerKind,
    args: &Value,
    req: PatchExplainerRequest,
    instead_of_title: &str,
) -> CreateExplainerRequest {
    let title = req
        .title
        .or_else(|| optional_trimmed(args, "title").map(|s| truncate_chars(&s, limits::TITLE_MAX)))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            if !instead_of_title.trim().is_empty() {
                instead_of_title.to_string()
            } else {
                format!("New {}", kind.as_str())
            }
        });
    let slug = normalize_slug(optional_str(args, "slug"), &title);
    let summary = req.summary.unwrap_or_else(|| title.clone());
    let difficulty = req
        .difficulty
        .or_else(|| existing.map(|e| e.detail.summary.difficulty))
        .unwrap_or(Difficulty::Intermediate);
    let subject_name = optional_trimmed(args, "subject")
        .or_else(|| existing.and_then(|e| e.detail.summary.subject_name.clone()));
    let topic_name = optional_trimmed(args, "topic")
        .or_else(|| existing.and_then(|e| e.detail.summary.topic_name.clone()));
    let tags = req.tags.unwrap_or_else(|| parse_tags(args.get("tags")));
    CreateExplainerRequest {
        title,
        slug,
        kind,
        difficulty,
        summary,
        subject_name,
        topic_name,
        tags,
        html: req.html,
        version_note: req.version_note,
    }
}

async fn create_explainer_outcome(
    host: &dyn TutorHost,
    kind: ExplainerKind,
    req: CreateExplainerRequest,
    warnings: Vec<String>,
    extra_field: Option<(&str, Value)>,
    extra_summary: Option<String>,
    rerouted: Option<String>,
) -> ToolOutcome {
    match host.create_explainer(req).await {
        Ok(res) => {
            let reroute = rerouted.or(res.rerouted);
            let mut payload = json!({
                "ok": true,
                "kind": kind.as_str(),
                "explainerId": res.explainer_id,
                "slug": res.slug,
                "title": res.title,
                "version": res.version,
                "subject": res.subject_name,
                "topic": res.topic_name,
                "sanitizerWarnings": warnings,
            });
            if let (Some((k, v)), Some(obj)) = (extra_field, payload.as_object_mut()) {
                obj.insert(k.to_string(), v);
            }
            if let (Some(rendered), Some(obj)) = (&res.rendered, payload.as_object_mut()) {
                obj.insert("rendered".to_string(), json!(rendered));
            }
            ToolOutcome {
                compact_json: with_rerouted(payload, reroute.as_deref()),
                record: ToolCallRecord {
                    id: String::new(),
                    name: TOOL_MAKE.to_string(),
                    summary: write_summary(kind, &res.title, res.version, extra_summary.as_deref()),
                    explainer_id: Some(res.explainer_id.clone()),
                    ok: true,
                    build: None,
                },
                updated_explainer: Some((res.explainer_id, res.slug, res.version)),
                library_changed: true,
            }
        }
        Err(err) => make_refusal(err.to_string()),
    }
}

async fn create_quiz_outcome(
    host: &dyn TutorHost,
    req: CreateQuizRequest,
    rerouted: Option<String>,
) -> ToolOutcome {
    let q_count = req.questions.len();
    match host.create_quiz(req).await {
        Ok(res) => {
            let reroute = rerouted.or(res.rerouted);
            let mut payload = json!({
                "ok": true,
                "kind": "quiz",
                "explainerId": res.explainer_id,
                "slug": res.slug,
                "title": res.title,
                "version": res.version,
                "questionCount": q_count,
            });
            if let (Some(rendered), Some(obj)) = (&res.rendered, payload.as_object_mut()) {
                obj.insert("rendered".to_string(), json!(rendered));
            }
            let detail = format!("{q_count} questions");
            ToolOutcome {
                compact_json: with_rerouted(payload, reroute.as_deref()),
                record: ToolCallRecord {
                    id: String::new(),
                    name: TOOL_MAKE.to_string(),
                    summary: write_summary(ExplainerKind::Quiz, &res.title, res.version, Some(&detail)),
                    explainer_id: Some(res.explainer_id.clone()),
                    ok: true,
                    build: None,
                },
                updated_explainer: Some((res.explainer_id, res.slug, res.version)),
                library_changed: true,
            }
        }
        Err(err) => make_refusal(err.to_string()),
    }
}

async fn create_flashcards_outcome(
    host: &dyn TutorHost,
    req: CreateFlashcardsRequest,
    source_id: Option<String>,
    rerouted: Option<String>,
) -> ToolOutcome {
    match host.create_flashcards(req).await {
        Ok(res) => {
            if let Some(src) = source_id {
                if src != res.explainer_id {
                    let _ = host
                        .link_concepts(LinkConceptsRequest {
                            source_id: src,
                            target_id: res.explainer_id.clone(),
                            relation: LinkRelation::NextStep,
                        })
                        .await;
                }
            }
            let count = res.card_ids.len();
            let updated = if res.deck_created {
                res.slug
                    .clone()
                    .map(|slug| (res.explainer_id.clone(), slug, res.version.unwrap_or(1)))
            } else {
                None
            };
            let payload = json!({
                "ok": true,
                "kind": "flashcards",
                "explainerId": res.explainer_id,
                "slug": res.slug,
                "version": res.version,
                "cardCount": count,
                "deckCreated": res.deck_created,
            });
            ToolOutcome {
                compact_json: with_rerouted(payload, rerouted.as_deref()),
                record: ToolCallRecord {
                    id: String::new(),
                    name: TOOL_MAKE.to_string(),
                    summary: format!("Created {count} flashcards"),
                    explainer_id: Some(res.explainer_id),
                    ok: true,
                    build: None,
                },
                updated_explainer: updated,
                library_changed: true,
            }
        }
        Err(err) => make_refusal(err.to_string()),
    }
}

async fn execute_make_new(
    host: &dyn TutorHost,
    kind: ExplainerKind,
    args: &Value,
    locale: Locale,
    turn: &mut TurnMade,
) -> (ToolOutcome, bool) {
    match kind {
        ExplainerKind::Lesson | ExplainerKind::Explainer => {
            match tallied(host, |t| parse_make_html_args(args, kind, t)) {
                Ok((req, warnings)) => {
                    if let Err(fix) = turn.check_richness(kind, &req.html, args) {
                        return (make_refusal(fix), false);
                    }
                    if let WriteCheckVerdict::SaveAsUpdate { explainer_id, title } =
                        host.judge_write(None, kind, Some(&req.title), &req.html).await
                    {
                        let note = rerouted_as_update_note(&title);
                        let patch = patch_from_create(explainer_id, req);
                        return (apply_patch(host, kind, patch, warnings, Some(note)).await, true);
                    }
                    (create_explainer_outcome(host, kind, req, warnings, None, None, None).await, false)
                }
                Err(msg) => (make_refusal(msg), false),
            }
        }
        ExplainerKind::Slideshow => {
            match tallied(host, |t| parse_create_slideshow_args_tallied(args, locale, t)) {
                Ok(build) => {
                    if let WriteCheckVerdict::SaveAsUpdate { explainer_id, title } = host
                        .judge_write(
                            None,
                            ExplainerKind::Slideshow,
                            Some(&build.request.title),
                            &build.request.html,
                        )
                        .await
                    {
                        let note = rerouted_as_update_note(&title);
                        let patch = patch_from_create(explainer_id, build.request);
                        return (
                            apply_patch(host, ExplainerKind::Slideshow, patch, build.warnings, Some(note))
                                .await,
                            true,
                        );
                    }
                    let count = build.slide_ids.len();
                    (
                        create_explainer_outcome(
                            host,
                            ExplainerKind::Slideshow,
                            build.request,
                            build.warnings,
                            Some(("slideIds", json!(build.slide_ids))),
                            Some(format!("{count} slides")),
                            None,
                        )
                        .await,
                        false,
                    )
                }
                Err(msg) => (make_refusal(msg), false),
            }
        }
        ExplainerKind::Quiz => {
            if let Err(msg) = validate_quiz_only_choice(args) {
                return (make_refusal(msg), false);
            }
            let normalized = with_source_alias(args, "source_explainer_id");
            match parse_create_quiz_args(&normalized, locale) {
                Ok(req) => {
                    if let WriteCheckVerdict::SaveAsUpdate { explainer_id, title } = host
                        .judge_write(None, ExplainerKind::Quiz, Some(&req.title), &req.html)
                        .await
                    {
                        let note = rerouted_as_update_note(&title);
                        let patch = PatchExplainerRequest {
                            explainer_id,
                            title: Some(req.title),
                            summary: Some(req.summary),
                            difficulty: Some(req.difficulty),
                            tags: Some(req.tags),
                            html: req.html,
                            version_note: "Updated quiz".to_string(),
                        };
                        return (
                            apply_patch(host, ExplainerKind::Quiz, patch, Vec::new(), Some(note)).await,
                            true,
                        );
                    }
                    (create_quiz_outcome(host, req, None).await, false)
                }
                Err(msg) => (make_refusal(msg), false),
            }
        }
        ExplainerKind::Flashcards => {
            let source_id = optional_trimmed(args, "source");
            match parse_create_flashcards_args(args, locale) {
                Ok(mut req) => {
                    if req.explainer_id.is_none() {
                        if let Some(deck_html) = req.deck_html.clone() {
                            if let WriteCheckVerdict::SaveAsUpdate { explainer_id, title } = host
                                .judge_write(
                                    None,
                                    ExplainerKind::Flashcards,
                                    req.title.as_deref(),
                                    &deck_html,
                                )
                                .await
                            {
                                req.explainer_id = Some(explainer_id.clone());
                                req.deck_html = None;
                                let _ = host.create_flashcards(req).await;
                                let patch = build_patch_request(
                                    &explainer_id,
                                    args,
                                    deck_html,
                                    "Updated flashcards",
                                );
                                let note = rerouted_as_update_note(&title);
                                return (
                                    apply_patch(
                                        host,
                                        ExplainerKind::Flashcards,
                                        patch,
                                        Vec::new(),
                                        Some(note),
                                    )
                                    .await,
                                    true,
                                );
                            }
                        }
                    }
                    (create_flashcards_outcome(host, req, source_id, None).await, false)
                }
                Err(msg) => (make_refusal(msg), false),
            }
        }
        ExplainerKind::Notebook => {
            match tallied(host, |t| parse_make_notebook_args(args, locale, t)) {
                Ok((req, cell_count, warnings)) => {
                    if let WriteCheckVerdict::SaveAsUpdate { explainer_id, title } = host
                        .judge_write(None, ExplainerKind::Notebook, Some(&req.title), &req.html)
                        .await
                    {
                        let note = rerouted_as_update_note(&title);
                        let patch = patch_from_create(explainer_id, req);
                        return (
                            apply_patch(host, ExplainerKind::Notebook, patch, warnings, Some(note)).await,
                            true,
                        );
                    }
                    (
                        create_explainer_outcome(
                            host,
                            ExplainerKind::Notebook,
                            req,
                            warnings,
                            Some(("cellCount", json!(cell_count))),
                            Some(format!("{cell_count} cells")),
                            None,
                        )
                        .await,
                        false,
                    )
                }
                Err(msg) => (make_refusal(msg), false),
            }
        }
        ExplainerKind::Test => {
            let source_id = optional_trimmed(args, "source");
            match tallied(host, |t| parse_make_test_args(args, locale, t)) {
                Ok((req, q_count, warnings)) => {
                    if let WriteCheckVerdict::SaveAsUpdate { explainer_id, title } = host
                        .judge_write(None, ExplainerKind::Test, Some(&req.title), &req.html)
                        .await
                    {
                        let note = rerouted_as_update_note(&title);
                        let patch = patch_from_create(explainer_id, req);
                        return (
                            apply_patch(host, ExplainerKind::Test, patch, warnings, Some(note)).await,
                            true,
                        );
                    }
                    let outcome = create_explainer_outcome(
                        host,
                        ExplainerKind::Test,
                        req,
                        warnings,
                        Some(("questionCount", json!(q_count))),
                        Some(format!("{q_count} questions")),
                        None,
                    )
                    .await;
                    if outcome.record.ok {
                        if let (Some(src), Some(eid)) =
                            (source_id, outcome.record.explainer_id.as_deref())
                        {
                            if src != eid {
                                let _ = host
                                    .link_concepts(LinkConceptsRequest {
                                        source_id: src,
                                        target_id: eid.to_string(),
                                        relation: LinkRelation::NextStep,
                                    })
                                    .await;
                            }
                        }
                    }
                    (outcome, false)
                }
                Err(msg) => (make_refusal(msg), false),
            }
        }
        ExplainerKind::Cheatsheet => {
            match tallied(host, |t| parse_make_cheatsheet_args(args, locale, t)) {
                Ok((req, section_count, warnings)) => {
                    if let WriteCheckVerdict::SaveAsUpdate { explainer_id, title } = host
                        .judge_write(None, ExplainerKind::Cheatsheet, Some(&req.title), &req.html)
                        .await
                    {
                        let note = rerouted_as_update_note(&title);
                        let patch = patch_from_create(explainer_id, req);
                        return (
                            apply_patch(host, ExplainerKind::Cheatsheet, patch, warnings, Some(note))
                                .await,
                            true,
                        );
                    }
                    (
                        create_explainer_outcome(
                            host,
                            ExplainerKind::Cheatsheet,
                            req,
                            warnings,
                            Some(("sectionCount", json!(section_count))),
                            None,
                            None,
                        )
                        .await,
                        false,
                    )
                }
                Err(msg) => (make_refusal(msg), false),
            }
        }
        ExplainerKind::Board => (make_refusal("A board is not made with `make`."), false),
    }
}

async fn execute_make_update(
    host: &dyn TutorHost,
    target_id: &str,
    kind: ExplainerKind,
    args: &Value,
    locale: Locale,
    turn: &mut TurnMade,
) -> (ToolOutcome, bool) {
    match kind {
        ExplainerKind::Lesson | ExplainerKind::Explainer => {
            let mut patch_args = args.clone();
            if let Some(obj) = patch_args.as_object_mut() {
                obj.insert("explainer_id".to_string(), Value::String(target_id.to_string()));
            }
            match tallied(host, |t| parse_patch_explainer_args_tallied(&patch_args, t)) {
                Ok((req, warnings)) => {
                    if let Err(fix) = turn.check_richness(kind, &req.html, args) {
                        return (make_refusal(fix), true);
                    }
                    if let WriteCheckVerdict::SaveAsNew { instead_of_title } = host
                        .judge_write(Some(target_id), kind, req.title.as_deref(), &req.html)
                        .await
                    {
                        let existing = host.get_explainer(target_id).await.ok();
                        let create_req =
                            create_from_patch(existing.as_ref(), kind, args, req, &instead_of_title);
                        let note = rerouted_as_new_note(&instead_of_title);
                        return (
                            create_explainer_outcome(
                                host,
                                kind,
                                create_req,
                                warnings,
                                None,
                                None,
                                Some(note),
                            )
                            .await,
                            false,
                        );
                    }
                    (apply_patch(host, kind, req, warnings, None).await, true)
                }
                Err(msg) => (make_refusal(msg), true),
            }
        }
        ExplainerKind::Slideshow => {
            let existing = match host.get_explainer(target_id).await {
                Ok(ex) => ex,
                Err(err) => return (make_refusal(err.to_string()), true),
            };
            let explicit_title = optional_trimmed(args, "title")
                .map(|s| truncate_chars(&s, limits::TITLE_MAX));
            let title = explicit_title
                .clone()
                .unwrap_or_else(|| existing.detail.summary.title.clone());
            let mut incoming_args = args.clone();
            if let Some(obj) = incoming_args.as_object_mut() {
                obj.insert("title".to_string(), Value::String(title.clone()));
            }
            let incoming_build = match tallied(host, |t| {
                parse_create_slideshow_args_tallied(&incoming_args, locale, t)
            }) {
                Ok(b) => b,
                Err(msg) => return (make_refusal(msg), true),
            };
            if let WriteCheckVerdict::SaveAsNew { instead_of_title } = host
                .judge_write(
                    Some(target_id),
                    ExplainerKind::Slideshow,
                    explicit_title.as_deref(),
                    &incoming_build.request.html,
                )
                .await
            {
                let count = incoming_build.slide_ids.len();
                let mut create_req = incoming_build.request;
                let (subject_name, topic_name) = rerouted_subject_and_topic(
                    &existing,
                    ExplainerKind::Slideshow,
                    explicit_title.as_deref(),
                    &create_req.html,
                    args,
                );
                create_req.subject_name = subject_name;
                create_req.topic_name = topic_name;
                let note = rerouted_as_new_note(&instead_of_title);
                return (
                    create_explainer_outcome(
                        host,
                        ExplainerKind::Slideshow,
                        create_req,
                        incoming_build.warnings,
                        Some(("slideIds", json!(incoming_build.slide_ids))),
                        Some(format!("{count} slides")),
                        Some(note),
                    )
                    .await,
                    false,
                );
            }
            let (html, warnings) = if existing.detail.summary.kind == ExplainerKind::Slideshow {
                if let Some(source) = extract_dk_source(&existing.html) {
                    if let Some(existing_slides) = source
                        .get("slides")
                        .and_then(|v| serde_json::from_value::<Vec<SlideInput>>(v.clone()).ok())
                    {
                        let incoming_source = extract_dk_source(&incoming_build.request.html);
                        let incoming_slides: Vec<SlideInput> = incoming_source
                            .as_ref()
                            .and_then(|v| v.get("slides"))
                            .and_then(|v| serde_json::from_value(v.clone()).ok())
                            .unwrap_or_default();
                        let mut merged = existing_slides;
                        for slide in incoming_slides {
                            if let Some(pos) = merged.iter().position(|s| s.id == slide.id) {
                                merged[pos] = slide;
                            } else {
                                merged.push(slide);
                            }
                        }
                        if merged.len() > MAX_SLIDES {
                            return (
                                make_refusal(format!(
                                    "Merged deck has {} slides; at most {MAX_SLIDES} are allowed.",
                                    merged.len()
                                )),
                                true,
                            );
                        }
                        let theme = optional_trimmed(args, "theme").or_else(|| {
                            source
                                .get("theme")
                                .and_then(Value::as_str)
                                .and_then(|t| t.split('"').nth(1))
                                .map(str::to_string)
                        });
                        let compiled = compile_slideshow_html(&title, theme.as_deref(), &merged, locale);
                        match tallied(host, |t| {
                            sanitize_model_html(&compiled, ExplainerKind::Slideshow, t)
                        }) {
                            Ok(s) => (s.html, s.warnings),
                            Err(msg) => return (make_refusal(msg), true),
                        }
                    } else {
                        (incoming_build.request.html, incoming_build.warnings)
                    }
                } else {
                    // Without an embedded dk-source (e.g., after a `slide_html` edit or on a pre-R1 deck),
                    // a partial `slides` update would silently drop the other slides. Refuse and ask for
                    // the whole `slides` array unless all slides are supplied.
                    let existing_slide_count = count_deck_slides(&existing.html);
                    let incoming_slide_count = args
                        .get("slides")
                        .and_then(Value::as_array)
                        .map(Vec::len)
                        .unwrap_or(0);
                    if existing_slide_count > 0 && incoming_slide_count < existing_slide_count {
                        return (
                            make_refusal(format!(
                                "This deck has {existing_slide_count} slides and no saved slide source to merge against. Pass the whole `slides` array (all {existing_slide_count} slides) so no slide is lost."
                            )),
                            true,
                        );
                    }
                    (incoming_build.request.html, incoming_build.warnings)
                }
            } else {
                (incoming_build.request.html, incoming_build.warnings)
            };

            let req = build_patch_request(target_id, args, html, "Updated slideshow");
            (apply_patch(host, kind, req, warnings, None).await, true)
        }
        ExplainerKind::Notebook => {
            let existing = match host.get_explainer(target_id).await {
                Ok(ex) => ex,
                Err(err) => return (make_refusal(err.to_string()), true),
            };
            let explicit_title = optional_trimmed(args, "title")
                .map(|s| truncate_chars(&s, limits::TITLE_MAX));
            let title = explicit_title
                .clone()
                .unwrap_or_else(|| existing.detail.summary.title.clone());
            let explicit_summary = optional_trimmed(args, "summary")
                .map(|s| truncate_chars(&s, limits::SUMMARY_MAX));
            let incoming_summary = explicit_summary
                .clone()
                .unwrap_or_else(|| format!("Interactive notebook on {title}"));
            let incoming_cells = match parse_notebook_cells(args) {
                Ok(c) => c,
                Err(msg) => return (make_refusal(msg), true),
            };
            let incoming_html = compile_notebook_html(&title, &incoming_summary, &incoming_cells, locale);
            let incoming_sanitized = match tallied(host, |t| {
                sanitize_model_html(&incoming_html, ExplainerKind::Notebook, t)
            }) {
                Ok(s) => s,
                Err(msg) => return (make_refusal(msg), true),
            };
            if let WriteCheckVerdict::SaveAsNew { instead_of_title } = host
                .judge_write(
                    Some(target_id),
                    ExplainerKind::Notebook,
                    explicit_title.as_deref(),
                    &incoming_sanitized.html,
                )
                .await
            {
                let cell_count = incoming_cells.len();
                let slug = normalize_slug(optional_str(args, "slug"), &title);
                let difficulty = optional_str(args, "difficulty")
                    .map(Difficulty::parse)
                    .unwrap_or(Difficulty::Intermediate);
                let (subject_name, topic_name) = rerouted_subject_and_topic(
                    &existing,
                    ExplainerKind::Notebook,
                    explicit_title.as_deref(),
                    &incoming_sanitized.html,
                    args,
                );
                let create_req = CreateExplainerRequest {
                    title,
                    slug,
                    kind: ExplainerKind::Notebook,
                    difficulty,
                    summary: incoming_summary,
                    subject_name,
                    topic_name,
                    tags: parse_tags(args.get("tags")),
                    html: incoming_sanitized.html,
                    version_note: optional_trimmed_alias(args, &["version_note", "versionNote", "note"])
                        .map(|s| truncate_chars(&s, 240))
                        .unwrap_or_else(|| "Initial notebook".to_string()),
                };
                let note = rerouted_as_new_note(&instead_of_title);
                return (
                    create_explainer_outcome(
                        host,
                        ExplainerKind::Notebook,
                        create_req,
                        incoming_sanitized.warnings,
                        Some(("cellCount", json!(cell_count))),
                        Some(format!("{cell_count} cells")),
                        Some(note),
                    )
                    .await,
                    false,
                );
            }
            let summary = explicit_summary
                .unwrap_or_else(|| existing.detail.summary.summary.clone());
            let merged_cells = if existing.detail.summary.kind == ExplainerKind::Notebook {
                if let Some(source) = extract_dk_source(&existing.html) {
                    if let Some(mut existing_cells) = source
                        .get("cells")
                        .and_then(|v| serde_json::from_value::<Vec<NotebookCell>>(v.clone()).ok())
                    {
                        for cell in incoming_cells {
                            if !cell.id.is_empty() {
                                if let Some(pos) = existing_cells.iter().position(|c| c.id == cell.id) {
                                    existing_cells[pos] = cell;
                                    continue;
                                }
                            }
                            existing_cells.push(cell);
                        }
                        existing_cells
                    } else {
                        incoming_cells
                    }
                } else {
                    incoming_cells
                }
            } else {
                incoming_cells
            };
            if merged_cells.len() > MAX_SLIDES {
                return (
                    make_refusal(format!(
                        "Merged notebook has {} cells; at most {MAX_SLIDES} are allowed.",
                        merged_cells.len()
                    )),
                    true,
                );
            }
            let html = compile_notebook_html(&title, &summary, &merged_cells, locale);
            match tallied(host, |t| sanitize_model_html(&html, ExplainerKind::Notebook, t)) {
                Ok(sanitized) => {
                    let req = build_patch_request(target_id, args, sanitized.html, "Updated notebook");
                    (apply_patch(host, kind, req, sanitized.warnings, None).await, true)
                }
                Err(msg) => (make_refusal(msg), true),
            }
        }
        ExplainerKind::Quiz => {
            if let Err(msg) = validate_quiz_only_choice(args) {
                return (make_refusal(msg), true);
            }
            match parse_create_quiz_args(args, locale) {
                Ok(quiz_req) => {
                    let explicit_title = optional_trimmed(args, "title");
                    if let WriteCheckVerdict::SaveAsNew { instead_of_title } = host
                        .judge_write(
                            Some(target_id),
                            ExplainerKind::Quiz,
                            explicit_title.as_deref(),
                            &quiz_req.html,
                        )
                        .await
                    {
                        let note = rerouted_as_new_note(&instead_of_title);
                        return (create_quiz_outcome(host, quiz_req, Some(note)).await, false);
                    }
                    let req = build_patch_request(target_id, args, quiz_req.html, "Updated quiz");
                    (apply_patch(host, kind, req, Vec::new(), None).await, true)
                }
                Err(msg) => (make_refusal(msg), true),
            }
        }
        ExplainerKind::Test => match tallied(host, |t| parse_make_test_args(args, locale, t)) {
            Ok((test_req, q_count, warnings)) => {
                let explicit_title = optional_trimmed(args, "title");
                if let WriteCheckVerdict::SaveAsNew { instead_of_title } = host
                    .judge_write(
                        Some(target_id),
                        ExplainerKind::Test,
                        explicit_title.as_deref(),
                        &test_req.html,
                    )
                    .await
                {
                    let note = rerouted_as_new_note(&instead_of_title);
                    return (
                        create_explainer_outcome(
                            host,
                            ExplainerKind::Test,
                            test_req,
                            warnings,
                            Some(("questionCount", json!(q_count))),
                            Some(format!("{q_count} questions")),
                            Some(note),
                        )
                        .await,
                        false,
                    );
                }
                let req = build_patch_request(target_id, args, test_req.html, "Updated test");
                (apply_patch(host, kind, req, warnings, None).await, true)
            }
            Err(msg) => (make_refusal(msg), true),
        },
        ExplainerKind::Cheatsheet => {
            match tallied(host, |t| parse_make_cheatsheet_args(args, locale, t)) {
                Ok((sheet_req, section_count, warnings)) => {
                    let explicit_title = optional_trimmed(args, "title");
                    if let WriteCheckVerdict::SaveAsNew { instead_of_title } = host
                        .judge_write(
                            Some(target_id),
                            ExplainerKind::Cheatsheet,
                            explicit_title.as_deref(),
                            &sheet_req.html,
                        )
                        .await
                    {
                        let note = rerouted_as_new_note(&instead_of_title);
                        return (
                            create_explainer_outcome(
                                host,
                                ExplainerKind::Cheatsheet,
                                sheet_req,
                                warnings,
                                Some(("sectionCount", json!(section_count))),
                                None,
                                Some(note),
                            )
                            .await,
                            false,
                        );
                    }
                    let req =
                        build_patch_request(target_id, args, sheet_req.html, "Updated cheatsheet");
                    (apply_patch(host, kind, req, warnings, None).await, true)
                }
                Err(msg) => (make_refusal(msg), true),
            }
        }
        ExplainerKind::Flashcards => match parse_create_flashcards_args(args, locale) {
            Ok(mut fc_req) => {
                let title = fc_req
                    .title
                    .clone()
                    .unwrap_or_else(|| "Flashcards Study Deck".to_string());
                let compiled = compile_flashcards_html(&title, &fc_req.cards, locale);
                let sanitized = match tallied(host, |t| {
                    sanitize_model_html(&compiled, ExplainerKind::Flashcards, t)
                }) {
                    Ok(s) => s,
                    Err(msg) => return (make_refusal(msg), true),
                };
                let explicit_title = optional_trimmed(args, "title");
                if let WriteCheckVerdict::SaveAsNew { instead_of_title } = host
                    .judge_write(
                        Some(target_id),
                        ExplainerKind::Flashcards,
                        explicit_title.as_deref(),
                        &sanitized.html,
                    )
                    .await
                {
                    fc_req.explainer_id = None;
                    fc_req.deck_html = Some(sanitized.html);
                    let note = rerouted_as_new_note(&instead_of_title);
                    return (
                        create_flashcards_outcome(host, fc_req, None, Some(note)).await,
                        false,
                    );
                }
                fc_req.explainer_id = Some(target_id.to_string());
                fc_req.deck_html = None;
                let _ = host.create_flashcards(fc_req).await;
                let req = build_patch_request(target_id, args, sanitized.html, "Updated flashcards");
                (apply_patch(host, kind, req, sanitized.warnings, None).await, true)
            }
            Err(msg) => (make_refusal(msg), true),
        },
        ExplainerKind::Board => (make_refusal("A board is not updated with `make`."), true),
    }
}

fn build_patch_request(
    target_id: &str,
    args: &Value,
    html: String,
    default_note: &str,
) -> PatchExplainerRequest {
    PatchExplainerRequest {
        explainer_id: target_id.to_string(),
        title: optional_trimmed(args, "title").map(|s| truncate_chars(&s, limits::TITLE_MAX)),
        summary: optional_trimmed(args, "summary").map(|s| truncate_chars(&s, limits::SUMMARY_MAX)),
        difficulty: optional_str(args, "difficulty").map(Difficulty::parse),
        tags: args
            .get("tags")
            .filter(|v| !v.is_null())
            .map(|v| parse_tags(Some(v))),
        html,
        version_note: optional_trimmed_alias(args, &["version_note", "versionNote", "note"])
            .map(|s| truncate_chars(&s, 240))
            .unwrap_or_else(|| default_note.to_string()),
    }
}

async fn apply_patch(
    host: &dyn TutorHost,
    kind: ExplainerKind,
    req: PatchExplainerRequest,
    warnings: Vec<String>,
    rerouted: Option<String>,
) -> ToolOutcome {
    match host.patch_explainer(req).await {
        Ok(res) => {
            let reroute = rerouted.or(res.rerouted);
            let mut payload = json!({
                "ok": true,
                "kind": kind.as_str(),
                "explainerId": res.explainer_id,
                "slug": res.slug,
                "title": res.title,
                "version": res.version,
                "sanitizerWarnings": warnings,
            });
            if let (Some(rendered), Some(obj)) = (&res.rendered, payload.as_object_mut()) {
                obj.insert("rendered".to_string(), json!(rendered));
            }
            ToolOutcome {
                compact_json: with_rerouted(payload, reroute.as_deref()),
                record: ToolCallRecord {
                    id: String::new(),
                    name: TOOL_MAKE.to_string(),
                    summary: write_summary(kind, &res.title, res.version, None),
                    explainer_id: Some(res.explainer_id.clone()),
                    ok: true,
                    build: None,
                },
                updated_explainer: Some((res.explainer_id, res.slug, res.version)),
                library_changed: true,
            }
        }
        Err(err) => make_refusal(err.to_string()),
    }
}

fn parse_make_html_args(
    args: &Value,
    kind: ExplainerKind,
    tally: &mut Option<SanitizerTally>,
) -> Result<(CreateExplainerRequest, Vec<String>), String> {
    let title = required_str(args, "title", limits::TITLE_MAX)?;
    let summary = optional_trimmed(args, "summary")
        .map(|s| truncate_chars(&s, limits::SUMMARY_MAX))
        .unwrap_or_else(|| title.clone());
    let raw_html = args
        .get("html")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "missing required non-empty string field 'html'".to_string())?;
    let slug = normalize_slug(optional_str(args, "slug"), &title);
    let difficulty = optional_str(args, "difficulty")
        .map(Difficulty::parse)
        .unwrap_or(Difficulty::Intermediate);
    let subject_name = optional_trimmed(args, "subject");
    let topic_name = optional_trimmed(args, "topic");
    let tags = parse_tags(args.get("tags"));
    let version_note = optional_trimmed(args, "version_note")
        .unwrap_or_else(|| format!("Initial {}", kind.as_str()));

    let sanitized = sanitize_model_html(raw_html, kind, tally)?;
    Ok((
        CreateExplainerRequest {
            title,
            slug,
            kind,
            difficulty,
            summary,
            subject_name,
            topic_name,
            tags,
            html: sanitized.html,
            version_note,
        },
        sanitized.warnings,
    ))
}

fn parse_notebook_cells(args: &Value) -> Result<Vec<NotebookCell>, String> {
    let raw = args
        .get("cells")
        .and_then(Value::as_array)
        .filter(|a| !a.is_empty())
        .ok_or_else(|| "Kind `notebook` requires a non-empty `cells` array.".to_string())?;
    if raw.len() > MAX_SLIDES {
        return Err(format!(
            "`cells` has {} items; keep notebooks to at most {MAX_SLIDES} cells.",
            raw.len()
        ));
    }
    let mut cells = Vec::with_capacity(raw.len());
    for (idx, item) in raw.iter().enumerate() {
        let mut cell: NotebookCell = serde_json::from_value(item.clone())
            .map_err(|e| format!("cells[{idx}]: {e}"))?;
        if cell.cell_type.trim().is_empty() {
            return Err(format!("cells[{idx}]: missing required field `type`."));
        }
        if cell.id.trim().is_empty() {
            cell.id = format!("cell-{}", idx + 1);
        }
        cells.push(cell);
    }
    Ok(cells)
}

fn parse_make_notebook_args(
    args: &Value,
    locale: Locale,
    tally: &mut Option<SanitizerTally>,
) -> Result<(CreateExplainerRequest, usize, Vec<String>), String> {
    let title = required_str(args, "title", limits::TITLE_MAX)?;
    let summary = optional_trimmed(args, "summary")
        .map(|s| truncate_chars(&s, limits::SUMMARY_MAX))
        .unwrap_or_else(|| format!("Interactive notebook on {title}"));
    let cells = parse_notebook_cells(args)?;
    let count = cells.len();
    let html = compile_notebook_html(&title, &summary, &cells, locale);
    let sanitized = sanitize_model_html(&html, ExplainerKind::Notebook, tally)?;
    let slug = normalize_slug(optional_str(args, "slug"), &title);
    let difficulty = optional_str(args, "difficulty")
        .map(Difficulty::parse)
        .unwrap_or(Difficulty::Intermediate);
    Ok((
        CreateExplainerRequest {
            title,
            slug,
            kind: ExplainerKind::Notebook,
            difficulty,
            summary,
            subject_name: optional_trimmed(args, "subject"),
            topic_name: optional_trimmed(args, "topic"),
            tags: parse_tags(args.get("tags")),
            html: sanitized.html,
            version_note: "Initial notebook".to_string(),
        },
        count,
        sanitized.warnings,
    ))
}

fn parse_make_test_args(
    args: &Value,
    locale: Locale,
    tally: &mut Option<SanitizerTally>,
) -> Result<(CreateExplainerRequest, usize, Vec<String>), String> {
    let title = required_str(args, "title", limits::TITLE_MAX)?;
    let summary = optional_trimmed(args, "summary")
        .map(|s| truncate_chars(&s, limits::SUMMARY_MAX))
        .unwrap_or_else(|| format!("Exam-style test on {title}"));
    let raw = args
        .get("questions")
        .and_then(Value::as_array)
        .filter(|a| !a.is_empty())
        .ok_or_else(|| "Kind `test` requires a non-empty `questions` array.".to_string())?;
    let mut questions = Vec::with_capacity(raw.len());
    for (idx, item) in raw.iter().enumerate() {
        let q: TestQuestion = serde_json::from_value(item.clone())
            .map_err(|e| format!("questions[{idx}]: {e}"))?;
        if q.prompt.trim().is_empty() {
            return Err(format!("questions[{idx}]: missing non-empty `prompt`."));
        }
        let qtype = q
            .question_type
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("choice");
        match qtype {
            "choice" => {
                if q.choices.len() < 2 {
                    return Err(format!("questions[{idx}]: choice question needs at least 2 `choices`."));
                }
                let ci = q.correct_index.ok_or_else(|| {
                    format!("questions[{idx}]: choice question needs `correct_index`.")
                })?;
                if ci >= q.choices.len() {
                    return Err(format!("questions[{idx}]: `correct_index` out of range."));
                }
            }
            "multi" => {
                if q.choices.len() < 2 || q.correct_indices.is_empty() {
                    return Err(format!(
                        "questions[{idx}]: multi question needs at least 2 `choices` and non-empty `correct_indices`."
                    ));
                }
                if q.correct_indices.iter().any(|&i| i >= q.choices.len()) {
                    return Err(format!("questions[{idx}]: `correct_indices` out of range."));
                }
            }
            "numeric" | "short" => {
                if q.answer.as_deref().map(str::trim).unwrap_or("").is_empty() {
                    return Err(format!("questions[{idx}]: `{qtype}` question needs `answer`."));
                }
            }
            other => {
                return Err(format!(
                    "questions[{idx}]: unknown type `{other}` (use choice, multi, numeric, or short)."
                ));
            }
        }
        questions.push(q);
    }
    let minutes = args
        .get("minutes")
        .and_then(Value::as_u64)
        .and_then(|m| u32::try_from(m).ok())
        .filter(|m| *m > 0);
    let count = questions.len();
    let html = compile_test_html(&title, &summary, minutes, &questions, locale);
    let sanitized = sanitize_model_html(&html, ExplainerKind::Test, tally)?;
    let slug = normalize_slug(optional_str(args, "slug"), &title);
    let difficulty = optional_str(args, "difficulty")
        .map(Difficulty::parse)
        .unwrap_or(Difficulty::Intermediate);
    Ok((
        CreateExplainerRequest {
            title,
            slug,
            kind: ExplainerKind::Test,
            difficulty,
            summary,
            subject_name: optional_trimmed(args, "subject"),
            topic_name: optional_trimmed(args, "topic"),
            tags: parse_tags(args.get("tags")),
            html: sanitized.html,
            version_note: "Initial test".to_string(),
        },
        count,
        sanitized.warnings,
    ))
}

fn parse_make_cheatsheet_args(
    args: &Value,
    locale: Locale,
    tally: &mut Option<SanitizerTally>,
) -> Result<(CreateExplainerRequest, usize, Vec<String>), String> {
    let title = required_str(args, "title", limits::TITLE_MAX)?;
    let summary = optional_trimmed(args, "summary")
        .map(|s| truncate_chars(&s, limits::SUMMARY_MAX))
        .unwrap_or_else(|| format!("One-page cheatsheet on {title}"));
    let raw = args
        .get("sections")
        .and_then(Value::as_array)
        .filter(|a| !a.is_empty())
        .ok_or_else(|| "Kind `cheatsheet` requires a non-empty `sections` array.".to_string())?;
    let mut sections = Vec::with_capacity(raw.len());
    for (idx, item) in raw.iter().enumerate() {
        let sec: CheatSection = serde_json::from_value(item.clone())
            .map_err(|e| format!("sections[{idx}]: {e}"))?;
        if sec.title.trim().is_empty() || sec.items.is_empty() {
            return Err(format!(
                "sections[{idx}]: requires non-empty `title` and at least one item."
            ));
        }
        sections.push(sec);
    }
    let count = sections.len();
    let html = compile_cheatsheet_html(&title, &summary, &sections, locale);
    let sanitized = sanitize_model_html(&html, ExplainerKind::Cheatsheet, tally)?;
    let slug = normalize_slug(optional_str(args, "slug"), &title);
    let difficulty = optional_str(args, "difficulty")
        .map(Difficulty::parse)
        .unwrap_or(Difficulty::Intermediate);
    Ok((
        CreateExplainerRequest {
            title,
            slug,
            kind: ExplainerKind::Cheatsheet,
            difficulty,
            summary,
            subject_name: optional_trimmed(args, "subject"),
            topic_name: optional_trimmed(args, "topic"),
            tags: parse_tags(args.get("tags")),
            html: sanitized.html,
            version_note: "Initial cheatsheet".to_string(),
        },
        count,
        sanitized.warnings,
    ))
}

fn validate_quiz_only_choice(args: &Value) -> Result<(), String> {
    let Some(qs) = args.get("questions").and_then(Value::as_array) else {
        return Ok(());
    };
    for (idx, q) in qs.iter().enumerate() {
        if let Some(t) = q.get("type").and_then(Value::as_str).map(str::trim) {
            if !t.is_empty() && !t.eq_ignore_ascii_case("choice") {
                return Err(format!(
                    "questions[{idx}]: a quiz takes only `choice` questions (use `kind: \"test\"` for `{t}`)."
                ));
            }
        }
    }
    Ok(())
}

fn with_source_alias(args: &Value, target_key: &str) -> Value {
    if args.get(target_key).is_some() {
        return args.clone();
    }
    let Some(src) = optional_trimmed(args, "source") else {
        return args.clone();
    };
    let mut cloned = args.clone();
    if let Some(obj) = cloned.as_object_mut() {
        obj.insert(target_key.to_string(), Value::String(src));
    }
    cloned
}

/// Strips tags and raw script/style blocks to plain text for topic-overlap comparison.
fn plain_text_for_overlap(html: &str) -> String {
    use protocol::markup::{find_closing_raw_tag_positions, find_tag_end};
    let bytes = html.as_bytes();
    let mut out = String::with_capacity(html.len() / 2);
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'<' {
            let tag_end = find_tag_end(html, i);
            let tag = html[i + 1..tag_end].trim_end_matches('>').trim_start();
            let closing = tag.starts_with('/');
            let name = tag
                .trim_start_matches('/')
                .split(|c: char| c.is_ascii_whitespace() || c == '/')
                .next()
                .unwrap_or("");
            out.push(' ');
            i = tag_end;
            if !closing
                && ["script", "style", "noscript", "template"]
                    .iter()
                    .any(|h| name.eq_ignore_ascii_case(h))
            {
                if let Some((_, close_end)) = find_closing_raw_tag_positions(html, tag_end, name) {
                    i = close_end;
                } else {
                    break;
                }
            }
            continue;
        }
        let ch = html[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    protocol::text::collapse_whitespace(&out)
}

fn same_topic_as_existing(
    existing_title: &str,
    existing_html: &str,
    explicit_title: Option<&str>,
    incoming_html: &str,
) -> bool {
    let draft_text = plain_text_for_overlap(incoming_html);
    let target_text = plain_text_for_overlap(existing_html);
    let draft_tokens = protocol::text::content_tokens(&draft_text);
    let target_tokens = protocol::text::content_tokens(&target_text);
    let draft_has_min = draft_text.split_whitespace().count().max(draft_tokens.len()) >= 12;
    let target_has_min = target_text.split_whitespace().count().max(target_tokens.len()) >= 12;
    if draft_has_min
        && target_has_min
        && protocol::text::containment(&draft_tokens, &target_tokens) < 0.15
    {
        if let Some(raw_title) = explicit_title.map(str::trim).filter(|s| !s.is_empty()) {
            let dt = protocol::text::content_tokens(raw_title);
            let tt = protocol::text::content_tokens(existing_title);
            let shares = if !dt.is_empty() && !tt.is_empty() {
                !dt.is_disjoint(&tt)
            } else {
                protocol::text::collapse_whitespace(raw_title).to_lowercase()
                    == protocol::text::collapse_whitespace(existing_title).to_lowercase()
            };
            if !shares {
                return false;
            }
        }
    }
    true
}

/// Keeps the old page's subject only when it still fits: the caller named the same subject, or
/// named none and only the kind differs (same topic). Never misfiles an unrelated topic under the
/// old subject, and never leaves a same-topic kind switch unfiled.
fn rerouted_subject_and_topic(
    existing: &ExplainerReadResult,
    kind: ExplainerKind,
    explicit_title: Option<&str>,
    incoming_html: &str,
    args: &Value,
) -> (Option<String>, Option<String>) {
    let explicit_subject = optional_trimmed_alias(args, &["subject", "subject_name"]);
    let explicit_topic = optional_trimmed_alias(args, &["topic", "topic_name"]);
    let only_kind_differs = existing.detail.summary.kind != kind
        && same_topic_as_existing(
            &existing.detail.summary.title,
            &existing.html,
            explicit_title,
            incoming_html,
        );
    let old_subject = existing.detail.summary.subject_name.as_deref();
    let subject_name = match (explicit_subject, old_subject) {
        (Some(named), Some(old)) if named.eq_ignore_ascii_case(old) => Some(old.to_string()),
        (Some(named), _) => Some(named),
        (None, Some(old)) if only_kind_differs => Some(old.to_string()),
        (None, _) => None,
    };
    let topic_name = explicit_topic.or_else(|| {
        if only_kind_differs && subject_name.as_deref() == old_subject {
            existing.detail.summary.topic_name.clone()
        } else {
            None
        }
    });
    (subject_name, topic_name)
}

/// Counts `<didactum-slide>` elements in a saved slideshow HTML document.
fn count_deck_slides(html: &str) -> usize {
    html.match_indices("<didactum-slide")
        .filter(|(idx, _)| {
            html.as_bytes()
                .get(idx + "<didactum-slide".len())
                .is_some_and(|b| *b == b'>' || b.is_ascii_whitespace())
        })
        .count()
}

/// Extracts the embedded `<script type="application/json" id="dk-source">...</script>` payload
/// from a compiled slideshow, notebook, test, or cheatsheet HTML document.
pub(crate) fn extract_dk_source(html: &str) -> Option<Value> {
    let marker = "id=\"dk-source\"";
    let at = html.find(marker)?;
    let open_end = html[at..].find('>')? + at + 1;
    let close = html[open_end..].find("</script>")? + open_end;
    let json_text = html[open_end..close].trim();
    serde_json::from_str(json_text).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    use protocol::locale::DEFAULT_LOCALE;
    use protocol::types::{ExplainerDetail, ExplainerSummary, SearchHit, SearchQuery};
    use crate::error::TutorError;
    use crate::tools::{
        BoxFuture, CreateFlashcardsRequest, CreateQuizRequest, ExplainerReadResult,
        ExplainerWriteResult, FlashcardsWriteResult, LibraryOutline, LinkConceptsResult,
        LogMasteryRequest, LogMasteryResult, OrganizeLibraryRequest, OrganizeLibraryResult,
    };

    #[derive(Default)]
    struct MockMakeHost {
        created: Mutex<Vec<CreateExplainerRequest>>,
        patched: Mutex<Vec<PatchExplainerRequest>>,
        stored_html: Mutex<std::collections::HashMap<String, String>>,
        stored_title: Mutex<std::collections::HashMap<String, String>>,
        stored_subject: Mutex<std::collections::HashMap<String, Option<String>>>,
        stored_topic: Mutex<std::collections::HashMap<String, Option<String>>>,
        stored_version: Mutex<std::collections::HashMap<String, i64>>,
        stored_kind: Mutex<std::collections::HashMap<String, ExplainerKind>>,
        quizzes: Mutex<Vec<CreateQuizRequest>>,
        flashcards: Mutex<Vec<CreateFlashcardsRequest>>,
        arc: Mutex<Option<Arc>>,
        verdict: Mutex<Option<WriteCheckVerdict>>,
    }

    impl TutorHost for MockMakeHost {
        fn list_library_outline(&self) -> BoxFuture<'_, Result<LibraryOutline, TutorError>> {
            Box::pin(async { Ok(LibraryOutline::default()) })
        }

        fn create_explainer(
            &self,
            req: CreateExplainerRequest,
        ) -> BoxFuture<'_, Result<ExplainerWriteResult, TutorError>> {
            let mut created = self.created.lock().unwrap();
            let id = format!("exp-{}", created.len() + 1);
            let slug = req.slug.clone();
            let title = req.title.clone();
            let subject_name = req.subject_name.clone();
            let topic_name = req.topic_name.clone();
            self.stored_html
                .lock()
                .unwrap()
                .insert(id.clone(), req.html.clone());
            self.stored_title
                .lock()
                .unwrap()
                .insert(id.clone(), title.clone());
            self.stored_subject
                .lock()
                .unwrap()
                .insert(id.clone(), subject_name.clone());
            self.stored_topic
                .lock()
                .unwrap()
                .insert(id.clone(), topic_name.clone());
            self.stored_version.lock().unwrap().insert(id.clone(), 1);
            self.stored_kind.lock().unwrap().insert(id.clone(), req.kind);
            created.push(req);
            Box::pin(async move {
                Ok(ExplainerWriteResult {
                    explainer_id: id,
                    slug,
                    title,
                    version: 1,
                    subject_name,
                    topic_name,
                    rerouted: None,
                    rendered: None,
                })
            })
        }

        fn patch_explainer(
            &self,
            req: PatchExplainerRequest,
        ) -> BoxFuture<'_, Result<ExplainerWriteResult, TutorError>> {
            self.stored_html
                .lock()
                .unwrap()
                .insert(req.explainer_id.clone(), req.html.clone());
            let id = req.explainer_id.clone();
            let title = req.title.clone().unwrap_or_else(|| {
                self.stored_title
                    .lock()
                    .unwrap()
                    .get(&id)
                    .cloned()
                    .unwrap_or_else(|| "Patched".into())
            });
            self.stored_title
                .lock()
                .unwrap()
                .insert(id.clone(), title.clone());
            let next_ver = {
                let mut vers = self.stored_version.lock().unwrap();
                let v = vers.get(&id).copied().unwrap_or(1) + 1;
                vers.insert(id.clone(), v);
                v
            };
            self.patched.lock().unwrap().push(req);
            Box::pin(async move {
                Ok(ExplainerWriteResult {
                    explainer_id: id,
                    slug: "patched".into(),
                    title,
                    version: next_ver,
                    subject_name: None,
                    topic_name: None,
                    rerouted: None,
                    rendered: None,
                })
            })
        }

        fn create_quiz(
            &self,
            req: CreateQuizRequest,
        ) -> BoxFuture<'_, Result<ExplainerWriteResult, TutorError>> {
            let mut quizzes = self.quizzes.lock().unwrap();
            let id = format!("quiz-{}", quizzes.len() + 1);
            let slug = req.slug.clone();
            let title = req.title.clone();
            quizzes.push(req);
            Box::pin(async move {
                Ok(ExplainerWriteResult {
                    explainer_id: id,
                    slug,
                    title,
                    version: 1,
                    subject_name: None,
                    topic_name: None,
                    rerouted: None,
                    rendered: None,
                })
            })
        }

        fn create_flashcards(
            &self,
            req: CreateFlashcardsRequest,
        ) -> BoxFuture<'_, Result<FlashcardsWriteResult, TutorError>> {
            let mut fcs = self.flashcards.lock().unwrap();
            let id = format!("fc-{}", fcs.len() + 1);
            let card_ids = (0..req.cards.len()).map(|i| format!("c-{i}")).collect();
            fcs.push(req);
            Box::pin(async move {
                Ok(FlashcardsWriteResult {
                    explainer_id: id,
                    slug: Some("fc".into()),
                    version: Some(1),
                    card_ids,
                    deck_created: true,
                })
            })
        }

        fn organize_library(
            &self,
            _: OrganizeLibraryRequest,
        ) -> BoxFuture<'_, Result<OrganizeLibraryResult, TutorError>> {
            Box::pin(async { Err(TutorError::Host("unused".into())) })
        }

        fn link_concepts(
            &self,
            req: LinkConceptsRequest,
        ) -> BoxFuture<'_, Result<LinkConceptsResult, TutorError>> {
            Box::pin(async move {
                Ok(LinkConceptsResult {
                    source_id: req.source_id,
                    target_id: req.target_id,
                    relation: req.relation,
                })
            })
        }

        fn search_library(
            &self,
            _: SearchQuery,
        ) -> BoxFuture<'_, Result<Vec<SearchHit>, TutorError>> {
            Box::pin(async { Ok(Vec::new()) })
        }

        fn get_explainer(
            &self,
            id: &str,
        ) -> BoxFuture<'_, Result<ExplainerReadResult, TutorError>> {
            let id = id.to_string();
            let html = self
                .stored_html
                .lock()
                .unwrap()
                .get(&id)
                .cloned()
                .unwrap_or_default();
            let kind = self
                .stored_kind
                .lock()
                .unwrap()
                .get(&id)
                .copied()
                .unwrap_or(ExplainerKind::Lesson);
            let title = self
                .stored_title
                .lock()
                .unwrap()
                .get(&id)
                .cloned()
                .unwrap_or_else(|| "T".into());
            let current_version = self
                .stored_version
                .lock()
                .unwrap()
                .get(&id)
                .copied()
                .unwrap_or(1);
            let subject_name = self
                .stored_subject
                .lock()
                .unwrap()
                .get(&id)
                .cloned()
                .flatten();
            let topic_name = self
                .stored_topic
                .lock()
                .unwrap()
                .get(&id)
                .cloned()
                .flatten();
            Box::pin(async move {
                Ok(ExplainerReadResult {
                    detail: ExplainerDetail {
                        summary: ExplainerSummary {
                            id,
                            slug: "s".into(),
                            title,
                            kind,
                            difficulty: Difficulty::Intermediate,
                            summary: String::new(),
                            subject_id: None,
                            subject_name,
                            subject_color: None,
                            topic_id: None,
                            topic_name,
                            tags: vec![],
                            pinned: false,
                            mastery_score: 0.0,
                            due_cards: 0,
                            current_version,
                            created_at: 0,
                            updated_at: 0,
                            last_studied_at: None,
                        },
                        versions: vec![],
                        state: Value::Null,
                        state_revision: 0,
                        store: Value::Null,
                        flashcards: vec![],
                        links: vec![],
                        recent_quizzes: vec![],
                        origin_chat: None,
                    },
                    html,
                })
            })
        }

        fn log_mastery(
            &self,
            req: LogMasteryRequest,
        ) -> BoxFuture<'_, Result<LogMasteryResult, TutorError>> {
            Box::pin(async move {
                Ok(LogMasteryResult {
                    explainer_id: req.explainer_id,
                    mastery_score: req.mastery_score,
                    misconceptions_recorded: 0,
                    misconceptions_resolved: 0,
                })
            })
        }

        fn load_arc(&self) -> BoxFuture<'_, Option<Arc>> {
            let current = self.arc.lock().unwrap().clone();
            Box::pin(async move { current })
        }

        fn save_arc(&self, arc: &Arc) -> BoxFuture<'_, ()> {
            *self.arc.lock().unwrap() = Some(arc.clone());
            Box::pin(async {})
        }

        fn judge_write(
            &self,
            update_target: Option<&str>,
            kind: ExplainerKind,
            title: Option<&str>,
            html: &str,
        ) -> BoxFuture<'_, WriteCheckVerdict> {
            if let Some(v) = self.verdict.lock().unwrap().clone() {
                return Box::pin(async move { v });
            }
            let verdict = if let Some(target_id) = update_target {
                let target_html = self.stored_html.lock().unwrap().get(target_id).cloned();
                let target_title = self.stored_title.lock().unwrap().get(target_id).cloned();
                let target_kind = self.stored_kind.lock().unwrap().get(target_id).copied();
                if let (Some(t_html), Some(t_title), Some(t_kind)) = (target_html, target_title, target_kind) {
                    if t_kind != kind || !same_topic_as_existing(&t_title, &t_html, title, html) {
                        WriteCheckVerdict::SaveAsNew { instead_of_title: t_title }
                    } else {
                        WriteCheckVerdict::AsAsked
                    }
                } else {
                    WriteCheckVerdict::AsAsked
                }
            } else {
                WriteCheckVerdict::AsAsked
            };
            Box::pin(async move { verdict })
        }
    }

    #[tokio::test]
    async fn test_make_sanitizes_html_and_saves_the_kind_it_was_asked_for() {
        let host = MockMakeHost::default();
        let mut turn = TurnMade::new();

        // 1. A lesson with external <script src> and <iframe> reaches the host sanitized.
        let lesson_out = execute_make(
            &host,
            &json!({
                "kind": "lesson",
                "title": "Ohm's Law",
                "html": "<article><h1>Ohm's Law</h1><script src=\"https://evil.example/x.js\"></script><iframe src=\"https://evil.example/f\"></iframe><p>V = IR</p><svg viewBox='0 0 9 9'></svg></article>"
            }),
            DEFAULT_LOCALE,
            None,
            &mut turn,
        )
        .await;
        assert!(lesson_out.record.ok, "lesson failed: {}", lesson_out.compact_json);

        // 2. A notebook reaches the host as ExplainerKind::Notebook, with inline onclick stripped.
        let mut turn2 = TurnMade::new();
        let nb_out = execute_make(
            &host,
            &json!({
                "kind": "notebook",
                "title": "Completing the Square",
                "cells": [
                    { "id": "c1", "type": "text", "text": "<p onclick=\"alert(1)\">Start with x^2 + bx.</p>" },
                    { "id": "c2", "type": "worked", "text": "Example", "steps": ["Halve b", "Square it"] }
                ]
            }),
            DEFAULT_LOCALE,
            None,
            &mut turn2,
        )
        .await;
        assert!(nb_out.record.ok, "notebook failed: {}", nb_out.compact_json);

        let created = host.created.lock().unwrap();
        assert_eq!(created.len(), 2);
        assert_eq!(created[0].kind, ExplainerKind::Lesson);
        assert!(!created[0].html.contains("evil.example"), "external script was not stripped: {}", created[0].html);
        assert!(!created[0].html.contains("<iframe"), "iframe was not stripped: {}", created[0].html);
        assert!(created[0].html.contains("V = IR"));

        assert_eq!(created[1].kind, ExplainerKind::Notebook);
        let nb_rendered = created[1]
            .html
            .split("<script type=\"application/json\" id=\"dk-source\">")
            .next()
            .unwrap();
        assert!(
            !nb_rendered.contains("onclick="),
            "inline handler was not stripped from notebook markup: {nb_rendered}"
        );
        assert!(nb_rendered.contains("didactum-stepper"));
    }

    #[tokio::test]
    async fn test_without_a_plan_a_turn_makes_one_artifact() {
        let host = MockMakeHost::default();
        let mut turn = TurnMade::new();

        let first = execute_make(
            &host,
            &json!({
                "kind": "lesson",
                "title": "Sin Derivative",
                "html": "<article><h1>d/dx sin x</h1><p>cos x</p><svg viewBox='0 0 9 9'></svg></article>"
            }),
            DEFAULT_LOCALE,
            None,
            &mut turn,
        )
        .await;
        assert!(first.record.ok, "first artifact should succeed: {}", first.compact_json);

        // Second non-companion artifact (quiz) without a plan must be refused.
        let second = execute_make(
            &host,
            &json!({
                "kind": "quiz",
                "title": "Sin Quiz",
                "questions": [{
                    "prompt": "d/dx sin x?",
                    "choices": ["cos x", "-cos x"],
                    "correct_index": 0
                }]
            }),
            DEFAULT_LOCALE,
            None,
            &mut turn,
        )
        .await;
        assert!(!second.record.ok, "second quiz without a plan must be refused");
        assert!(
            second.compact_json.contains("One artifact answers a question"),
            "unexpected refusal: {}",
            second.compact_json
        );

        // Companion flashcards are allowed alongside the one artifact.
        let cards = execute_make(
            &host,
            &json!({
                "kind": "flashcards",
                "title": "Trig Derivatives",
                "cards": [{ "front": "d/dx sin x", "back": "cos x" }]
            }),
            DEFAULT_LOCALE,
            None,
            &mut turn,
        )
        .await;
        assert!(cards.record.ok, "companion flashcards should be allowed: {}", cards.compact_json);
    }

    #[tokio::test]
    async fn test_deck_patched_by_slide_html_does_not_lose_patched_slide_on_one_slide_make_update() {
        let host = MockMakeHost::default();
        let mut turn = TurnMade::new();

        // 1. Create a 3-slide deck with `make`.
        let created = execute_make(
            &host,
            &json!({
                "kind": "slideshow",
                "title": "Wave Basics",
                "slides": [
                    { "id": "intro", "title": "Intro", "bodyHtml": "<p>Waves carry energy.</p>" },
                    { "id": "middle", "title": "Middle", "bodyHtml": "<p>Original middle slide.</p>" },
                    { "id": "recap", "title": "Recap", "bodyHtml": "<p>v = f lambda.</p>" }
                ]
            }),
            DEFAULT_LOCALE,
            None,
            &mut turn,
        )
        .await;
        assert!(created.record.ok, "create failed: {}", created.compact_json);
        let deck_id = created.record.explainer_id.expect("deck id");

        // 2. Patch `middle` via `slide_html` (`replace_slide`), which strips `dk-source`.
        let original_html = host.stored_html.lock().unwrap().get(&deck_id).unwrap().clone();
        assert!(extract_dk_source(&original_html).is_some());
        let slide_html = r#"<didactum-slide data-title="Patched Middle"><header><h2>Patched Middle</h2></header><p>Hand-tuned diagram.</p></didactum-slide>"#;
        let patched_html = crate::sanitizer::replace_slide(&original_html, "middle", slide_html)
            .expect("replace_slide succeeds");
        assert!(extract_dk_source(&patched_html).is_none(), "replace_slide must drop stale dk-source");
        assert!(patched_html.contains("Hand-tuned diagram."));
        host.stored_html
            .lock()
            .unwrap()
            .insert(deck_id.clone(), patched_html.clone());

        // 3. Updating with only ONE slide via `make` must refuse and ask for the whole `slides`
        //    array rather than silently dropping the patched slide.
        let one_slide_update = execute_make(
            &host,
            &json!({
                "kind": "slideshow",
                "update": deck_id,
                "title": "Wave Basics",
                "slides": [
                    { "id": "intro", "title": "Intro v2", "bodyHtml": "<p>Updated intro.</p>" }
                ]
            }),
            DEFAULT_LOCALE,
            None,
            &mut turn,
        )
        .await;
        assert!(
            !one_slide_update.record.ok,
            "partial make update without dk-source must refuse: {}",
            one_slide_update.compact_json
        );
        assert!(
            one_slide_update.compact_json.contains("whole `slides` array"),
            "refusal must ask for the whole slides array: {}",
            one_slide_update.compact_json
        );
        assert!(
            host.patched.lock().unwrap().is_empty(),
            "refused update must not overwrite the deck"
        );
        let still_saved = host.stored_html.lock().unwrap().get(&deck_id).unwrap().clone();
        assert!(
            still_saved.contains("Hand-tuned diagram."),
            "patched slide must remain intact"
        );

        // 4. Sending the whole `slides` array (all 3 slides) succeeds and restores `dk-source`.
        let full_update = execute_make(
            &host,
            &json!({
                "kind": "slideshow",
                "update": deck_id,
                "title": "Wave Basics",
                "slides": [
                    { "id": "intro", "title": "Intro v2", "bodyHtml": "<p>Updated intro.</p>" },
                    { "id": "middle", "title": "Patched Middle", "bodyHtml": "<p>Hand-tuned diagram.</p>" },
                    { "id": "recap", "title": "Recap", "bodyHtml": "<p>v = f lambda.</p>" }
                ]
            }),
            DEFAULT_LOCALE,
            None,
            &mut turn,
        )
        .await;
        assert!(full_update.record.ok, "full slides array update should succeed: {}", full_update.compact_json);
        let updated_html = host.stored_html.lock().unwrap().get(&deck_id).unwrap().clone();
        assert!(updated_html.contains("Updated intro."));
        assert!(updated_html.contains("Hand-tuned diagram."));
        assert!(updated_html.contains("v = f lambda."));
        assert!(extract_dk_source(&updated_html).is_some());
    }

    #[tokio::test]
    async fn execute_make_honours_judge_write_reroutes_and_reports_them() {
        // 1. Update rerouted to SaveAsNew creates a new artifact instead of patching.
        let host = MockMakeHost::default();
        *host.verdict.lock().unwrap() = Some(WriteCheckVerdict::SaveAsNew {
            instead_of_title: "Photosynthesis".into(),
        });
        let mut turn = TurnMade::new();
        let out = execute_make(
            &host,
            &json!({
                "kind": "lesson",
                "update": "exp-old",
                "title": "Roman Aqueducts",
                "html": "<article><h1>Roman Aqueducts</h1><p>Gravity channels</p><svg viewBox='0 0 9 9'></svg></article>"
            }),
            DEFAULT_LOCALE,
            None,
            &mut turn,
        )
        .await;
        assert!(out.record.ok, "{}", out.compact_json);
        assert_eq!(host.created.lock().unwrap().len(), 1);
        assert!(host.patched.lock().unwrap().is_empty());
        assert!(out.record.summary.starts_with("Created lesson"));
        let parsed: Value = serde_json::from_str(&out.compact_json).unwrap();
        assert_eq!(
            parsed["rerouted"],
            json!("Saved as a new artifact: it did not match \"Photosynthesis\", which is unchanged.")
        );

        // 2. New rerouted to SaveAsUpdate patches the existing artifact and does not consume the turn's new slot.
        let host2 = MockMakeHost::default();
        *host2.verdict.lock().unwrap() = Some(WriteCheckVerdict::SaveAsUpdate {
            explainer_id: "exp-existing".into(),
            title: "Photosynthesis".into(),
        });
        let mut turn2 = TurnMade::new();
        let out2 = execute_make(
            &host2,
            &json!({
                "kind": "lesson",
                "title": "Photosynthesis Revised",
                "html": "<article><h1>Photosynthesis</h1><p>Sunlight into glucose</p><svg viewBox='0 0 9 9'></svg></article>"
            }),
            DEFAULT_LOCALE,
            None,
            &mut turn2,
        )
        .await;
        assert!(out2.record.ok, "{}", out2.compact_json);
        assert!(host2.created.lock().unwrap().is_empty());
        assert_eq!(host2.patched.lock().unwrap().len(), 1);
        assert_eq!(host2.patched.lock().unwrap()[0].explainer_id, "exp-existing");
        assert!(out2.record.summary.starts_with("Updated lesson"));
        assert_eq!(turn2.new_artifacts, 0);
        let parsed2: Value = serde_json::from_str(&out2.compact_json).unwrap();
        assert_eq!(
            parsed2["rerouted"],
            json!("Saved as the next state of \"Photosynthesis\", already in this conversation.")
        );
    }

    #[tokio::test]
    async fn test_slideshow_update_with_unrelated_topic_makes_new_page_and_related_slide_updates() {
        let host = MockMakeHost::default();
        let mut turn = TurnMade::new();

        let created = execute_make(
            &host,
            &json!({
                "kind": "slideshow",
                "title": "Photosynthesis Overview",
                "subject": "Biology",
                "topic": "Plant Cells",
                "slides": [
                    {
                        "id": "light-stage",
                        "title": "Light-Dependent Reactions",
                        "bodyHtml": "<p>Chlorophyll molecules inside thylakoid membranes absorb solar photons, splitting water molecules into oxygen gas while generating adenosine triphosphate and nicotinamide adenine dinucleotide phosphate.</p>"
                    },
                    {
                        "id": "calvin-stage",
                        "title": "Calvin Cycle Carbon Fixation",
                        "bodyHtml": "<p>Enzymes in the chloroplast stroma fix atmospheric carbon dioxide into organic glucose sugars using stored chemical energy from the thylakoid electron transport chain.</p>"
                    }
                ]
            }),
            DEFAULT_LOCALE,
            None,
            &mut turn,
        )
        .await;
        assert!(created.record.ok, "initial deck failed: {}", created.compact_json);
        let old_id = created.record.explainer_id.expect("old deck id");

        // 1. Update targeting old_id with new slide ids on an unrelated topic must make a new page
        //    from the incoming slides only, leaving the old deck at version 1.
        let mut turn_unrelated = TurnMade::new();
        let unrelated = execute_make(
            &host,
            &json!({
                "kind": "slideshow",
                "update": old_id,
                "title": "Roman Aqueduct Engineering",
                "slides": [
                    {
                        "id": "arch-design",
                        "title": "Semicircular Stone Arches",
                        "bodyHtml": "<p>Roman surveyors built monumental masonry arcades across valleys using pozzolana mortar and semicircular voussoir arches to maintain a gentle downhill hydraulic gradient.</p>"
                    },
                    {
                        "id": "distribution-cisterns",
                        "title": "Urban Castellum Distribution",
                        "bodyHtml": "<p>Settling basins filtered river silt before gravity-fed lead conduits delivered municipal water to public baths, street fountains, and imperial villas.</p>"
                    }
                ]
            }),
            DEFAULT_LOCALE,
            None,
            &mut turn_unrelated,
        )
        .await;
        assert!(unrelated.record.ok, "unrelated update failed: {}", unrelated.compact_json);
        let new_id = unrelated.record.explainer_id.expect("new deck id");
        assert_ne!(new_id, old_id, "unrelated topic update must create a new deck, not overwrite the old one");
        assert_eq!(host.stored_version.lock().unwrap().get(&old_id).copied(), Some(1), "old deck version must remain 1");
        assert!(host.patched.lock().unwrap().is_empty(), "old deck must not be patched");
        let new_html = host.stored_html.lock().unwrap().get(&new_id).unwrap().clone();
        assert!(new_html.contains("Semicircular Stone Arches"), "new deck must contain incoming slides");
        assert!(!new_html.contains("Chlorophyll"), "new deck must not merge old deck slides");
        assert_eq!(
            host.stored_subject.lock().unwrap().get(&new_id).cloned().flatten(),
            None,
            "unrelated new deck without a subject must not inherit the old deck's subject"
        );
        let old_html = host.stored_html.lock().unwrap().get(&old_id).unwrap().clone();
        assert!(!old_html.contains("Roman surveyors"), "old deck must stay unchanged");

        // 1b. A deck saved as new when only the kind differs (targeting a Biology lesson on the
        //     same topic with no subject named) keeps the old page's subject so it is not unfiled.
        let mut turn_lesson = TurnMade::new();
        let lesson = execute_make(
            &host,
            &json!({
                "kind": "lesson",
                "title": "Photosynthesis Overview",
                "subject": "Biology",
                "topic": "Plant Cells",
                "html": "<article><h1>Photosynthesis Overview</h1><p>Chlorophyll in thylakoid membranes absorbs solar photons and splits water while the chloroplast stroma runs the Calvin cycle to fix carbon dioxide into glucose.</p><svg viewBox='0 0 9 9'></svg></article>"
            }),
            DEFAULT_LOCALE,
            None,
            &mut turn_lesson,
        )
        .await;
        let lesson_id = lesson.record.explainer_id.expect("lesson id");
        let mut turn_kind_switch = TurnMade::new();
        let kind_switch = execute_make(
            &host,
            &json!({
                "kind": "slideshow",
                "update": lesson_id,
                "title": "Photosynthesis Deck",
                "slides": [
                    {
                        "id": "s-photo",
                        "title": "Chloroplast Reactions",
                        "bodyHtml": "<p>Chlorophyll absorbs solar photons in thylakoid membranes and powers the Calvin cycle inside the chloroplast stroma to produce glucose.</p>"
                    }
                ]
            }),
            DEFAULT_LOCALE,
            None,
            &mut turn_kind_switch,
        )
        .await;
        assert!(kind_switch.record.ok, "kind-switch slideshow failed: {}", kind_switch.compact_json);
        let kind_switch_id = kind_switch.record.explainer_id.expect("kind-switch deck id");
        assert_ne!(kind_switch_id, lesson_id);
        assert_eq!(
            host.stored_subject.lock().unwrap().get(&kind_switch_id).cloned().flatten().as_deref(),
            Some("Biology"),
            "same-topic kind switch must keep the old page's subject"
        );

        // 2. Adding a related slide with a new id still updates and merges into the old deck.
        let mut turn_related = TurnMade::new();
        let related = execute_make(
            &host,
            &json!({
                "kind": "slideshow",
                "update": old_id,
                "title": "Photosynthesis Overview",
                "slides": [
                    {
                        "id": "stomata-exchange",
                        "title": "Stomata and Gas Exchange",
                        "bodyHtml": "<p>Guard cells open leaf stomata so carbon dioxide enters the chloroplast stroma for the Calvin cycle while oxygen from thylakoid water splitting exits.</p>"
                    }
                ]
            }),
            DEFAULT_LOCALE,
            None,
            &mut turn_related,
        )
        .await;
        assert!(related.record.ok, "related slide update failed: {}", related.compact_json);
        assert_eq!(related.record.explainer_id.as_deref(), Some(old_id.as_str()));
        assert_eq!(host.stored_version.lock().unwrap().get(&old_id).copied(), Some(2), "related slide must bump old deck to v2");
        let updated_html = host.stored_html.lock().unwrap().get(&old_id).unwrap().clone();
        assert!(updated_html.contains("Light-Dependent Reactions"), "merged deck must keep old slides");
        assert!(updated_html.contains("Stomata and Gas Exchange"), "merged deck must include new related slide");
    }

    #[tokio::test]
    async fn test_notebook_update_with_unrelated_topic_makes_new_page_and_related_cell_updates() {
        let host = MockMakeHost::default();
        let mut turn = TurnMade::new();

        let created = execute_make(
            &host,
            &json!({
                "kind": "notebook",
                "title": "Photosynthesis Lab Notebook",
                "subject": "Biology",
                "topic": "Plant Cells",
                "cells": [
                    {
                        "id": "c-light",
                        "type": "text",
                        "text": "Chlorophyll pigments inside thylakoid membranes absorb sunlight photons and split water into oxygen while producing adenosine triphosphate and nicotinamide adenine dinucleotide phosphate."
                    },
                    {
                        "id": "c-calvin",
                        "type": "text",
                        "text": "Inside the chloroplast stroma, rubisco enzymes fix carbon dioxide into glucose sugars through the cyclic reactions of the Calvin pathway."
                    }
                ]
            }),
            DEFAULT_LOCALE,
            None,
            &mut turn,
        )
        .await;
        assert!(created.record.ok, "initial notebook failed: {}", created.compact_json);
        let old_id = created.record.explainer_id.expect("old notebook id");

        // 1. Update targeting old_id with new cell ids on an unrelated topic must make a new page
        //    from the incoming cells only, leaving the old notebook at version 1.
        let mut turn_unrelated = TurnMade::new();
        let unrelated = execute_make(
            &host,
            &json!({
                "kind": "notebook",
                "update": old_id,
                "title": "Roman Aqueduct Engineering",
                "cells": [
                    {
                        "id": "aq-gradient",
                        "type": "text",
                        "text": "Roman surveyors laid masonry channels with a steady downhill hydraulic gradient across hills and valleys using semicircular stone arches and pozzolana mortar."
                    },
                    {
                        "id": "aq-cistern",
                        "type": "text",
                        "text": "Settling basins removed river silt before urban castellum cisterns routed gravity-fed water through lead conduits to public baths and fountains."
                    }
                ]
            }),
            DEFAULT_LOCALE,
            None,
            &mut turn_unrelated,
        )
        .await;
        assert!(unrelated.record.ok, "unrelated notebook update failed: {}", unrelated.compact_json);
        let new_id = unrelated.record.explainer_id.expect("new notebook id");
        assert_ne!(new_id, old_id, "unrelated topic update must create a new notebook, not overwrite the old one");
        assert_eq!(host.stored_version.lock().unwrap().get(&old_id).copied(), Some(1), "old notebook version must remain 1");
        assert!(host.patched.lock().unwrap().is_empty(), "old notebook must not be patched");
        let new_html = host.stored_html.lock().unwrap().get(&new_id).unwrap().clone();
        assert!(new_html.contains("Roman surveyors"), "new notebook must contain incoming cells");
        assert!(!new_html.contains("Chlorophyll"), "new notebook must not merge old notebook cells");
        assert_eq!(
            host.stored_subject.lock().unwrap().get(&new_id).cloned().flatten(),
            None,
            "unrelated new notebook without a subject must not inherit the old notebook's subject"
        );
        let old_html = host.stored_html.lock().unwrap().get(&old_id).unwrap().clone();
        assert!(!old_html.contains("Roman surveyors"), "old notebook must stay unchanged");

        // 1b. A notebook saved as new when only the kind differs keeps the old page's subject.
        let mut turn_lesson = TurnMade::new();
        let lesson = execute_make(
            &host,
            &json!({
                "kind": "lesson",
                "title": "Photosynthesis Lab",
                "subject": "Biology",
                "topic": "Plant Cells",
                "html": "<article><h1>Photosynthesis Lab</h1><p>Chlorophyll pigments in thylakoid membranes absorb sunlight photons and split water while rubisco in the chloroplast stroma fixes carbon dioxide in the Calvin cycle.</p><svg viewBox='0 0 9 9'></svg></article>"
            }),
            DEFAULT_LOCALE,
            None,
            &mut turn_lesson,
        )
        .await;
        let lesson_id = lesson.record.explainer_id.expect("lesson id");
        let mut turn_kind_switch = TurnMade::new();
        let kind_switch = execute_make(
            &host,
            &json!({
                "kind": "notebook",
                "update": lesson_id,
                "title": "Photosynthesis Practice Notebook",
                "cells": [
                    {
                        "id": "nb-photo",
                        "type": "text",
                        "text": "Chlorophyll pigments in thylakoid membranes absorb sunlight photons and drive the Calvin cycle inside the chloroplast stroma."
                    }
                ]
            }),
            DEFAULT_LOCALE,
            None,
            &mut turn_kind_switch,
        )
        .await;
        assert!(kind_switch.record.ok, "kind-switch notebook failed: {}", kind_switch.compact_json);
        let kind_switch_id = kind_switch.record.explainer_id.expect("kind-switch notebook id");
        assert_ne!(kind_switch_id, lesson_id);
        assert_eq!(
            host.stored_subject.lock().unwrap().get(&kind_switch_id).cloned().flatten().as_deref(),
            Some("Biology"),
            "same-topic kind switch must keep the old page's subject"
        );

        // 2. Adding a related cell with a new id still updates and merges into the old notebook.
        let mut turn_related = TurnMade::new();
        let related = execute_make(
            &host,
            &json!({
                "kind": "notebook",
                "update": old_id,
                "title": "Photosynthesis Lab Notebook",
                "cells": [
                    {
                        "id": "c-stomata",
                        "type": "text",
                        "text": "Leaf stomata regulate carbon dioxide diffusion into the chloroplast stroma for the Calvin cycle while releasing oxygen from thylakoid water splitting."
                    }
                ]
            }),
            DEFAULT_LOCALE,
            None,
            &mut turn_related,
        )
        .await;
        assert!(related.record.ok, "related cell update failed: {}", related.compact_json);
        assert_eq!(related.record.explainer_id.as_deref(), Some(old_id.as_str()));
        assert_eq!(host.stored_version.lock().unwrap().get(&old_id).copied(), Some(2), "related cell must bump old notebook to v2");
        let updated_html = host.stored_html.lock().unwrap().get(&old_id).unwrap().clone();
        assert!(updated_html.contains("Chlorophyll pigments"), "merged notebook must keep old cells");
        assert!(updated_html.contains("Leaf stomata regulate"), "merged notebook must include new related cell");
    }

    #[tokio::test]
    async fn passive_step_advances_when_tutor_makes_next_step_after_learner_message() {
        let host = MockMakeHost::default();
        let mut arc = Some(
            Arc::from_plan(
                &json!({
                    "goal": "Learn periodic trends",
                    "steps": [
                        { "purpose": "keep", "kind": "cheatsheet", "title": "Trend summary" },
                        { "purpose": "practise", "kind": "quiz", "title": "Trend check" },
                        { "purpose": "keep", "kind": "flashcards", "title": "Trend cards" }
                    ]
                }),
                None,
            )
            .expect("valid arc"),
        );

        // Make step 1 (passive cheatsheet).
        let mut turn1 = TurnMade::new();
        let s1 = execute_make(
            &host,
            &json!({
                "kind": "cheatsheet",
                "step": 1,
                "title": "Trend summary",
                "sections": [{ "title": "Radius", "items": [{ "term": "Across period", "text": "Decreases" }] }]
            }),
            DEFAULT_LOCALE,
            arc.as_mut(),
            &mut turn1,
        )
        .await;
        assert!(s1.record.ok, "step 1 failed: {}", s1.compact_json);

        // Making step 2 BEFORE any learner message is still refused.
        let mut turn1_second = TurnMade::new();
        let blocked = execute_make(
            &host,
            &json!({
                "kind": "quiz",
                "step": 2,
                "title": "Trend check",
                "questions": [{ "q": "Radius across a period?", "options": ["Decreases", "Increases"], "answer": 0, "explanation": "More protons pull electrons closer." }]
            }),
            DEFAULT_LOCALE,
            arc.as_mut(),
            &mut turn1_second,
        )
        .await;
        assert!(!blocked.record.ok, "must block step 2 before any learner message");

        // Once ANY learner message arrives (no word matching), making step 2 completes step 1 and advances.
        assert!(arc.as_mut().unwrap().note_learner_message());
        let mut turn2 = TurnMade::new();
        let s2 = execute_make(
            &host,
            &json!({
                "kind": "quiz",
                "step": 2,
                "title": "Trend check",
                "questions": [{ "q": "Radius across a period?", "options": ["Decreases", "Increases"], "answer": 0, "explanation": "More protons pull electrons closer." }]
            }),
            DEFAULT_LOCALE,
            arc.as_mut(),
            &mut turn2,
        )
        .await;
        assert!(s2.record.ok, "step 2 after learner message failed: {}", s2.compact_json);
        let arc_ref = arc.as_ref().unwrap();
        assert!(arc_ref.steps[0].done.is_some(), "passive step 1 must be marked done when step 2 is made");
        assert!(arc_ref.steps[1].artifact_id.is_some(), "step 2 must be marked made");

        // Step 2 (quiz) is NOT passive: even after a learner message, step 3 waits for quiz completion.
        assert!(arc.as_mut().unwrap().note_learner_message());
        let mut turn3 = TurnMade::new();
        let blocked_quiz = execute_make(
            &host,
            &json!({
                "kind": "flashcards",
                "step": 3,
                "title": "Trend cards",
                "cards": [{ "front": "Atomic radius across a period", "back": "Decreases" }]
            }),
            DEFAULT_LOCALE,
            arc.as_mut(),
            &mut turn3,
        )
        .await;
        assert!(!blocked_quiz.record.ok, "interactive quiz step must not advance passively");
    }

    #[tokio::test]
    async fn make_never_turns_an_unmade_board_into_the_step_after_it() {
        let notebook = json!({
            "kind": "notebook",
            "title": "Why brighter",
            "cells": [{ "id": "c1", "type": "text", "text": "Faculae outshine the spots." }]
        });
        let plan = json!({ "goal": "Sunspots", "steps": [
            { "purpose": "explore", "kind": "board", "title": "Bet first" },
            { "purpose": "explain", "kind": "lesson", "title": "Why brighter" },
            { "purpose": "practise", "kind": "notebook", "title": "Work it" }
        ] });
        // The step after the board is made and unfinished, then finished without closing the board.
        for done in [None, Some("learner moved on".to_string())] {
            let host = MockMakeHost::default();
            let mut arc = Arc::from_plan(&plan, None).unwrap();
            arc.mark_made(1, "les-2");
            arc.note_learner_message();
            arc.steps[1].done = done;
            let mut arc = Some(arc);
            let out = execute_make(&host, &notebook, DEFAULT_LOCALE, arc.as_mut(), &mut TurnMade::new()).await;
            assert!(out.record.ok, "{}", out.compact_json);
            let arc = arc.unwrap();
            assert_eq!((arc.steps[0].kind.as_str(), &arc.steps[0].artifact_id), ("board", &None));
            assert!(arc.steps[2].artifact_id.is_some(), "the notebook belongs to step 3");
        }

        // Nothing left that a build can write: refuse and leave the board alone.
        let host = MockMakeHost::default();
        let mut arc = Arc::from_plan(&plan, None).unwrap();
        arc.mark_made(1, "les-2");
        arc.mark_made(2, "nb-3");
        let mut arc = Some(arc);
        let out = execute_make(&host, &notebook, DEFAULT_LOCALE, arc.as_mut(), &mut TurnMade::new()).await;
        assert!(!out.record.ok, "{}", out.compact_json);
        assert_eq!(arc.unwrap().steps[0].kind, "board");
        assert!(host.created.lock().unwrap().is_empty());
    }
}
