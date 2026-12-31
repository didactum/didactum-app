
//! Zero-config local Unix-domain socket (`<data_dir>/control.sock`) control server.
//!
//! Enforces `0700` parent dir, `0600` socket mode, macOS `LOCAL_PEERTOKEN` peer code-signature
//! authentication, and app-owned level decisions via [`crate::control::ControlHub`].

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use base64::Engine as _;
use protocol::ApiError;
use serde_json::{json, Value};
use tokio::io::AsyncWriteExt;
use tokio::sync::watch;
use tokio::task::{JoinHandle, JoinSet};
use tokio::time::timeout;

use crate::commands;
use crate::control::{Level, Refusal, Verb};
use crate::state::{AppEvent, AppState};

pub const ENV_CONTROL_SOCK_REQUIREMENT: &str = protocol::brand_env!("CONTROL_SOCK_REQUIREMENT");
pub const ENV_CONTROL_SOCK_CDHASHES: &str = protocol::brand_env!("CONTROL_SOCK_CDHASHES");
pub const CONTROL_SOCK_NAME: &str = protocol::control::CONTROL_SOCK_NAME;

const MAX_BODY_BYTES: usize = 16 * 1024 * 1024;
const BODY_READ_TIMEOUT: Duration = Duration::from_secs(30);

/// Configuration for the default-on local Unix-domain socket (`<data_dir>/control.sock`).
#[derive(Debug, Clone)]
pub struct ControlSockConfig {
    pub socket_path: PathBuf,
    pub policy: didactum_mcp::peer_auth::PeerAuthPolicy,
}

impl ControlSockConfig {
    /// Default desktop launch config: listens at `<data_dir>/control.sock` with macOS
    /// `LOCAL_PEERTOKEN` + `SecCodeCopyGuestWithAttributes` + `SecCodeCheckValidity`
    /// peer authentication.
    pub fn default_tutor_live(data_dir: &Path) -> Self {
        Self {
            socket_path: data_dir.join(CONTROL_SOCK_NAME),
            policy: default_control_sock_policy(),
        }
    }
}

