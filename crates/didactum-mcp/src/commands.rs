//! `stage_explainer`, `stage_undo`, `stage_redo` and `stage_command_history`: typed, reversible
//! edits of a sheet. They work on a backend that holds the sheets itself; history listings carry
//! summaries only, so a hidden answer written into a sheet is never read back.

use rmcp::model::Tool;
use serde::Deserialize;
use serde_json::{json, Value};
use stage::api::{MAX_SOURCE_BYTES, MAX_SOURCE_LINES, MAX_STAGE_ID_CHARS};
use stage::explainer::EXPLAINER_SPEC;
use stage::{Severity, Session, StageCommand, StageDelta, StageHost, Stages};

use crate::backend::verify_stage_source_truth;
use crate::eyes::redact_findings;

pub const STAGE_COMMAND_TOOL_NAMES: &[&str] = &["stage_explainer", "stage_undo", "stage_redo", "stage_command_history"];

pub fn is_command_tool(name: &str) -> bool {
    STAGE_COMMAND_TOOL_NAMES.contains(&name)
}

/// Whether a call to `name` can change what a sheet shows.
pub fn mutates(name: &str) -> bool {
    matches!(name, "stage_explainer" | "stage_undo" | "stage_redo")
}

pub fn command_tools() -> Vec<Tool> {
    let sheet = json!({ "type": "string", "description": "The sheet id, as `express` returned it." });
    let only_sheet = json!({
        "type": "object", "additionalProperties": false, "required": ["sheet_id"],
        "properties": { "sheet_id": sheet }
    });
    [
        json!({
            "name": "stage_explainer",
            "description": "Animate an explanation from plain words (show, connect, highlight, morph, together, narrate, 3D shapes): layout and timing are automatic and the edit can be undone. Call with no arguments to get the one-page syntax.",
            "inputSchema": {
                "type": "object", "additionalProperties": false,
                "properties": {
                    "script": { "type": "string", "description": "The explainer lines. Replaces the explainer called `id`, or adds it." },
                    "sheet_id": { "type": "string", "description": "Sheet to write on. Omit for a new one." },
                    "id": { "type": "string", "description": "Name of the explainer on the sheet (default 'explainer')." },
                    "camera": {
                        "type": "object", "additionalProperties": false,
                        "description": "Turn its 3D view. Degrees.",
                        "properties": {
                            "yaw": { "type": "number" }, "pitch": { "type": "number" },
                            "zoom": { "type": "number" }, "perspective": { "type": "boolean" }
                        }
                    }
                }
            }
        }),
        json!({
            "name": "stage_undo",
            "description": "Take back the last change to a sheet, whether it came from `express` or `stage_explainer`.",
            "inputSchema": only_sheet.clone()
        }),
        json!({
            "name": "stage_redo",
            "description": "Do again the change that `stage_undo` took back.",
            "inputSchema": only_sheet.clone()
        }),
        json!({
            "name": "stage_command_history",
            "description": "List the changes made to a sheet, oldest first, and which are undone.",
            "inputSchema": {
                "type": "object", "additionalProperties": false, "required": ["sheet_id"],
                "properties": {
                    "sheet_id": sheet,
                    "limit": { "type": "integer", "minimum": 1, "maximum": 64 }
                }
            }
        }),
    ]
    .into_iter()
    .map(|spec| serde_json::from_value(spec).expect("static tool spec must be valid rmcp Tool"))
    .collect()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ExplainerArgs {
    #[serde(default)]
    script: Option<String>,
    #[serde(default, alias = "id_of_sheet", alias = "stage_id")]
    sheet_id: Option<String>,
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    camera: Option<stage::explainer::Camera>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SheetArgs {
    #[serde(alias = "stage_id")]
    sheet_id: String,
    #[serde(default)]
    limit: Option<usize>,
}

fn args<T: serde::de::DeserializeOwned>(name: &str, value: Value) -> Result<T, String> {
    let value = if value.is_null() { json!({}) } else { value };
    serde_json::from_value(value).map_err(|e| format!("Repair: invalid `{name}` arguments ({e})."))
}

fn bounded_id(id: &str) -> Result<(), String> {
    if id.chars().count() > MAX_STAGE_ID_CHARS {
        return Err(format!("Repair: an id holds at most {MAX_STAGE_ID_CHARS} characters."));
    }
    Ok(())
}

fn deliver(host: &mut dyn StageHost, deltas: &[StageDelta]) {
    deltas.iter().for_each(|d| host.deliver(d));
}

fn missing(id: &str) -> String {
    format!("No sheet \"{id}\". Make one with `express` or `stage_explainer`.")
}

/// What a sheet holds now, after a change or a look at its history.
fn state(session: &Session) -> Value {
    let findings: Vec<_> = session.findings().into_iter().filter(|f| f.severity != Severity::Repaired).collect();
    let forms: Vec<Value> = session.document().forms.iter().map(|f| json!({ "id": f.id, "form": f.form })).collect();
    json!({
        "ok": !findings.iter().any(|f| f.severity == Severity::Error),
        "sheet_id": session.stage_id(),
        "rev": session.rev(),
        "forms": forms,
        "can_undo": session.history().can_undo(),
        "can_redo": session.history().can_redo(),
        "audit_findings": redact_findings(session.scene(), &findings),
    })
}

fn explainer(stages: &mut Stages, host: &mut dyn StageHost, call: ExplainerArgs) -> Result<Value, String> {
    let script = call.script.filter(|s| !s.trim().is_empty());
    if script.is_none() && call.camera.is_none() {
        return Ok(json!({ "ok": true, "syntax": EXPLAINER_SPEC }));
    }
    let id = call.id.unwrap_or_else(|| "explainer".into());
    bounded_id(&id)?;
    if let Some(sheet) = &call.sheet_id {
        bounded_id(sheet)?;
    }
    if let Some(script) = &script {
        if script.len() > MAX_SOURCE_BYTES || script.lines().count() > MAX_SOURCE_LINES {
            return Err(format!("Repair: `script` holds at most {MAX_SOURCE_LINES} lines and {MAX_SOURCE_BYTES} bytes."));
        }
        let refuted = verify_stage_source_truth(script);
        if !refuted.is_empty() {
            return Err(refuted.iter().map(|f| f.message.as_str()).collect::<Vec<_>>().join("\n"));
        }
    }
    let mut commands = Vec::new();
    if let Some(script) = script {
        commands.push(StageCommand::ApplyExplainerScript { id: id.clone(), script });
    } else if call.sheet_id.as_deref().and_then(|s| stages.session(s)).is_none() {
        return Err("Repair: `camera` alone turns an explainer that is already on a sheet; pass its `sheet_id`.".into());
    }
    if let Some(camera) = call.camera {
        commands.push(StageCommand::SetCamera3D { id, camera: Some(camera) });
    }
    let batch = StageCommand::Batch(commands);
    // A refused call must not leave an empty sheet behind, or push a live one out to make room.
    if call.sheet_id.as_deref().and_then(|s| stages.session(s)).is_none() {
        Session::new("trial").execute(batch.clone()).map_err(|e| e.to_string())?;
    }
    let session = stages.open(call.sheet_id);
    let deltas = session.execute(batch).map_err(|e| e.to_string())?;
    deliver(host, &deltas);
    Ok(state(session))
}

/// Runs one of [`STAGE_COMMAND_TOOL_NAMES`] against the sheets held here.
pub fn run(stages: &mut Stages, host: &mut dyn StageHost, name: &str, arguments: Value) -> Result<Value, String> {
    if name == "stage_explainer" {
        return explainer(stages, host, args(name, arguments)?);
    }
    let call: SheetArgs = args(name, arguments)?;
    bounded_id(&call.sheet_id)?;
    let session = stages.session_mut(&call.sheet_id).ok_or_else(|| missing(&call.sheet_id))?;
    match name {
        "stage_undo" | "stage_redo" => {
            let undo = name == "stage_undo";
            let (change, deltas) = if undo { session.undo() } else { session.redo() }.map_err(|e| e.to_string())?;
            deliver(host, &deltas);
            let mut reply = state(session);
            reply[if undo { "undone" } else { "redone" }] = json!(change);
            Ok(reply)
        }
        "stage_command_history" => {
            let commands: Vec<Value> = session
                .history()
                .entries(call.limit.unwrap_or(20))
                .into_iter()
                .map(|e| json!({ "seq": e.seq, "summary": e.summary, "undone": e.undone }))
                .collect();
            let mut reply = state(session);
            reply["commands"] = json!(commands);
            Ok(reply)
        }
        other => Err(format!("unknown stage command '{other}'")),
    }
}