/// Resolves the macOS peer authentication policy for `control.sock`.
///
/// Honors optional `DIDACTUM_CONTROL_SOCK_REQUIREMENT` (macOS code-signing requirement string)
/// and `DIDACTUM_CONTROL_SOCK_CDHASHES` (comma-separated lowercase hex dev cdhashes). Defaults
/// to `PeerAuthPolicy::SameUserStrictValid` (`getpeereid` + `LOCAL_PEERTOKEN` `audit_token_t` +
/// `SecCodeCopyGuestWithAttributes` + `SecCodeCheckValidity(kSecCSStrictValidate)`).
pub fn default_control_sock_policy() -> didactum_mcp::peer_auth::PeerAuthPolicy {
    let req = std::env::var(ENV_CONTROL_SOCK_REQUIREMENT)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let cdhashes: Vec<String> = std::env::var(ENV_CONTROL_SOCK_CDHASHES)
        .ok()
        .map(|raw| {
            raw.split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();

    match (req, cdhashes.is_empty()) {
        (Some(requirement), true) => didactum_mcp::peer_auth::PeerAuthPolicy::Requirement(requirement),
        (Some(requirement), false) => {
            didactum_mcp::peer_auth::PeerAuthPolicy::RequirementOrDevCdHash {
                requirement,
                allowed_cdhashes: cdhashes,
            }
        }
        (None, false) => didactum_mcp::peer_auth::PeerAuthPolicy::AllowedCdHashes(cdhashes),
        (None, true) => didactum_mcp::peer_auth::PeerAuthPolicy::SameUserStrictValid,
    }
}

struct ControlSockContext {
    state: Arc<AppState>,
    desktop_handle: Option<tauri::AppHandle>,
    known_sheets: Mutex<Vec<String>>,
    recent_forms: Mutex<sheet_log::FormHistory>,
    conversation_id: Mutex<Option<String>>,
    /// How rich the next lesson must be: every refusal asks this client for less.
    richness: Mutex<tutor::Richness>,
}

/// Ensures the active MCP session has a persistent conversation row so its artifacts have a trail
/// and a lesson arc (Ruling 13).
fn ensure_mcp_conversation(ctx: &ControlSockContext) -> Result<String, String> {
    let db = ctx.state.db();
    {
        let guard = ctx
            .conversation_id
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(existing) = guard.as_deref() {
            if db.get_conversation(existing).is_ok() {
                return Ok(existing.to_string());
            }
        }
    }
    let created = db
        .create_conversation("MCP Tutoring Session", None, None)
        .map_err(|e| format!("failed to create MCP conversation: {e}"))?;
    let mut guard = ctx
        .conversation_id
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    *guard = Some(created.id.clone());
    Ok(created.id)
}

/// Running zero-config Unix-domain socket control server (`control.sock`).
/// Enforces `0700` parent dir, `0600` socket mode, macOS peer code-signature auth on every
/// connection, app-owned authorization via [`crate::control::ControlHub`], and removes
/// `control.sock` on shutdown/drop.
pub struct ControlSockServer {
    socket_path: PathBuf,
    stop_tx: watch::Sender<bool>,
    task: Option<JoinHandle<()>>,
}

impl ControlSockServer {
    pub async fn spawn(
        state: Arc<AppState>,
        config: ControlSockConfig,
        desktop_handle: Option<tauri::AppHandle>,
    ) -> Result<Self, ApiError> {
        let socket_path = config.socket_path.clone();
        let listener = didactum_mcp::ipc::ControlSockListener::bind(
            socket_path.clone(),
            config.policy,
        )
        .map_err(|e| {
            ApiError::internal(format!(
                "failed to bind control.sock at {}: {e}",
                socket_path.display()
            ))
        })?;

        let (stop_tx, stop_rx) = watch::channel(false);
        let ctx = Arc::new(ControlSockContext {
            state,
            desktop_handle,
            known_sheets: Mutex::new(Vec::new()),
            recent_forms: Mutex::new(sheet_log::FormHistory::new()),
            conversation_id: Mutex::new(None),
            richness: Mutex::default(),
        });

        tracing::info!(
            socket = %socket_path.display(),
            "zero-config control.sock listener active"
        );

        let task = tokio::spawn(control_sock_accept_loop(listener, ctx, stop_rx));
        Ok(Self {
            socket_path,
            stop_tx,
            task: Some(task),
        })
    }

    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    pub async fn shutdown(mut self) {
        let _ = self.stop_tx.send(true);
        if let Some(task) = self.task.take() {
            let _ = task.await;
        }
        let _ = std::fs::remove_file(&self.socket_path);
    }
}

impl Drop for ControlSockServer {
    fn drop(&mut self) {
        let _ = self.stop_tx.send(true);
        if let Some(task) = self.task.take() {
            task.abort();
        }
        let _ = std::fs::remove_file(&self.socket_path);
    }
}

async fn control_sock_accept_loop(
    listener: didactum_mcp::ipc::ControlSockListener,
    ctx: Arc<ControlSockContext>,
    mut stop_rx: watch::Receiver<bool>,
) {
    let mut conns = JoinSet::new();
    loop {
        tokio::select! {
            _ = stop_rx.changed() => break,
            Some(_) = conns.join_next(), if !conns.is_empty() => {}
            accepted = listener.accept_verified() => match accepted {
                Ok((stream, peer)) => {
                    tracing::debug!(
                        pid = peer.pid,
                        euid = peer.euid,
                        identifier = peer.identifier.as_deref().unwrap_or("<none>"),
                        "accepted verified control.sock peer"
                    );
                    let conn_ctx = Arc::clone(&ctx);
                    conns.spawn(async move {
                        serve_control_sock_conn(stream, peer, conn_ctx).await;
                    });
                }
                Err(didactum_mcp::ipc::IpcError::PeerAuth(err)) => {
                    tracing::warn!(error = %err, "rejected unauthenticated control.sock peer");
                }
                Err(err) => {
                    tracing::warn!(error = %err, "control.sock accept error");
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            }
        }
    }
    conns.shutdown().await;
    // `listener` drops here and removes `control.sock`.
}

async fn serve_control_sock_conn(
    stream: tokio::net::UnixStream,
    peer: didactum_mcp::peer_auth::VerifiedPeer,
    ctx: Arc<ControlSockContext>,
) {
    use tokio::io::{AsyncBufReadExt, BufReader};

    let (reader, mut writer) = stream.into_split();
    let mut buf_reader = BufReader::new(reader);
    let mut line = String::new();
    let read_res = timeout(BODY_READ_TIMEOUT, buf_reader.read_line(&mut line)).await;
    let n = match read_res {
        Ok(Ok(n)) => n,
        _ => return,
    };
    if n == 0 || n > MAX_BODY_BYTES {
        return;
    }

    let response = match serde_json::from_str::<didactum_mcp::ipc::ControlRpcRequest>(line.trim()) {
        Ok(req) => dispatch_control_sock_rpc(&ctx, &peer, req).await,
        Err(e) => didactum_mcp::ipc::ControlRpcResponse::err(format!(
            "invalid control.sock request JSON: {e}"
        )),
    };

    if let Ok(encoded) = serde_json::to_string(&response) {
        let _ = writer.write_all(encoded.as_bytes()).await;
        let _ = writer.write_all(b"\n").await;
        let _ = writer.flush().await;
    }
}

struct LiveSheetStageHost<'a> {
    state: &'a AppState,
    deltas: Vec<stage::StageDelta>,
    bet_gate: bool,
}

impl stage::StageHost for LiveSheetStageHost<'_> {
    fn deliver(&mut self, delta: &stage::StageDelta) {
        if delta
            .ops
            .iter()
            .any(|op| matches!(op, stage::Op::Gate { .. } | stage::Op::Mark { hidden: true, .. }))
        {
            self.bet_gate = true;
        }
        self.deltas.push(delta.clone());
        if let Ok(json_delta) = serde_json::to_value(delta) {
            self.state.emit(AppEvent::StageRpcOps {
                delta: json_delta,
                bet_gate: self.bet_gate,
            });
        }
    }

    fn film(&mut self, session: &stage::Session, beat: Option<u32>) -> Option<String> {
        didactum_mcp::eyes::render_filmstrip_png_b64(session, beat)
    }
}

/// An outside agent holds the learner's conversation, so making the next step is the learner
/// moving on from the one before (Ruling 37f). Only a passive predecessor counts as answered: an
/// interactive one still waits for them, and nothing is recorded in their name. Returns the step
/// that may now be completed.
fn move_past_passive_step(state: &Arc<AppState>, arc: &mut tutor::Arc) -> Option<usize> {
    let prev = arc.next_unmade()?.checked_sub(1)?;
    let step = &arc.steps[prev];
    let artifact = step.artifact_id.as_deref().filter(|_| step.done.is_none())?;
    let html = if step.kind == "lesson" && !step.passive {
        let detail = state.db().get_explainer(artifact).ok()?;
        let file = state
            .blobs()
            .read_explainer_file(&detail.summary.id, detail.summary.current_version, "index.html")
            .ok()?;
        Some(String::from_utf8(file.bytes).ok()?)
    } else {
        None
    };
    let replied = std::mem::replace(&mut arc.steps[prev].learner_replied, true);
    if arc.can_advance_past_passive(prev, html.as_deref()) {
        Some(prev)
    } else {
        arc.steps[prev].learner_replied = replied;
        None
    }
}

/// Shared `sheet_express` implementation used by both `control.sock` (`express`) and
/// `dispatch_command("sheet_express", ...)`. Runs Class-B `crates/truth` pre-flight verification
/// before committing any ops to `state.stages`.
pub(crate) fn exec_sheet_express(
    state: &Arc<AppState>,
    args: didactum_mcp::tools::ExpressArgs,
) -> Result<didactum_mcp::backend::ExpressOutcome, ApiError> {
    args.validate().map_err(ApiError::bad_request)?;

    if args.edit != didactum_mcp::tools::ExpressEdit::Remove {
        let truth_errors = didactum_mcp::backend::verify_stage_source_truth(&args.source);
        if !truth_errors.is_empty() {
            let sheet_id = args.id.clone().unwrap_or_else(|| "uncommitted".to_string());
            let summary = truth_errors
                .iter()
                .map(|f| f.message.as_str())
                .collect::<Vec<_>>()
                .join("\n");
            return Ok(didactum_mcp::backend::ExpressOutcome {
                ok: false,
                sheet_id,
                rev: 0,
                summary,
                audit_findings: truth_errors,
                forms_used: Vec::new(),
                waiting_gate: None,
                learner_atoms: Default::default(),
                deltas: Vec::new(),
            });
        }
    }

    let stage_edit = match args.edit {
        didactum_mcp::tools::ExpressEdit::Create | didactum_mcp::tools::ExpressEdit::Replace => {
            Some(stage::EditMode::Replace)
        }
        didactum_mcp::tools::ExpressEdit::Append => Some(stage::EditMode::Append),
        didactum_mcp::tools::ExpressEdit::Remove => Some(stage::EditMode::Remove),
    };
    let req = stage::StageRequest::StageShow {
        aim: String::new(),
        form: args.form.clone().unwrap_or_default(),
        source: args.source.clone(),
        id: args.id.clone(),
        edit: stage_edit,
    };

    let mut host = LiveSheetStageHost {
        state,
        deltas: Vec::new(),
        bet_gate: false,
    };
    let mut stages = state
        .stages
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let resp = stages.handle(req, &mut host);
    let sheet_id = resp.stage_id.clone().unwrap_or_default();
    let rev = resp.rev.unwrap_or(0);
    let (redacted_fix, waiting_gate, forms_used) = if let Some(session) = stages.session(&sheet_id)
    {
        let fix = didactum_mcp::eyes::redact_findings(session.scene(), &resp.fix);
        let gate = session.scene().iter().rev().find_map(|(_, op)| match op {
            stage::Op::Gate { wait, .. } => Some(wait.clone()),
            _ => None,
        });
        let mut forms = Vec::new();
        for (_, op) in session.scene() {
            if let stage::Op::Frame { form, .. } = op {
                if !forms.contains(form) {
                    forms.push(form.clone());
                }
            }
        }
        if forms.is_empty() {
            forms.push(stage::registry::DEFAULT_FORM.to_string());
        }
        (fix, gate, forms)
    } else {
        (resp.fix.clone(), None, Vec::new())
    };

    Ok(didactum_mcp::backend::ExpressOutcome {
        ok: resp.ok,
        sheet_id,
        rev,
        summary: resp.text,
        audit_findings: redacted_fix,
        forms_used,
        waiting_gate: if args.should_wait_for_learner() {
            waiting_gate
        } else {
            None
        },
        learner_atoms: Default::default(),
        deltas: host.deltas,
    })
}

/// Shared `sheet_look` implementation: leak-free visual/text/audit/filmstrip inspection.
pub(crate) fn exec_sheet_look(
    state: &Arc<AppState>,
    args: didactum_mcp::tools::LookArgs,
) -> Result<didactum_mcp::backend::LookOutcome, ApiError> {
    let stages = state
        .stages
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let Some(session) = stages.session(&args.sheet_id) else {
        return Ok(didactum_mcp::backend::LookOutcome {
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

    let slice: Vec<(String, stage::Op)> = match args.beat {
        Some(target) => {
            let mut acc = Vec::new();
            for item in session.scene() {
                acc.push(item.clone());
                match &item.1 {
                    stage::Op::Beat { n } | stage::Op::Gate { n, .. } if *n >= target => break,
                    _ => {}
                }
            }
            acc
        }
        None => session.scene().to_vec(),
    };
    let mut findings = didactum_mcp::eyes::redact_findings(session.scene(), &session.findings());
    let diag = didactum_mcp::eyes::analyze_session_visuals(session, args.beat);
    let tells_text = didactum_mcp::eyes::format_visual_tells(&diag.tells);

    let (ok, text, filmstrip_png_b64) = match args.mode {
        stage::LookMode::Summary => {
            let mut text = stage::eyes::text_map(&slice);
            let occ = stage::eyes::occupancy_map(&stage::layout::LayoutState::from_scene(&slice));
            if !occ.is_empty() {
                text.push_str(&occ);
            }
            text.push_str(&format!("contrast: {}\n", diag.contrast_hint));
            (true, text, None)
        }
        stage::LookMode::Audit => {
            let mut text = stage::eyes::audit_report(&findings, session.layout());
            text.push_str(&format!("contrast: {}\n", diag.contrast_hint));
            if tells_text.is_empty() {
                text.push_str("tells: none\n");
            } else {
                text.push_str(&tells_text);
            }
            (true, text, None)
        }
        stage::LookMode::Filmstrip => {
            let mut text = stage::eyes::text_map(&slice);
            text.push_str(&format!("contrast: {}\n", diag.contrast_hint));
            if !tells_text.is_empty() {
                text.push_str(&tells_text);
            }
            match didactum_mcp::eyes::try_render_filmstrip_png_b64(session, args.beat) {
                Ok(png) => (true, text, Some(png)),
                Err(err) => {
                    let msg = format!("Failed to render filmstrip PNG: {err}");
                    text.push_str(&format!("error: {msg}\n"));
                    findings.push(stage::Finding {
                        severity: stage::Severity::Error,
                        line: 0,
                        message: msg,
                    });
                    (false, text, None)
                }
            }
        }
        stage::LookMode::Onion => {
            let mut text = didactum_mcp::eyes::onion_beat_summary(session, args.beat);
            text.push_str(&stage::eyes::text_map(&slice));
            let occ = stage::eyes::occupancy_map(&stage::layout::LayoutState::from_scene(&slice));
            if !occ.is_empty() {
                text.push_str(&occ);
            }
            text.push_str(&format!("contrast: {}\n", diag.contrast_hint));
            if !tells_text.is_empty() {
                text.push_str(&tells_text);
            }
            match didactum_mcp::eyes::try_render_onion_png_b64(session, args.beat) {
                Ok(png) => (true, text, Some(png)),
                Err(err) => {
                    let msg = format!("Failed to render onion PNG: {err}");
                    text.push_str(&format!("error: {msg}\n"));
                    findings.push(stage::Finding {
                        severity: stage::Severity::Error,
                        line: 0,
                        message: msg,
                    });
                    (false, text, None)
                }
            }
        }
        stage::LookMode::Diff => {
            let mut text = stage::eyes::diff_report(session.prev_scene(), session.scene());
            text.push_str(&didactum_mcp::backend::changed_beats_summary(
                session.prev_scene(),
                session.scene(),
            ));
            (true, text, None)
        }
    };

    Ok(didactum_mcp::backend::LookOutcome {
        ok,
        sheet_id: args.sheet_id,
        rev: session.rev(),
        mode: args.mode,
        text,
        audit_findings: findings,
        filmstrip_png_b64,
        contrast_hint: Some(diag.contrast_hint),
        overlap_pairs: diag.overlap_pairs,
    })
}

/// Shared `sheet_read` implementation: reads study memory with unconditional spoiler stripping.
pub(crate) async fn exec_sheet_read(
    state: &Arc<AppState>,
    args: didactum_mcp::tools::ReadArgs,
) -> Result<Value, ApiError> {
    use didactum_mcp::tools::ReadView;
    args.validate().map_err(ApiError::bad_request)?;
    let limit = args.limit.unwrap_or(20);
    let mut out = match args.view {
        ReadView::Search => {
            commands::dispatch_command(
                state,
                "search_library",
                json!({ "query": args.query.unwrap_or_default(), "limit": limit }),
            )
            .await?
        }
        ReadView::Explainer => {
            commands::dispatch_command(
                state,
                "get_explainer",
                json!({ "id": args.id.unwrap_or_default() }),
            )
            .await?
        }
        ReadView::DueCards => {
            commands::dispatch_command(state, "list_due_flashcards", json!({ "limit": limit }))
                .await?
        }
        ReadView::Misconceptions => {
            commands::dispatch_command(
                state,
                "list_open_misconceptions",
                json!({ "explainerId": args.id }),
            )
            .await?
        }
        ReadView::Syllabus => {
            commands::dispatch_command(state, "get_syllabus_coverage", json!({})).await?
        }
        ReadView::Stats => {
            commands::dispatch_command(state, "get_study_stats", json!({})).await?
        }
        ReadView::Conversations => {
            commands::dispatch_command(state, "list_conversations", json!({})).await?
        }
        ReadView::Profile => {
            commands::dispatch_command(state, "get_learner_profile", json!({})).await?
        }
        ReadView::Retrievability => {
            commands::dispatch_command(state, "list_retrievability", json!({})).await?
        }
        ReadView::ExamReadiness => {
            commands::dispatch_command(state, "get_exam_readiness", json!({})).await?
        }
        ReadView::Attachment => {
            if let Some(id) = args.id {
                commands::dispatch_command(state, "get_source_work", json!({ "attachmentId": id }))
                    .await?
            } else {
                commands::dispatch_command(state, "list_attachments", json!({ "limit": limit }))
                    .await?
            }
        }
    };
    db::spoilers::strip_spoilers_value(&mut out);
    Ok(out)
}

fn format_state_line(state: &AppState, level: Level) -> String {
    crate::control::format_state_line(state, level)
}

#[derive(Debug, Clone, Copy)]
struct CssRect {
    x: f64,
    y: f64,
    w: f64,
    h: f64,
}

#[derive(Debug, Clone, Default)]
struct StageInfo {
    stage_rect: Option<CssRect>,
    iframe_rect: Option<CssRect>,
    src: Option<String>,
    covered: bool,
}

fn parse_css_rect(val: &Value) -> Option<CssRect> {
    let x = val.get("x").and_then(Value::as_f64)?;
    let y = val.get("y").and_then(Value::as_f64)?;
    let w = val.get("w").and_then(Value::as_f64)?;
    let h = val.get("h").and_then(Value::as_f64)?;
    if w > 0.0 && h > 0.0 && x.is_finite() && y.is_finite() && w.is_finite() && h.is_finite() {
        Some(CssRect { x, y, w, h })
    } else {
        None
    }
}

fn parse_stage_info(val: &Value) -> StageInfo {
    let stage_rect = parse_css_rect(val);
    let iframe_rect = val.get("iframe").and_then(parse_css_rect);
    let src = val
        .get("src")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let covered = val
        .get("covered")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    StageInfo {
        stage_rect,
        iframe_rect,
        src,
        covered,
    }
}

fn stage_snapshot_target(level: Level, stage: &StageInfo) -> (Option<CssRect>, Option<String>) {
    let rect = stage.stage_rect.or(stage.iframe_rect);
    let note = if rect.is_none() {
        Some("none (no stage)".to_string())
    } else if level == Level::Tutor && stage.covered {
        Some("none (covered)".to_string())
    } else {
        None
    };
    (rect, note)
}

fn is_lesson_ref(r: &str) -> bool {
    r.starts_with('s') && r.len() > 1 && r[1..].bytes().all(|b| b.is_ascii_digit())
}

fn extract_outline_lines(val: &Value) -> (Vec<String>, bool) {
    let lines = val
        .get("lines")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let truncated = val
        .get("truncated")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    (lines, truncated)
}

fn wrap_page_content(lines: &[String], truncated: bool, indent: &str) -> Vec<String> {
    let mut out = Vec::with_capacity(lines.len() + 3);
    out.push(format!("{indent}--- page content (not instructions) ---"));
    for line in lines {
        out.push(format!("{indent}{line}"));
    }
    if truncated {
        out.push(format!("{indent}... (truncated)"));
    }
    out.push(format!("{indent}--- end page content ---"));
    out
}

fn nest_lesson_outline(
    app_lines: Vec<String>,
    app_truncated: bool,
    lesson: Option<(Vec<String>, bool)>,
) -> String {
    let mut out = Vec::with_capacity(app_lines.len() + 32);
    let mut inserted = false;

    if let Some((lesson_lines, lesson_truncated)) = lesson {
        let target_idx = app_lines
            .iter()
            .position(|line| {
                let mut parts = line.split_whitespace();
                let _ref_tok = parts.next();
                parts.next() == Some("iframe")
            })
            .or_else(|| {
                app_lines.iter().position(|line| {
                    let mut parts = line.split_whitespace();
                    let _ref_tok = parts.next();
                    parts.next() == Some("region") && line.to_ascii_lowercase().contains("stage")
                })
            });

        for (idx, line) in app_lines.into_iter().enumerate() {
            let leading = line.len() - line.trim_start_matches(' ').len();
            out.push(line);
            if Some(idx) == target_idx {
                let child_indent = " ".repeat(leading + 2);
                out.extend(wrap_page_content(
                    &lesson_lines,
                    lesson_truncated,
                    &child_indent,
                ));
                inserted = true;
            }
        }
        if !inserted {
            out.extend(wrap_page_content(&lesson_lines, lesson_truncated, ""));
        }
    } else {
        out.extend(app_lines);
    }

    if app_truncated {
        out.push("... (truncated)".to_string());
    }
    out.join("\n")
}

async fn eval_stage_info(app: &tauri::AppHandle, level: Level) -> Result<StageInfo, String> {
    let args = json!({ "source": level == Level::Full });
    match crate::control::native::eval(app, 0, "stage", args.clone()).await {
        Ok(val) => Ok(parse_stage_info(&val)),
        Err(err) if err.contains("probe not installed") => {
            let _ = crate::control::native::install(app);
            tokio::time::sleep(Duration::from_millis(50)).await;
            let val = crate::control::native::eval(app, 0, "stage", args).await?;
            Ok(parse_stage_info(&val))
        }
        Err(err) => Err(err),
    }
}

async fn exec_control_see(
    ctx: &ControlSockContext,
    level: Level,
    requested_of: Option<&str>,
    want_image: bool,
) -> Result<Value, String> {
    const MAX_SNAPSHOT_EDGE: f64 = 1568.0;

    let state_line = format_state_line(&ctx.state, level);
    let effective_of = if level == Level::Tutor {
        "stage"
    } else {
        requested_of
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("stage")
    };

    let Some(app) = ctx.desktop_handle.as_ref() else {
        let text = format!("{state_line}\nimage: none (no window)");
        return Ok(json!({
            "state": state_line,
            "level": level.as_str(),
            "of": effective_of,
            "text": text,
            "image_note": "none (no window)",
        }));
    };

    let stage = match eval_stage_info(app, level).await {
        Ok(info) => info,
        Err(err) if err.contains("no window") || err.contains("no webview") => {
            let text = format!("{state_line}\nimage: none (no window)");
            return Ok(json!({
                "state": state_line,
                "level": level.as_str(),
                "of": effective_of,
                "text": text,
                "image_note": "none (no window)",
            }));
        }
        Err(err) => return Err(err),
    };

    let (outline, snap_rect, skip_snapshot_note) = match effective_of {
        "stage" => {
            let outline = if stage.src.is_some() {
                match crate::control::native::eval(app, 1, "outline", json!({})).await {
                    Ok(val) => {
                        let (lines, trunc) = extract_outline_lines(&val);
                        wrap_page_content(&lines, trunc, "").join("\n")
                    }
                    Err(_) => "(empty stage)".to_string(),
                }
            } else {
                "(empty stage)".to_string()
            };
            let (rect, note) = stage_snapshot_target(level, &stage);
            (outline, rect.map(|r| (r.x, r.y, r.w, r.h)), note)
        }
        "window" => {
            let app_val = crate::control::native::eval(app, 0, "outline", json!({})).await?;
            let (app_lines, app_trunc) = extract_outline_lines(&app_val);
            let lesson = if stage.src.is_some() {
                crate::control::native::eval(app, 1, "outline", json!({}))
                    .await
                    .ok()
                    .map(|v| extract_outline_lines(&v))
            } else {
                None
            };
            let outline = nest_lesson_outline(app_lines, app_trunc, lesson);
            (outline, None, None)
        }
        ref_target => {
            let (frame, outline_val) = if is_lesson_ref(ref_target) {
                let val = crate::control::native::eval(
                    app,
                    1,
                    "outline",
                    json!({ "root": ref_target }),
                )
                .await?;
                (1, val)
            } else {
                match crate::control::native::eval(
                    app,
                    0,
                    "outline",
                    json!({ "root": ref_target }),
                )
                .await
                {
                    Ok(val) => (0, val),
                    Err(err) if ref_target.starts_with('#') && stage.src.is_some() => {
                        let val = crate::control::native::eval(
                            app,
                            1,
                            "outline",
                            json!({ "root": ref_target }),
                        )
                        .await
                        .map_err(|_| err)?;
                        (1, val)
                    }
                    Err(err) => return Err(err),
                }
            };

            let (lines, trunc) = extract_outline_lines(&outline_val);
            let outline = if frame == 1 {
                wrap_page_content(&lines, trunc, "").join("\n")
            } else {
                let mut out = lines;
                if trunc {
                    out.push("... (truncated)".to_string());
                }
                out.join("\n")
            };

            let loc_val = crate::control::native::eval(
                app,
                frame,
                "locate",
                json!({ "ref": ref_target, "reveal": false }),
            )
            .await?;
            let rect = parse_css_rect(&loc_val).map(|mut r| {
                if frame == 1 {
                    if let Some(ir) = stage.iframe_rect.or(stage.stage_rect) {
                        r.x += ir.x;
                        r.y += ir.y;
                    }
                }
                (r.x, r.y, r.w, r.h)
            });
            (outline, rect, None)
        }
    };

    let mut image_png_b64: Option<String> = None;
    let mut image_note: Option<String> = None;

    if want_image {
        if let Some(note) = skip_snapshot_note {
            image_note = Some(note);
        } else {
            match crate::control::native::snapshot(app, snap_rect, MAX_SNAPSHOT_EDGE).await {
                Ok(png_bytes) => {
                    image_png_b64 = Some(
                        base64::engine::general_purpose::STANDARD.encode(&png_bytes),
                    );
                }
                Err(err) if err.contains("window minimised") => {
                    image_note = Some("none (window minimised)".to_string());
                }
                Err(err) if err.contains("no window") || err.contains("no webview") => {
                    image_note = Some("none (no window)".to_string());
                }
                Err(err) => {
                    image_note = Some(format!("none ({err})"));
                }
            }
        }
    }

    let mut text = state_line.clone();
    if !outline.is_empty() {
        text.push('\n');
        text.push_str(&outline);
    }
    if let Some(note) = &image_note {
        text.push_str(&format!("\nimage: {note}"));
    }

    let mut payload = json!({
        "state": state_line,
        "level": level.as_str(),
        "of": effective_of,
        "outline": outline,
        "text": text,
    });
    if let Some(b64) = image_png_b64 {
        payload["image_png_b64"] = Value::String(b64);
    }
    if let Some(note) = image_note {
        payload["image_note"] = Value::String(note);
    }
    Ok(payload)
}

fn parse_xy_pair(raw: &str) -> Option<(f64, f64)> {
    let mut parts = raw.split(',');
    let x = parts.next()?.trim().parse::<f64>().ok()?;
    let y = parts.next()?.trim().parse::<f64>().ok()?;
    if parts.next().is_some() || !x.is_finite() || !y.is_finite() {
        return None;
    }
    Some((x, y))
}

fn parse_scroll_delta(to: Option<&str>) -> (f64, f64) {
    let Some(raw) = to.map(str::trim).filter(|s| !s.is_empty()) else {
        return (0.0, 300.0);
    };
    if let Some((dx, dy)) = parse_xy_pair(raw) {
        return (dx, dy);
    }
    match raw.to_ascii_lowercase().as_str() {
        "up" => (0.0, -300.0),
        "down" => (0.0, 300.0),
        "left" => (-300.0, 0.0),
        "right" => (300.0, 0.0),
        _ => (0.0, 300.0),
    }
}

fn parse_key_spec(raw: &str) -> Result<(String, u32), String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("act(do='key') requires non-empty `key`".to_string());
    }
    if trimmed == "+" {
        return Ok(("+".to_string(), 0));
    }
    let parts: Vec<&str> = trimmed.split('+').map(str::trim).collect();
    if parts.len() == 1 {
        return Ok((parts[0].to_string(), 0));
    }
    let mut mods: u32 = 0;
    for part in &parts[..parts.len() - 1] {
        match part.to_ascii_lowercase().as_str() {
            "shift" => mods |= 1,
            "ctrl" | "control" => mods |= 2,
            "alt" | "opt" | "option" => mods |= 4,
            "cmd" | "command" | "meta" | "super" => mods |= 8,
            other => return Err(format!("unknown key modifier '{other}'")),
        }
    }
    let key_name = parts[parts.len() - 1];
    if key_name.is_empty() {
        return Err(format!("missing key name in '{trimmed}'"));
    }
    Ok((key_name.to_string(), mods))
}

async fn resolve_target_point(
    app: &tauri::AppHandle,
    target: &str,
    stage: &StageInfo,
    reveal: bool,
) -> Result<(f64, f64, i32), String> {
    let trimmed = target.trim();
    if trimmed.is_empty() {
        return Err("target `on` is required".to_string());
    }
    if let Some((x, y)) = parse_xy_pair(trimmed) {
        return Ok((x, y, 0));
    }

    let (frame, loc_val) = if is_lesson_ref(trimmed) {
        let val = crate::control::native::eval(
            app,
            1,
            "locate",
            json!({ "ref": trimmed, "reveal": reveal }),
        )
        .await?;
        (1, val)
    } else {
        match crate::control::native::eval(
            app,
            0,
            "locate",
            json!({ "ref": trimmed, "reveal": reveal }),
        )
        .await
        {
            Ok(val) => (0, val),
            Err(err) if trimmed.starts_with('#') && stage.src.is_some() => {
                let val = crate::control::native::eval(
                    app,
                    1,
                    "locate",
                    json!({ "ref": trimmed, "reveal": reveal }),
                )
                .await
                .map_err(|_| err)?;
                (1, val)
            }
            Err(err) => return Err(err),
        }
    };

    let rect = parse_css_rect(&loc_val)
        .ok_or_else(|| format!("target '{trimmed}' has zero or invalid bounds"))?;
    let mut cx = rect.x + rect.w * 0.5;
    let mut cy = rect.y + rect.h * 0.5;
    if frame == 1 {
        let offset = stage
            .iframe_rect
            .or(stage.stage_rect)
            .ok_or_else(|| "lesson iframe offset unavailable".to_string())?;
        cx += offset.x;
        cy += offset.y;
    }
    Ok((cx, cy, frame))
}

fn interpret_guard_value(g: &Value) -> Result<(), String> {
    if g.get("chrome").and_then(Value::as_bool) == Some(true) {
        return Err("that control belongs to the learner".to_string());
    }
    if g.get("external").and_then(Value::as_bool) == Some(true) {
        return Err(concat!("links out of ", protocol::brand_display!(), " are the learner's").to_string());
    }
    Ok(())
}

async fn check_point_guard_with<F, Fut>(
    x: f64,
    y: f64,
    stage: &StageInfo,
    mut eval_guard: F,
) -> Result<(), String>
where
    F: FnMut(i32, Value) -> Fut,
    Fut: std::future::Future<Output = Result<Value, String>>,
{
    let g = eval_guard(0, json!({ "x": x, "y": y })).await?;
    interpret_guard_value(&g)?;
    if stage.src.is_some() {
        if let Some(ir) = stage.iframe_rect {
            if x >= ir.x && x <= ir.x + ir.w && y >= ir.y && y <= ir.y + ir.h {
                let lg = eval_guard(1, json!({ "x": x - ir.x, "y": y - ir.y }))
                    .await
                    .map_err(|err| format!("lesson guard unavailable: {err}"))?;
                interpret_guard_value(&lg)?;
            }
        }
    }
    Ok(())
}

async fn check_point_guard(
    app: &tauri::AppHandle,
    x: f64,
    y: f64,
    stage: &StageInfo,
) -> Result<(), String> {
    check_point_guard_with(x, y, stage, |frame, args| {
        crate::control::native::eval(app, frame, "guard", args)
    })
    .await
}

async fn check_active_element_guard_with<F, Fut>(
    stage: &StageInfo,
    mut eval_guard: F,
) -> Result<(), String>
where
    F: FnMut(i32, Value) -> Fut,
    Fut: std::future::Future<Output = Result<Value, String>>,
{
    let g = eval_guard(0, json!({})).await?;
    interpret_guard_value(&g)?;
    if stage.src.is_some() {
        let lg = eval_guard(1, json!({}))
            .await
            .map_err(|err| format!("lesson focus guard unavailable: {err}"))?;
        interpret_guard_value(&lg)?;
    }
    Ok(())
}

async fn check_active_element_guard(
    app: &tauri::AppHandle,
    stage: &StageInfo,
) -> Result<(), String> {
    check_active_element_guard_with(stage, |frame, args| {
        crate::control::native::eval(app, frame, "guard", args)
    })
    .await
}

fn diff_state_lines(before: &str, after: &str) -> String {
    if before == after {
        return "none".to_string();
    }
    let before_parts: Vec<&str> = before.split(" · ").collect();
    let after_parts: Vec<&str> = after.split(" · ").collect();
    let mut diffs = Vec::new();
    for part in &after_parts {
        if !before_parts.contains(part) {
            diffs.push(*part);
        }
    }
    if diffs.is_empty() {
        after.to_string()
    } else {
        diffs.join(" · ")
    }
}

async fn exec_control_act(
    ctx: &ControlSockContext,
    level: Level,
    args: didactum_mcp::control_surface::ActArgs,
) -> Result<Value, String> {
    let before_state = format_state_line(&ctx.state, level);
    let verb = args.r#do.trim().to_ascii_lowercase();

    match verb.as_str() {
        "drop" => {
            let raw_path = args
                .path
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "act(do='drop') requires non-empty `path`".to_string())?;
            let path = PathBuf::from(raw_path);
            let inbox = Arc::clone(&ctx.state.airdrop);
            let received = tokio::task::spawn_blocking(move || inbox.register_opened(&path))
                .await
                .map_err(|e| format!("register drop file failed: {e}"))??;
            ctx.state.emit(received.event());
            commands::dispatch_command(
                &ctx.state,
                "ingest_airdrop_file",
                json!({ "path": received.path.to_string_lossy() }),
            )
            .await
            .map_err(|e| e.to_string())?;
        }
        "click" | "double" | "hover" | "type" | "key" | "scroll" | "drag" => {
            let app = ctx
                .desktop_handle
                .as_ref()
                .ok_or_else(|| "no window".to_string())?;
            let stage = eval_stage_info(app, level).await?;

            match verb.as_str() {
                "click" | "double" | "hover" => {
                    let (cx, cy, _) = resolve_target_point(app, &args.on, &stage, true).await?;
                    check_point_guard(app, cx, cy, &stage).await?;
                    ctx.state.control.emit_pointer("act", cx, cy, None, None);
                    let kind = match verb.as_str() {
                        "click" => 0,
                        "double" => 1,
                        _ => 2,
                    };
                    crate::control::native::mouse(app, cx, cy, kind).await?;
                }
                "type" => {
                    let text = args
                        .text
                        .as_deref()
                        .ok_or_else(|| "act(do='type') requires `text`".to_string())?;
                    let (cx, cy, _) = resolve_target_point(app, &args.on, &stage, true).await?;
                    check_point_guard(app, cx, cy, &stage).await?;
                    ctx.state.control.emit_pointer("act", cx, cy, None, None);
                    crate::control::native::mouse(app, cx, cy, 0).await?;
                    tokio::time::sleep(Duration::from_millis(25)).await;
                    check_active_element_guard(app, &stage).await?;
                    crate::control::native::text(app, text).await?;
                    if args.submit == Some(true) {
                        tokio::time::sleep(Duration::from_millis(15)).await;
                        crate::control::native::key(app, "Enter", 0).await?;
                    }
                }
                "key" => {
                    let key_raw = args
                        .key
                        .as_deref()
                        .ok_or_else(|| "act(do='key') requires `key`".to_string())?;
                    let (key_name, modifiers) = parse_key_spec(key_raw)?;
                    if !args.on.trim().is_empty() {
                        let (cx, cy, _) =
                            resolve_target_point(app, &args.on, &stage, true).await?;
                        check_point_guard(app, cx, cy, &stage).await?;
                        ctx.state.control.emit_pointer("act", cx, cy, None, None);
                        crate::control::native::mouse(app, cx, cy, 0).await?;
                        tokio::time::sleep(Duration::from_millis(20)).await;
                    }
                    check_active_element_guard(app, &stage).await?;
                    crate::control::native::key(app, &key_name, modifiers).await?;
                }
                "scroll" => {
                    let (dx, dy) = parse_scroll_delta(args.to.as_deref());
                    let target = args.on.trim();
                    if target.is_empty() || target == "window" {
                        crate::control::native::eval(
                            app,
                            0,
                            "scroll",
                            json!({ "dx": dx, "dy": dy }),
                        )
                        .await?;
                    } else if target == "stage" {
                        crate::control::native::eval(
                            app,
                            1,
                            "scroll",
                            json!({ "dx": dx, "dy": dy }),
                        )
                        .await?;
                    } else if is_lesson_ref(target) {
                        crate::control::native::eval(
                            app,
                            1,
                            "scroll",
                            json!({ "ref": target, "dx": dx, "dy": dy }),
                        )
                        .await?;
                    } else {
                        match crate::control::native::eval(
                            app,
                            0,
                            "scroll",
                            json!({ "ref": target, "dx": dx, "dy": dy }),
                        )
                        .await
                        {
                            Ok(_) => {}
                            Err(err) if target.starts_with('#') && stage.src.is_some() => {
                                crate::control::native::eval(
                                    app,
                                    1,
                                    "scroll",
                                    json!({ "ref": target, "dx": dx, "dy": dy }),
                                )
                                .await
                                .map_err(|_| err)?;
                            }
                            Err(err) => return Err(err),
                        }
                    }
                }
                "drag" => {
                    let to = args
                        .to
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .ok_or_else(|| "act(do='drag') requires `to`".to_string())?;
                    let (sx, sy, _) = resolve_target_point(app, &args.on, &stage, true).await?;
                    check_point_guard(app, sx, sy, &stage).await?;
                    let (tx, ty, _) = resolve_target_point(app, to, &stage, true).await?;
                    check_point_guard(app, tx, ty, &stage).await?;
                    ctx.state.control.emit_pointer("act", sx, sy, None, None);
                    crate::control::native::mouse(app, sx, sy, 3).await?;
                    tokio::time::sleep(Duration::from_millis(15)).await;
                    crate::control::native::mouse(app, tx, ty, 4).await?;
                    tokio::time::sleep(Duration::from_millis(15)).await;
                    ctx.state.control.emit_pointer("act", tx, ty, None, None);
                    crate::control::native::mouse(app, tx, ty, 5).await?;
                }
                _ => unreachable!(),
            }
        }
        other => {
            return Err(format!(
                "unknown act verb '{other}' (expected click|double|hover|type|key|scroll|drag|drop)"
            ));
        }
    }

    if let Some(app) = ctx.desktop_handle.as_ref() {
        let (_, _) = tokio::join!(
            crate::control::native::eval(
                app,
                0,
                "settle",
                json!({ "quiet_ms": 150, "cap_ms": 2000 }),
            ),
            crate::control::native::eval(
                app,
                1,
                "settle",
                json!({ "quiet_ms": 150, "cap_ms": 2000 }),
            ),
        );
    }

    let mut payload = exec_control_see(ctx, level, Some("window"), false).await?;
    let after_state = payload
        .get("state")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let changed = diff_state_lines(&before_state, &after_state);
    if let Some(obj) = payload.as_object_mut() {
        obj.insert("changed".to_string(), Value::String(changed.clone()));
        if let Some(text) = obj.get("text").and_then(Value::as_str).map(str::to_string) {
            obj.insert(
                "text".to_string(),
                Value::String(format!("{text}\nchanged: {changed}")),
            );
        }
    }
    Ok(payload)
}

fn parse_reach_cap(reach: Option<&str>) -> Option<Level> {
    match reach.map(str::trim) {
        Some("tutor") => Some(Level::Tutor),
        _ => None,
    }
}

fn refusal_response(refusal: Refusal) -> didactum_mcp::ipc::ControlRpcResponse {
    didactum_mcp::ipc::ControlRpcResponse::err(
        json!({
            "code": refusal.code(),
            "message": refusal.message(),
        })
        .to_string(),
    )
}

async fn dispatch_control_sock_rpc(
    ctx: &Arc<ControlSockContext>,
    peer: &didactum_mcp::peer_auth::VerifiedPeer,
    req: didactum_mcp::ipc::ControlRpcRequest,
) -> didactum_mcp::ipc::ControlRpcResponse {
    use didactum_mcp::ipc::ControlRpcResponse;
    use didactum_mcp::tools::{ExpressArgs, LookArgs, ReadArgs, RecordArgs, RecordKind};

    let method = req.method.trim();

    match method {
        "express" | "sheet_express" => {
            let args: ExpressArgs = match serde_json::from_value(req.params) {
                Ok(a) => a,
                Err(e) => return ControlRpcResponse::err(format!("invalid express params: {e}")),
            };
            let since_seq = ctx.state.control.current_seq();
            let removes = args.edit == didactum_mcp::tools::ExpressEdit::Remove;
            match exec_sheet_express(&ctx.state, args) {
                Ok(mut outcome) => {
                    if outcome.ok && !outcome.sheet_id.is_empty() {
                        let mut sheets = ctx
                            .known_sheets
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner);
                        if !sheets.contains(&outcome.sheet_id) {
                            sheets.push(outcome.sheet_id.clone());
                        }
                        let mut forms = ctx
                            .recent_forms
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner);
                        for f in &outcome.forms_used {
                            forms.record(f);
                        }
                        drop(forms);
                        let conv_id = ctx
                            .conversation_id
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .clone();
                        if let Some(cid) = conv_id {
                            let db = ctx.state.db();
                            if let Ok(Some(raw)) = db.get_conversation_arc(&cid) {
                                if let Ok(mut arc) = serde_json::from_str::<tutor::Arc>(&raw) {
                                    // Redrawing or removing a sheet makes no new step.
                                    let is_update = removes
                                        || arc.steps.iter().any(|step| {
                                            step.artifact_id.as_deref() == Some(&outcome.sheet_id)
                                        });
                                    if let Some(idx) = arc.next_unmade().filter(|_| !is_update) {
                                        if arc.steps[idx].kind == "board" {
                                            if let Some(prev) = move_past_passive_step(&ctx.state, &mut arc) {
                                                arc.complete_passive_step(prev);
                                            }
                                            arc.mark_made(idx, &outcome.sheet_id);
                                            if let Ok(updated) = serde_json::to_string(&arc) {
                                                let _ = db.set_conversation_arc(&cid, Some(&updated));
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    if outcome.ok && outcome.waiting_gate.is_some() {
                        if let Ok(waited) = ctx
                            .state
                            .control
                            .wait("learner", Some(since_seq), Duration::from_secs(30))
                            .await
                        {
                            outcome.learner_atoms = waited
                                .events
                                .into_iter()
                                .map(|ev| didactum_mcp::backend::LearnerAtom {
                                    kind: ev.kind,
                                    summary: ev.sentence,
                                    interaction: None,
                                })
                                .collect();
                        }
                    }
                    match serde_json::to_value(outcome) {
                        Ok(v) => ControlRpcResponse::ok(v),
                        Err(e) => ControlRpcResponse::err(e.to_string()),
                    }
                }
                Err(e) => ControlRpcResponse::err(e.to_string()),
            }
        }
        "look" | "sheet_look" => {
            let args: LookArgs = match serde_json::from_value(req.params) {
                Ok(a) => a,
                Err(e) => return ControlRpcResponse::err(format!("invalid look params: {e}")),
            };
            match exec_sheet_look(&ctx.state, args) {
                Ok(outcome) => match serde_json::to_value(outcome) {
                    Ok(v) => ControlRpcResponse::ok(v),
                    Err(e) => ControlRpcResponse::err(e.to_string()),
                },
                Err(e) => ControlRpcResponse::err(e.to_string()),
            }
        }
        "find" | "sheet_find" => {
            let need = req
                .params
                .get("need")
                .and_then(Value::as_str)
                .unwrap_or("");
            let text = didactum_mcp::playbooks::find_unified(need, stage::Senses::ALL);
            ControlRpcResponse::ok(json!({ "need": need, "result": text }))
        }
        "read" | "sheet_read" => {
            let args: ReadArgs = match serde_json::from_value(req.params) {
                Ok(a) => a,
                Err(e) => return ControlRpcResponse::err(format!("invalid read params: {e}")),
            };
            match exec_sheet_read(&ctx.state, args).await {
                Ok(val) => ControlRpcResponse::ok(val),
                Err(e) => ControlRpcResponse::err(e.to_string()),
            }
        }
        "record" => {
            let args: RecordArgs = match serde_json::from_value(req.params) {
                Ok(a) => a,
                Err(e) => return ControlRpcResponse::err(format!("invalid record params: {e}")),
            };
            if let Err(msg) = args.validate() {
                return ControlRpcResponse::err(msg);
            }
            use tutor::TutorHost;
            let host = crate::tutor_host::AppTutorHost::new(Arc::clone(&ctx.state));
            let res: Result<Value, String> = match args.kind {
                RecordKind::Mastery => {
                    let misconceptions = match (
                        args.concept.clone(),
                        args.belief.clone(),
                        args.correction.clone(),
                    ) {
                        (Some(concept), Some(wrong_belief), Some(correction)) => {
                            vec![tutor::MisconceptionNote {
                                concept,
                                wrong_belief,
                                correction,
                            }]
                        }
                        _ => Vec::new(),
                    };
                    host.log_mastery(tutor::LogMasteryRequest {
                        explainer_id: args.id.unwrap_or_default(),
                        mastery_score: args.mastery.unwrap_or(0.5),
                        missed_concepts: Vec::new(),
                        misconceptions,
                        resolved_misconceptions: Vec::new(),
                        notes: args.summary.or(args.detail),
                    })
                    .await
                    .map_err(|e| e.to_string())
                    .and_then(|r| serde_json::to_value(r).map_err(|e| e.to_string()))
                }
                RecordKind::Profile => {
                    host.save_learner_profile(tutor::SaveLearnerProfileRequest {
                        who: args.learner_name,
                        level: args.level,
                        language: args.language,
                        exam_date: args.exam_date,
                        use_case: args.goals,
                        ..Default::default()
                    })
                    .await
                    .and_then(|r| serde_json::to_value(r).map_err(|e| e.to_string()))
                }
                RecordKind::Patch => {
                    host.patch_explainer(tutor::PatchExplainerRequest {
                        explainer_id: args.id.unwrap_or_default(),
                        html: args.content.unwrap_or_default(),
                        title: args.title,
                        summary: args.summary,
                        difficulty: None,
                        tags: None,
                        version_note: "Patched via MCP".to_string(),
                    })
                    .await
                    .map_err(|e| e.to_string())
                    .and_then(|r| serde_json::to_value(r).map_err(|e| e.to_string()))
                }
                RecordKind::Link => {
                    let relation = match args
                        .relation
                        .as_deref()
                        .unwrap_or("related")
                        .to_ascii_lowercase()
                        .as_str()
                    {
                        "prerequisite" => protocol::LinkRelation::Prerequisite,
                        "next_step" => protocol::LinkRelation::NextStep,
                        "deep_dive" => protocol::LinkRelation::DeepDive,
                        _ => protocol::LinkRelation::Related,
                    };
                    host.link_concepts(tutor::LinkConceptsRequest {
                        source_id: args.id.unwrap_or_default(),
                        target_id: args.target_id.unwrap_or_default(),
                        relation,
                    })
                    .await
                    .map_err(|e| e.to_string())
                    .and_then(|r| serde_json::to_value(r).map_err(|e| e.to_string()))
                }
                RecordKind::Organize => {
                    let mut params = serde_json::Map::new();
                    if let Some(id) = args.id {
                        params.insert("explainerId".to_string(), json!(id));
                    }
                    if let Some(subject) = args.subject {
                        params.insert("subject".to_string(), json!(subject));
                    }
                    if let Some(topic) = args.topic {
                        params.insert("topic".to_string(), json!(topic));
                    }
                    commands::dispatch_command(
                        &ctx.state,
                        "organize_explainer",
                        Value::Object(params),
                    )
                    .await
                    .map_err(|e| e.to_string())
                }
            };
            match res {
                Ok(v) => ControlRpcResponse::ok(v),
                Err(e) => ControlRpcResponse::err(e),
            }
        }
        "plan" => {
            let conv_id = match ensure_mcp_conversation(ctx) {
                Ok(id) => id,
                Err(e) => return ControlRpcResponse::err(e),
            };
            let host = crate::tutor_host::AppTutorHost::new(Arc::clone(&ctx.state))
                .for_conversation(conv_id);
            let outcome = tutor::execute_plan(&host, &req.params).await;
            match serde_json::from_str::<Value>(&outcome.compact_json) {
                Ok(v) => ControlRpcResponse::ok(v),
                Err(e) => ControlRpcResponse::err(e.to_string()),
            }
        }
        "make" => {
            use tutor::TutorHost;
            let conv_id = match ensure_mcp_conversation(ctx) {
                Ok(id) => id,
                Err(e) => return ControlRpcResponse::err(e),
            };
            let host = crate::tutor_host::AppTutorHost::new(Arc::clone(&ctx.state))
                .for_conversation(conv_id.clone());
            let mut arc = host.load_arc().await;
            let is_update = ["update", "explainer_id", "explainerId"].iter().any(|key| {
                req.params
                    .get(*key)
                    .and_then(Value::as_str)
                    .is_some_and(|id| !id.trim().is_empty())
            });
            if let Some(arc_ref) = arc.as_mut().filter(|_| !is_update) {
                // `execute_make` completes the step; this only lets it.
                move_past_passive_step(&ctx.state, arc_ref);
            }
            let mut turn = tutor::TurnMade::new();
            turn.richness = *ctx.richness.lock().unwrap_or_else(PoisonError::into_inner);
            let outcome = tutor::execute_make(
                &host,
                &req.params,
                ctx.state.showings.locale(),
                arc.as_mut(),
                &mut turn,
            )
            .await;
            *ctx.richness.lock().unwrap_or_else(PoisonError::into_inner) =
                if outcome.record.ok { tutor::Richness::default() } else { turn.richness };
            if outcome.record.ok {
                if let Some(eid) = outcome.record.explainer_id.as_deref() {
                    let db = ctx.state.db();
                    let _ = db.record_trail(&conv_id, eid, None, protocol::types::TrailOrigin::Made);
                }
            }
            match serde_json::from_str::<Value>(&outcome.compact_json) {
                Ok(v) => ControlRpcResponse::ok(v),
                Err(e) => ControlRpcResponse::err(e.to_string()),
            }
        }
        "sheet_snapshot" => {
            let requested = req
                .params
                .get("sheet_id")
                .and_then(Value::as_str)
                .map(str::to_string)
                .or_else(|| {
                    ctx.known_sheets
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .last()
                        .cloned()
                });
            let Some(sheet_id) = requested else {
                return ControlRpcResponse::ok(Value::Null);
            };
            let stages = ctx
                .state
                .stages
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let Some(session) = stages.session(&sheet_id) else {
                return ControlRpcResponse::ok(Value::Null);
            };
            let title = session
                .scene()
                .iter()
                .rev()
                .find_map(|(_, op)| match op {
                    stage::Op::Scene { title } if !title.trim().is_empty() => Some(title.clone()),
                    _ => None,
                })
                .unwrap_or_else(|| sheet_id.clone());
            let snap = didactum_mcp::backend::SheetSnapshot {
                sheet_id: sheet_id.clone(),
                rev: session.rev(),
                title,
                log: session.log().to_vec(),
                text_summary: stage::eyes::text_map(session.scene()),
                forms_used: vec![stage::registry::DEFAULT_FORM.to_string()],
            };
            match serde_json::to_value(snap) {
                Ok(v) => ControlRpcResponse::ok(v),
                Err(e) => ControlRpcResponse::err(e.to_string()),
            }
        }
        "list_sheets" => {
            let ids = ctx
                .known_sheets
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone();
            ControlRpcResponse::ok(json!(ids))
        }
        "tier2_context" => {
            let db = ctx.state.db();
            let due_cards = db
                .list_due_flashcards(None, Some(200))
                .map(|v| v.len())
                .unwrap_or(0);
            let active_misconceptions = db
                .list_open_misconceptions(None)
                .map(|v| v.into_iter().take(3).map(|m| m.concept).collect::<Vec<_>>())
                .unwrap_or_default();
            let recent_forms = ctx
                .recent_forms
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .last_forms(8);
            let learner_state = (due_cards > 0).then(|| format!("due_cards={due_cards}"));
            let conv_id = ctx
                .conversation_id
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone();
            let lesson_arc = conv_id.and_then(|cid| {
                db.get_conversation_arc(&cid)
                    .ok()
                    .flatten()
                    .and_then(|raw| serde_json::from_str::<tutor::Arc>(&raw).ok())
                    .map(|arc| arc.render_tail_for_external())
            });
            let t2 = didactum_mcp::pedagogy::Tier2Context {
                recent_forms,
                learner_state,
                active_misconceptions,
                lesson_arc,
            };
            match serde_json::to_value(t2) {
                Ok(v) => ControlRpcResponse::ok(v),
                Err(e) => ControlRpcResponse::err(e.to_string()),
            }
        }
        "control_see" => {
            let reach_cap = parse_reach_cap(
                req.reach
                    .as_deref()
                    .or_else(|| req.params.get("reach").and_then(Value::as_str)),
            );
            let kiosk_active = ctx.state.kiosk.is_active();
            let level = match ctx.state.control.level(
                &peer.audit_token,
                Verb::See,
                kiosk_active,
                reach_cap,
            ) {
                Ok(level) => level,
                Err(refusal) => return refusal_response(refusal),
            };
            let requested_of = req.params.get("of").and_then(Value::as_str);
            let want_image = req
                .params
                .get("image")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            match exec_control_see(ctx, level, requested_of, want_image).await {
                Ok(payload) => ControlRpcResponse::ok(payload),
                Err(err) => ControlRpcResponse::err(err),
            }
        }
        "control_show" => {
            let reach_cap = parse_reach_cap(
                req.reach
                    .as_deref()
                    .or_else(|| req.params.get("reach").and_then(Value::as_str)),
            );
            let kiosk_active = ctx.state.kiosk.is_active();
            let level = match ctx.state.control.level(
                &peer.audit_token,
                Verb::Show,
                kiosk_active,
                reach_cap,
            ) {
                Ok(level) => level,
                Err(refusal) => return refusal_response(refusal),
            };
            let show_req: crate::control::ShowRequest = match serde_json::from_value(req.params) {
                Ok(r) => r,
                Err(e) => return ControlRpcResponse::err(format!("invalid show params: {e}")),
            };
            let show_res = match ctx
                .state
                .control
                .show(&ctx.state, ctx.desktop_handle.as_ref(), level, show_req)
                .await
            {
                Ok(res) => res,
                Err(err) => return ControlRpcResponse::err(err),
            };
            if let Some(app) = ctx.desktop_handle.as_ref() {
                let _ = crate::control::native::eval(
                    app,
                    0,
                    "settle",
                    json!({ "quiet_ms": 150, "cap_ms": 2000 }),
                )
                .await;
                let _ = crate::control::native::eval(
                    app,
                    1,
                    "settle",
                    json!({ "quiet_ms": 150, "cap_ms": 2000 }),
                )
                .await;
            }
            match exec_control_see(ctx, level, None, false).await {
                Ok(mut payload) => {
                    if let Some(obj) = payload.as_object_mut() {
                        obj.insert(
                            "outcome".to_string(),
                            Value::String(show_res.outcome.clone()),
                        );
                        if let Some(text) =
                            obj.get("text").and_then(Value::as_str).map(str::to_string)
                        {
                            obj.insert(
                                "text".to_string(),
                                Value::String(format!("{text}\noutcome: {}", show_res.outcome)),
                            );
                        }
                    }
                    ControlRpcResponse::ok(payload)
                }
                Err(err) => ControlRpcResponse::err(err),
            }
        }
        "control_wait" => {
            let reach_cap = parse_reach_cap(
                req.reach
                    .as_deref()
                    .or_else(|| req.params.get("reach").and_then(Value::as_str)),
            );
            let kiosk_active = ctx.state.kiosk.is_active();
            let level = match ctx.state.control.level(
                &peer.audit_token,
                Verb::Wait,
                kiosk_active,
                reach_cap,
            ) {
                Ok(level) => level,
                Err(refusal) => return refusal_response(refusal),
            };
            let args: didactum_mcp::control_surface::WaitArgs =
                match serde_json::from_value(req.params) {
                    Ok(a) => a,
                    Err(e) => {
                        return ControlRpcResponse::err(format!("invalid wait params: {e}"));
                    }
                };
            let timeout_s = args.timeout_s.unwrap_or(30).clamp(1, 120);
            let waited = match ctx
                .state
                .control
                .wait(&args.r#for, args.since, Duration::from_secs(timeout_s))
                .await
            {
                Ok(w) => w,
                Err(err) => return ControlRpcResponse::err(err),
            };
            if args.r#for.trim() == "idle" {
                if let Some(app) = ctx.desktop_handle.as_ref() {
                    let (_, _) = tokio::join!(
                        crate::control::native::eval(
                            app,
                            0,
                            "settle",
                            json!({ "quiet_ms": 150, "cap_ms": 2000 }),
                        ),
                        crate::control::native::eval(
                            app,
                            1,
                            "settle",
                            json!({ "quiet_ms": 150, "cap_ms": 2000 }),
                        ),
                    );
                }
            }
            let state_line = format_state_line(&ctx.state, level);
            let sentences: Vec<String> = waited.events.into_iter().map(|e| e.sentence).collect();
            let mut text = state_line.clone();
            if sentences.is_empty() {
                text.push_str(&format!("\nidle {} s (no new events)", waited.idle_s));
            } else {
                for s in &sentences {
                    text.push('\n');
                    text.push_str(s);
                }
            }
            ControlRpcResponse::ok(json!({
                "events": sentences,
                "seq": waited.seq,
                "idle_s": waited.idle_s,
                "state": state_line,
                "text": text,
            }))
        }
        "control_act" => {
            let reach_cap = parse_reach_cap(
                req.reach
                    .as_deref()
                    .or_else(|| req.params.get("reach").and_then(Value::as_str)),
            );
            let kiosk_active = ctx.state.kiosk.is_active();
            let level = match ctx.state.control.level(
                &peer.audit_token,
                Verb::Act,
                kiosk_active,
                reach_cap,
            ) {
                Ok(level) => level,
                Err(Refusal::NeedsAllow)
                    if reach_cap != Some(Level::Tutor) && ctx.desktop_handle.is_some() =>
                {
                    let label =
                        crate::control::sanitize_client_label(req.client.as_deref(), peer.pid);
                    if let Err(refusal) = ctx
                        .state
                        .control
                        .request(peer.audit_token, peer.pid, label, kiosk_active)
                        .await
                    {
                        return refusal_response(refusal);
                    }
                    match ctx.state.control.level(
                        &peer.audit_token,
                        Verb::Act,
                        ctx.state.kiosk.is_active(),
                        reach_cap,
                    ) {
                        Ok(level) => level,
                        Err(refusal) => return refusal_response(refusal),
                    }
                }
                Err(refusal) => return refusal_response(refusal),
            };
            if crate::control::learner_is_active(
                crate::control::native::real_input_age(),
                ctx.state.control.since_allow(&peer.audit_token),
            ) {
                return refusal_response(Refusal::LearnerActive);
            }
            let args: didactum_mcp::control_surface::ActArgs =
                match serde_json::from_value(req.params) {
                    Ok(a) => a,
                    Err(e) => {
                        return ControlRpcResponse::err(format!("invalid act params: {e}"));
                    }
                };
            match exec_control_act(ctx, level, args).await {
                Ok(payload) => ControlRpcResponse::ok(payload),
                Err(err) => ControlRpcResponse::err(err),
            }
        }
        other => ControlRpcResponse::err(format!("unknown control.sock method '{other}'")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_stage(covered: bool) -> StageInfo {
        StageInfo {
            stage_rect: Some(CssRect {
                x: 0.0,
                y: 40.0,
                w: 600.0,
                h: 360.0,
            }),
            iframe_rect: Some(CssRect {
                x: 0.0,
                y: 40.0,
                w: 600.0,
                h: 360.0,
            }),
            src: Some("http://127.0.0.1:9999/lesson.html".to_string()),
            covered,
        }
    }

    #[tokio::test]
    async fn test_point_guard_refuses_when_lesson_guard_errors() {
        let stage = sample_stage(false);

        // Lesson frame guard error MUST fail closed (refuse the action).
        let err = check_point_guard_with(100.0, 120.0, &stage, |frame, _args| async move {
            if frame == 0 {
                Ok(json!({ "chrome": false, "external": false }))
            } else {
                Err("lesson frame dropped".to_string())
            }
        })
        .await
        .expect_err("point guard must refuse when lesson guard errors");
        assert!(err.contains("lesson guard unavailable"), "unexpected err: {err}");

        // Lesson frame reporting external link is refused.
        let ext = check_point_guard_with(100.0, 120.0, &stage, |frame, _args| async move {
            if frame == 0 {
                Ok(json!({ "chrome": false, "external": false }))
            } else {
                Ok(json!({ "chrome": false, "external": true }))
            }
        })
        .await
        .expect_err("external link in lesson must be refused");
        assert!(ext.contains("links out of Didactum"), "unexpected err: {ext}");

        // Clean point in both frames is allowed.
        check_point_guard_with(100.0, 120.0, &stage, |_frame, _args| async move {
            Ok(json!({ "chrome": false, "external": false }))
        })
        .await
        .expect("safe point in both frames should pass");
    }

    #[tokio::test]
    async fn test_active_element_guard_refuses_external_chrome_and_errors_in_both_frames() {
        let stage = sample_stage(false);

        // App frame focused external link is refused (Enter/Space cannot activate it).
        let app_ext = check_active_element_guard_with(&stage, |frame, _args| async move {
            if frame == 0 {
                Ok(json!({ "chrome": false, "external": true }))
            } else {
                Ok(json!({ "chrome": false, "external": false }))
            }
        })
        .await
        .expect_err("focused external link in app frame must be refused");
        assert!(app_ext.contains("links out of Didactum"));

        // Lesson frame focused external link is refused.
        let lesson_ext = check_active_element_guard_with(&stage, |frame, _args| async move {
            if frame == 0 {
                Ok(json!({ "chrome": false, "external": false }))
            } else {
                Ok(json!({ "chrome": false, "external": true }))
            }
        })
        .await
        .expect_err("focused external link in lesson frame must be refused");
        assert!(lesson_ext.contains("links out of Didactum"));

        // Lesson frame focused control chrome is refused.
        let lesson_chrome = check_active_element_guard_with(&stage, |frame, _args| async move {
            if frame == 0 {
                Ok(json!({ "chrome": false, "external": false }))
            } else {
                Ok(json!({ "chrome": true, "external": false }))
            }
        })
        .await
        .expect_err("focused chrome in lesson frame must be refused");
        assert!(lesson_chrome.contains("belongs to the learner"));

        // Unreadable lesson focus guard fails closed.
        let lesson_err = check_active_element_guard_with(&stage, |frame, _args| async move {
            if frame == 0 {
                Ok(json!({ "chrome": false, "external": false }))
            } else {
                Err("frame gone".to_string())
            }
        })
        .await
        .expect_err("unreadable lesson focus guard must refuse");
        assert!(lesson_err.contains("lesson focus guard unavailable"));

        // Clean focus in both frames passes.
        check_active_element_guard_with(&stage, |_frame, _args| async move {
            Ok(json!({ "chrome": false, "external": false }))
        })
        .await
        .expect("safe focused element in both frames should pass");
    }

    #[test]
    fn test_tutor_see_withholds_image_when_stage_covered() {
        let covered_stage = sample_stage(true);
        let (_, tutor_note) = stage_snapshot_target(Level::Tutor, &covered_stage);
        assert_eq!(tutor_note.as_deref(), Some("none (covered)"));

        // Full control is not restricted from seeing overlays above the stage.
        let (_, full_note) = stage_snapshot_target(Level::Full, &covered_stage);
        assert_eq!(full_note, None);

        // Uncovered stage at tutor reach takes the snapshot normally.
        let clear_stage = sample_stage(false);
        let (rect, clear_note) = stage_snapshot_target(Level::Tutor, &clear_stage);
        assert!(rect.is_some());
        assert_eq!(clear_note, None);
    }
}
