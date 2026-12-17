//! Standard MCP stdio server (`didactum_mcp`) bridging MCP clients to a running Didactum
//! instance's opt-in loopback control server (`DIDACTUM_MCP=1`).
//!
//! Transport: JSON-RPC 2.0 over stdio, supporting both standard newline-delimited JSON (MCP stdio)
//! and `Content-Length` framed JSON-RPC messages. Never writes logs to stdout.

use std::io::{self, BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use didactum_desktop_lib::mcp_control::{ControlFileRecord, CONTROL_FILENAME};
use http::{Method, Request, StatusCode};
use http_body_util::{BodyExt, Full};
use hyper::body::Bytes;
use hyper_util::rt::TokioIo;
use serde_json::{json, Map, Value};
use tokio::net::TcpStream;
use tokio::time::timeout;

const PROTOCOL_VERSION: &str = "2024-11-05";
const SERVER_NAME: &str = "didactum";
const SERVER_VERSION: &str = env!("CARGO_PKG_VERSION");
const ENV_CONTROL_FILE: &str = "DIDACTUM_MCP_CONTROL_FILE";
const ENV_MCP_URL: &str = "DIDACTUM_MCP_URL";
const ENV_MCP_TOKEN: &str = "DIDACTUM_MCP_TOKEN";
const DEFAULT_HTTP_TIMEOUT: Duration = Duration::from_secs(30);
const CHAT_HTTP_TIMEOUT: Duration = Duration::from_secs(315);

#[derive(Debug, Clone, Default)]
struct CliOptions {
    url: Option<String>,
    token: Option<String>,
    control_file: Option<PathBuf>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Framing {
    Newline,
    ContentLength,
}

#[derive(Debug, Clone)]
struct ControlTarget {
    url: String,
    token: String,
}

struct HttpReply {
    status: StatusCode,
    body: Value,
}

fn parse_cli_args() -> Result<CliOptions, String> {
    let mut opts = CliOptions {
        url: env_non_empty(ENV_MCP_URL),
        token: env_non_empty(ENV_MCP_TOKEN),
        control_file: env_non_empty(ENV_CONTROL_FILE).map(PathBuf::from),
    };

    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--help" | "-h" => {
                eprintln!(
                    "didactum_mcp {SERVER_VERSION}\n\
                     Standard MCP stdio server for controlling a local Didactum instance.\n\n\
                     USAGE:\n\
                       didactum_mcp [--control-file <path>] [--url <http://127.0.0.1:PORT> --token <hex>]\n\n\
                     ENV:\n\
                       DIDACTUM_MCP_CONTROL_FILE  Explicit path to mcp-control.json\n\
                       DIDACTUM_DATA_DIR          Data dir containing mcp-control.json\n\
                       DIDACTUM_MCP_URL           Explicit loopback control server URL\n\
                       DIDACTUM_MCP_TOKEN         Explicit Bearer token"
                );
                std::process::exit(0);
            }
            "--version" | "-V" => {
                println!("didactum_mcp {SERVER_VERSION}");
                let _ = std::io::stdout().flush();
                std::process::exit(0);
            }
            "--url" => {
                let val = args
                    .next()
                    .ok_or_else(|| "missing value for --url".to_string())?;
                opts.url = Some(val);
            }
            "--token" => {
                let val = args
                    .next()
                    .ok_or_else(|| "missing value for --token".to_string())?;
                opts.token = Some(val);
            }
            "--control-file" => {
                let val = args
                    .next()
                    .ok_or_else(|| "missing value for --control-file".to_string())?;
                opts.control_file = Some(PathBuf::from(val));
            }
            other => {
                return Err(format!("unknown argument '{other}' (try --help)"));
            }
        }
    }

    Ok(opts)
}

fn env_non_empty(key: &str) -> Option<String> {
    std::env::var(key)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn default_control_file_path() -> PathBuf {
    let data_dir = std::env::var_os("DIDACTUM_DATA_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            dirs::data_dir()
                .unwrap_or_else(|| PathBuf::from("."))
                .join("didactum")
        });
    data_dir.join(CONTROL_FILENAME)
}

fn is_pid_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    #[cfg(unix)]
    {
        Command::new("/bin/kill")
            .args(["-0", &pid.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        true
    }
}

fn resolve_target(opts: &CliOptions) -> Result<ControlTarget, String> {
    if let (Some(url), Some(token)) = (&opts.url, &opts.token) {
        validate_loopback_url(url)?;
        return Ok(ControlTarget {
            url: url.trim_end_matches('/').to_string(),
            token: token.clone(),
        });
    }
    if opts.url.is_some() || opts.token.is_some() {
        return Err("both --url and --token must be supplied together".to_string());
    }

    let path = opts
        .control_file
        .clone()
        .unwrap_or_else(default_control_file_path);

    let raw = std::fs::read(&path).map_err(|e| {
        format!(
            "could not read Didactum MCP control file at {} ({e}). Launch Didactum with DIDACTUM_MCP=1.",
            path.display()
        )
    })?;
    let record: ControlFileRecord = serde_json::from_slice(&raw).map_err(|e| {
        format!(
            "invalid JSON in Didactum MCP control file {}: {e}",
            path.display()
        )
    })?;

    if !is_pid_alive(record.pid) {
        return Err(format!(
            "Didactum MCP control file {} refers to dead PID {}. Restart Didactum with DIDACTUM_MCP=1.",
            path.display(),
            record.pid
        ));
    }

    validate_loopback_url(&record.url)?;
    Ok(ControlTarget {
        url: record.url.trim_end_matches('/').to_string(),
        token: record.token,
    })
}

fn validate_loopback_url(url: &str) -> Result<(String, u16), String> {
    let rest = url
        .strip_prefix("http://")
        .ok_or_else(|| format!("control URL must use http:// loopback, got '{url}'"))?;
    let authority = rest.split('/').next().unwrap_or("");
    let (host, port_str) = authority
        .rsplit_once(':')
        .ok_or_else(|| format!("control URL missing port: '{url}'"))?;
    if host != "127.0.0.1" && host != "localhost" {
        return Err(format!(
            "refusing non-loopback control host '{host}' (must be 127.0.0.1)"
        ));
    }
    let port: u16 = port_str
        .parse()
        .map_err(|_| format!("invalid port in control URL '{url}'"))?;
    Ok((host.to_string(), port))
}

async fn control_request(
    target: &ControlTarget,
    method: Method,
    path_and_query: &str,
    body: Option<Value>,
    req_timeout: Duration,
) -> Result<HttpReply, String> {
    let (host, port) = validate_loopback_url(&target.url)?;
    let connect_addr = format!("127.0.0.1:{port}");

    let fut = async move {
        let stream = TcpStream::connect(&connect_addr)
            .await
            .map_err(|e| format!("failed to connect to Didactum control server at {connect_addr}: {e}"))?;
        let _ = stream.set_nodelay(true);

        let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
            .await
            .map_err(|e| format!("HTTP handshake failed: {e}"))?;
        tokio::spawn(async move {
            let _ = conn.await;
        });

        let payload_bytes = match body {
            Some(v) => serde_json::to_vec(&v)
                .map_err(|e| format!("failed to serialize request body: {e}"))?,
            None => Vec::new(),
        };

        let mut builder = Request::builder()
            .method(method)
            .uri(path_and_query)
            .header("Host", format!("{host}:{port}"))
            .header("Authorization", format!("Bearer {}", target.token))
            .header("Connection", "close");
        if !payload_bytes.is_empty() {
            builder = builder.header("Content-Type", "application/json");
        }
        let req = builder
            .body(Full::new(Bytes::from(payload_bytes)))
            .map_err(|e| format!("failed to build HTTP request: {e}"))?;

        let resp = sender
            .send_request(req)
            .await
            .map_err(|e| format!("HTTP request failed: {e}"))?;
        let status = resp.status();
        let collected = resp
            .into_body()
            .collect()
            .await
            .map_err(|e| format!("failed to read HTTP response body: {e}"))?
            .to_bytes();

        let parsed = if collected.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice::<Value>(&collected).unwrap_or_else(|_| {
                Value::String(String::from_utf8_lossy(&collected).into_owned())
            })
        };

        Ok(HttpReply {
            status,
            body: parsed,
        })
    };

    timeout(req_timeout, fut)
        .await
        .map_err(|_| format!("request to {path_and_query} timed out after {}s", req_timeout.as_secs()))?
}

async fn call_cmd(target: &ControlTarget, name: &str, args: Value) -> Result<HttpReply, String> {
    control_request(
        target,
        Method::POST,
        &format!("/mcp/cmd/{name}"),
        Some(args),
        DEFAULT_HTTP_TIMEOUT,
    )
    .await
}

fn require_ok(reply: HttpReply) -> Result<Value, String> {
    if reply.status.is_success() {
        return Ok(reply.body);
    }
    let msg = reply
        .body
        .get("message")
        .and_then(Value::as_str)
        .map(str::to_string)
        .unwrap_or_else(|| reply.body.to_string());
    Err(format!("HTTP {}: {msg}", reply.status.as_u16()))
}

/* ---------------- MCP tool definitions ---------------- */

fn tool_definitions() -> Value {
    let mut tools = tool_definitions_live();
    if let Some(list) = tools.as_array_mut() {
        list.extend(study_tool_definitions());
    }
    tools
}

fn tool_definitions_live() -> Value {
    json!([
        {
            "name": "didactum_state",
            "description": "Read live Didactum app state: version, active profile, locale, kiosk status, offline mode, telemetry consent, update status, active engine/model/effort, conversation & explainer counts, and desktop window bounds.",
            "inputSchema": {
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }
        },
        {
            "name": "didactum_engines",
            "description": "Inspect detected local and CLI inference engines (omlx, agy, and claude when present), discovered models, and the active selection.",
            "inputSchema": {
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }
        },
        {
            "name": "didactum_select_engine",
            "description": "Select the active tutor inference provider ('omlx', 'agy', or 'claude'), model, and reasoning effort.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "provider": { "type": "string", "enum": ["omlx", "agy", "claude"] },
                    "model": { "type": "string" },
                    "effort": { "type": "string", "enum": ["low", "medium", "high", "xhigh", "max"] }
                },
                "required": ["provider"],
                "additionalProperties": false
            }
        },
        {
            "name": "didactum_chat_send",
            "description": "Send a real tutor chat turn and wait for completion, returning { ok, conversationId, text, error, explainerIds, elapsedMs }.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "message": { "type": "string" },
                    "conversationId": { "type": "string" },
                    "attachmentIds": { "type": "array", "items": { "type": "string" } },
                    "activeExplainerId": { "type": "string" },
                    "timeoutSecs": { "type": "integer", "minimum": 1, "maximum": 300 }
                },
                "required": ["message"],
                "additionalProperties": false
            }
        },
        {
            "name": "didactum_settings",
            "description": "Read current app settings (when called with no arguments) or update offlineMode, telemetryEnabled, theme, skin, updateSource, thinkingEnabled, kioskAllowAirdrop, or onboardingCompleted.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "offlineMode": { "type": "boolean" },
                    "telemetryEnabled": { "type": "boolean" },
                    "theme": { "type": "string", "enum": ["light", "dark", "system"] },
                    "skin": { "type": "string", "enum": ["classic", "modern", "minimalist"] },
                    "updateSource": { "type": ["string", "null"] },
                    "thinkingEnabled": { "type": "boolean" },
                    "kioskAllowAirdrop": { "type": "boolean" },
                    "onboardingCompleted": { "type": "boolean" }
                },
                "additionalProperties": false
            }
        },
        {
            "name": "didactum_profiles",
            "description": "Manage learner profiles: list, create, switch, rename, or delete.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["list", "create", "switch", "rename", "delete"] },
                    "id": { "type": "string" },
                    "name": { "type": "string" },
                    "color": { "type": "string" },
                    "switchTo": { "type": "boolean" }
                },
                "additionalProperties": false
            }
        },
        {
            "name": "didactum_kiosk",
            "description": "Inspect kiosk status or (only when DIDACTUM_MCP_ALLOW_KIOSK=1) test set_password, set_auto_enter, enable, or disable.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["status", "set_password", "set_auto_enter", "enable", "disable"] },
                    "password": { "type": "string" },
                    "currentPassword": { "type": "string" },
                    "newPassword": { "type": "string" },
                    "secret": { "type": "string" },
                    "autoEnter": { "type": "boolean" }
                },
                "additionalProperties": false
            }
        },
        {
            "name": "didactum_airdrop_drop",
            "description": "Simulate dropping a study file into the Didactum AirDrop inbox and optionally ingesting it via ingest_airdrop_file.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "conversationId": { "type": "string" },
                    "ingest": { "type": "boolean" }
                },
                "required": ["path"],
                "additionalProperties": false
            }
        },
        {
            "name": "didactum_update_check",
            "description": "Run app_update_check (or inspect current app_update_status when statusOnly=true) and return the update status.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "statusOnly": { "type": "boolean" }
                },
                "additionalProperties": false
            }
        },
        {
            "name": "didactum_telemetry_peek",
            "description": "Peek queued anonymous telemetry events and scrubbed diagnostic reports from machine.db without clearing them.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "limit": { "type": "integer", "minimum": 1, "maximum": 500 }
                },
                "additionalProperties": false
            }
        },
        {
            "name": "didactum_ui_inspect",
            "description": "Inspect live desktop WebView DOM, viewport bounds, and overflow/clipping, or evaluate a JS expression/script (returns 501 in headless mode).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "expression": { "type": "string" },
                    "script": { "type": "string" },
                    "timeoutMs": { "type": "integer", "minimum": 250, "maximum": 30000 }
                },
                "additionalProperties": false
            }
        },
        {
            "name": "didactum_command",
            "description": "Escape hatch to invoke any Didactum backend command by name with JSON arguments.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "name": { "type": "string" },
                    "args": { "type": "object" }
                },
                "required": ["name"],
                "additionalProperties": false
            }
        }
    ])
}

fn detect_claude_cli_on_path() -> Value {
    let candidates = [
        std::env::var_os("DIDACTUM_CLAUDE_BIN").map(PathBuf::from),
        find_in_path("claude"),
        Some(PathBuf::from("/opt/homebrew/bin/claude")),
        Some(PathBuf::from("/usr/local/bin/claude")),
    ];
    for candidate in candidates.into_iter().flatten() {
        if candidate.is_file() {
            return json!({
                "installed": true,
                "binaryPath": candidate.display().to_string(),
                "backendIntegrated": false,
            });
        }
    }
    json!({
        "installed": false,
        "binaryPath": Value::Null,
        "backendIntegrated": false,
    })
}

fn find_in_path(bin: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(bin);
        if is_executable_file(&candidate) {
            return Some(candidate);
        }
    }
    None
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/* ---------------- Offline study memory (read-only SQLite) ---------------- */

/// What every external agent is told at `initialize`: Didactum teaches, it does not hand over answers.
const TUTOR_INSTRUCTIONS: &str = "\
Didactum is a learner's private study memory. Use it to teach, never to hand over answers.\n\
- Diagnose before explaining: ask what the learner thinks, then probe the gap with one question at a time.\n\
- Never give the answer to a flashcard, quiz question or open misconception. Give a hint, a smaller step, or a counter-example, and let the learner conclude.\n\
- Reveal a solution only after the learner has made a real attempt, and then explain why it works.\n\
- Start from what the learner already covered: call get_study_stats, list_due_flashcards, list_open_misconceptions and get_syllabus_coverage to choose the next question.\n\
- Flashcard backs and misconception corrections are withheld on purpose. Do not ask for or reconstruct them.\n\
- Keep every reply short and end with a question the learner can answer.";

const STUDY_TOOLS: &[&str] = &[
    "search_library",
    "get_explainer",
    "list_due_flashcards",
    "list_open_misconceptions",
    "get_syllabus_coverage",
    "get_study_stats",
    "list_conversations",
];

fn study_tool_definitions() -> Vec<Value> {
    let none = json!({ "type": "object", "properties": {}, "additionalProperties": false });
    let limit = json!({ "type": "integer", "minimum": 1, "maximum": 500 });
    vec![
        json!({
            "name": "search_library",
            "description": "Search the learner's lessons, flashcards, tutor messages and attachments. Works offline, even when Didactum is closed.",
            "inputSchema": { "type": "object", "properties": {
                "query": { "type": "string" },
                "scope": { "type": "string", "enum": ["all", "explainers", "flashcards", "messages", "attachments"] },
                "subject": { "type": "string" }, "topic": { "type": "string" },
                "dueOnly": { "type": "boolean" }, "limit": limit
            }, "required": ["query"], "additionalProperties": false }
        }),
        json!({
            "name": "get_explainer",
            "description": "One lesson by id or slug: summary, mastery, prerequisite links, card fronts and recent quiz scores. Card answers are withheld.",
            "inputSchema": { "type": "object", "properties": { "id": { "type": "string" } },
                "required": ["id"], "additionalProperties": false }
        }),
        json!({
            "name": "list_due_flashcards",
            "description": "Flashcards due for review, fronts and hints only. Quiz the learner; never reveal the back.",
            "inputSchema": { "type": "object", "properties": { "explainerId": { "type": "string" }, "limit": limit },
                "additionalProperties": false }
        }),
        json!({
            "name": "list_open_misconceptions",
            "description": "Unresolved misconceptions, most repeated first: the concept and the learner's wrong belief. Diagnose it with questions; the correction is withheld.",
            "inputSchema": { "type": "object", "properties": { "explainerId": { "type": "string" } },
                "additionalProperties": false }
        }),
        json!({
            "name": "get_syllabus_coverage",
            "description": "Coverage of the active syllabus: lessons, mastery and due cards per subject and unit, and which units are still uncovered.",
            "inputSchema": none.clone()
        }),
        json!({
            "name": "get_study_stats",
            "description": "Totals: lessons, subjects, flashcards, due cards, average mastery and quizzes taken.",
            "inputSchema": none
        }),
        json!({
            "name": "list_conversations",
            "description": "Past tutor conversations, most recent first.",
            "inputSchema": { "type": "object", "properties": { "limit": limit }, "additionalProperties": false }
        }),
    ]
}

fn study_data_dir(opts: &CliOptions) -> PathBuf {
    opts.control_file
        .as_ref()
        .and_then(|p| p.parent())
        .filter(|p| !p.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .or_else(|| default_control_file_path().parent().map(Path::to_path_buf))
        .unwrap_or_else(|| PathBuf::from("."))
}

fn open_study_db(opts: &CliOptions) -> Result<db::DidactumDb, String> {
    let dir = study_data_dir(opts);
    let path = didactum_desktop_lib::profiles::active_profile_db_path(&dir).ok_or_else(|| {
        format!(
            "no Didactum study library found in {}. Open Didactum once to create it.",
            dir.display()
        )
    })?;
    db::DidactumDb::open_read_only(&path).map_err(|e| format!("could not open the study library: {e}"))
}

fn to_json<T: serde::Serialize>(v: &T) -> Result<Value, String> {
    serde_json::to_value(v).map_err(|e| e.to_string())
}

/// Removes fields that would hand the learner the answer.
fn strip_spoilers(v: &mut Value) {
    match v {
        Value::Object(m) => {
            m.remove("back");
            m.remove("correction");
            for child in m.values_mut() {
                strip_spoilers(child);
            }
        }
        Value::Array(a) => a.iter_mut().for_each(strip_spoilers),
        _ => {}
    }
}

fn arg_str<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args.get(key).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty())
}

fn arg_limit(args: &Value) -> Option<usize> {
    args.get("limit").and_then(Value::as_u64).map(|n| n as usize)
}

fn run_study_tool(opts: &CliOptions, name: &str, args: &Value) -> Result<Value, String> {
    let db = open_study_db(opts)?;
    let e = |err: db::DbError| err.to_string();
    let mut out = match name {
        "search_library" => {
            let q = arg_str(args, "query").ok_or("search_library requires a non-empty 'query'")?;
            let scope = match arg_str(args, "scope") {
                Some(s) => Some(
                    serde_json::from_value::<protocol::SearchScope>(json!(s))
                        .map_err(|_| format!("invalid scope '{s}'"))?,
                ),
                None => None,
            };
            let query = protocol::SearchQuery {
                q: q.to_string(),
                scope,
                subject: arg_str(args, "subject").map(str::to_string),
                topic: arg_str(args, "topic").map(str::to_string),
                due_only: args.get("dueOnly").and_then(Value::as_bool).unwrap_or(false),
                limit: arg_limit(args),
                ..protocol::SearchQuery::default()
            };
            let mut hits = to_json(&db.search(&query).map_err(e)?)?;
            if let Some(list) = hits.as_array_mut() {
                for hit in list {
                    if hit.get("hitType").and_then(Value::as_str) == Some("flashcard") {
                        if let Some(m) = hit.as_object_mut() {
                            m.remove("snippet");
                        }
                    }
                }
            }
            hits
        }
        "get_explainer" => {
            let id = arg_str(args, "id").ok_or("get_explainer requires 'id'")?;
            let mut d = to_json(&db.get_explainer(id).map_err(e)?)?;
            if let Some(m) = d.as_object_mut() {
                m.remove("state");
                m.remove("store");
            }
            d
        }
        "list_due_flashcards" => to_json(
            &db.list_due_flashcards(arg_str(args, "explainerId"), arg_limit(args)).map_err(e)?,
        )?,
        "list_open_misconceptions" => {
            to_json(&db.list_open_misconceptions(arg_str(args, "explainerId")).map_err(e)?)?
        }
        "get_syllabus_coverage" => match db.syllabus_coverage().map_err(e)? {
            Some(c) => to_json(&c)?,
            None => json!({ "syllabus": null }),
        },
        "get_study_stats" => to_json(&db.get_study_stats().map_err(e)?)?,
        "list_conversations" => to_json(&db.list_conversations(arg_limit(args)).map_err(e)?)?,
        _ => return Err(format!("unknown tool '{name}'")),
    };
    strip_spoilers(&mut out);
    Ok(out)
}

const STATIC_RESOURCES: &[(&str, &str, &str, &str)] = &[
    ("didactum://study/stats", "Study stats", "Lessons, cards, mastery and quizzes taken", "get_study_stats"),
    ("didactum://study/due-flashcards", "Due flashcards", "Cards due for review, fronts only", "list_due_flashcards"),
    ("didactum://study/misconceptions", "Open misconceptions", "Unresolved wrong beliefs to diagnose", "list_open_misconceptions"),
    ("didactum://study/syllabus-coverage", "Syllabus coverage", "Covered and uncovered syllabus units", "get_syllabus_coverage"),
    ("didactum://study/conversations", "Tutor conversations", "Past tutor conversations", "list_conversations"),
];

fn resources_list(opts: &CliOptions) -> Value {
    let mut items: Vec<Value> = STATIC_RESOURCES
        .iter()
        .map(|(uri, name, description, _)| {
            json!({ "uri": uri, "name": name, "description": description, "mimeType": "application/json" })
        })
        .collect();
    if let Ok(db) = open_study_db(opts) {
        let filter = protocol::SearchQuery { limit: Some(200), ..protocol::SearchQuery::default() };
        if let Ok(list) = db.list_explainers(&filter) {
            items.extend(list.iter().map(|x| {
                json!({
                    "uri": format!("didactum://explainer/{}", x.id),
                    "name": x.title,
                    "description": x.summary,
                    "mimeType": "application/json"
                })
            }));
        }
    }
    json!({ "resources": items })
}

fn resource_read(opts: &CliOptions, uri: &str) -> Result<Value, String> {
    let value = if let Some(id) = uri.strip_prefix("didactum://explainer/") {
        run_study_tool(opts, "get_explainer", &json!({ "id": id }))?
    } else {
        let tool = STATIC_RESOURCES
            .iter()
            .find(|(u, ..)| *u == uri)
            .map(|(.., t)| *t)
            .ok_or_else(|| format!("unknown resource '{uri}'"))?;
        run_study_tool(opts, tool, &json!({}))?
    };
    let text = serde_json::to_string_pretty(&value).unwrap_or_else(|_| value.to_string());
    Ok(json!({ "contents": [{ "uri": uri, "mimeType": "application/json", "text": text }] }))
}

fn prompts_list() -> Value {
    json!({ "prompts": [
        { "name": "socratic_tutor", "description": "Teach from the learner's own study history without giving answers away." },
        { "name": "diagnose_misconception", "description": "Probe one open misconception with questions.",
          "arguments": [{ "name": "concept", "description": "Concept to probe; defaults to the most repeated misconception.", "required": false }] },
        { "name": "quiz_me", "description": "Quiz the learner on cards that are due, one question at a time." }
    ] })
}

fn prompt_get(name: &str, args: &Value) -> Result<Value, String> {
    let body = match name {
        "socratic_tutor" => format!(
            "{TUTOR_INSTRUCTIONS}\n\nLook at my study history, pick the single most useful thing to work on, and open with one question."
        ),
        "diagnose_misconception" => {
            let target = arg_str(args, "concept")
                .map(|c| format!("the concept \"{c}\""))
                .unwrap_or_else(|| "my most repeated open misconception".to_string());
            format!(
                "{TUTOR_INSTRUCTIONS}\n\nUse list_open_misconceptions and work on {target}. Ask me one question that exposes what I believe, then follow my answer. Do not state the correct idea until I have reached it."
            )
        }
        "quiz_me" => format!(
            "{TUTOR_INSTRUCTIONS}\n\nUse list_due_flashcards. Ask me the front of one card at a time, wait for my answer, and give a hint if I miss. Tell me if I was right only after I answer."
        ),
        other => return Err(format!("unknown prompt '{other}'")),
    };
    Ok(json!({ "messages": [{ "role": "user", "content": { "type": "text", "text": body } }] }))
}

async fn execute_tool(
    opts: &CliOptions,
    name: &str,
    args: Value,
) -> Result<Result<Value, String>, (i64, String)> {
    if STUDY_TOOLS.contains(&name) {
        return Ok(run_study_tool(opts, name, &args));
    }
    let known = matches!(
        name,
        "didactum_state"
            | "didactum_engines"
            | "didactum_select_engine"
            | "didactum_chat_send"
            | "didactum_settings"
            | "didactum_profiles"
            | "didactum_kiosk"
            | "didactum_airdrop_drop"
            | "didactum_update_check"
            | "didactum_telemetry_peek"
            | "didactum_ui_inspect"
            | "didactum_command"
    );
    if !known {
        return Err((-32602, format!("unknown tool '{name}'")));
    }

    let target = match resolve_target(opts) {
        Ok(t) => t,
        Err(e) => return Ok(Err(e)),
    };

    let args = if args.is_null() { json!({}) } else { args };
    let res: Result<Value, String> = match name {
        "didactum_state" => {
            match control_request(&target, Method::GET, "/mcp/state", None, DEFAULT_HTTP_TIMEOUT)
                .await
            {
                Ok(reply) => require_ok(reply),
                Err(e) => Err(e),
            }
        }
        "didactum_engines" => handle_engines(&target).await,
        "didactum_select_engine" => handle_select_engine(&target, &args).await,
        "didactum_chat_send" => {
            match control_request(
                &target,
                Method::POST,
                "/mcp/chat_turn",
                Some(args),
                CHAT_HTTP_TIMEOUT,
            )
            .await
            {
                Ok(reply) => require_ok(reply),
                Err(e) => Err(e),
            }
        }
        "didactum_settings" => handle_settings(&target, &args).await,
        "didactum_profiles" => handle_profiles(&target, &args).await,
        "didactum_kiosk" => handle_kiosk(&target, &args).await,
        "didactum_airdrop_drop" => {
            match control_request(
                &target,
                Method::POST,
                "/mcp/airdrop_drop",
                Some(args),
                DEFAULT_HTTP_TIMEOUT,
            )
            .await
            {
                Ok(reply) => require_ok(reply),
                Err(e) => Err(e),
            }
        }
        "didactum_update_check" => {
            let status_only = args
                .get("statusOnly")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let cmd = if status_only {
                "app_update_status"
            } else {
                "app_update_check"
            };
            match call_cmd(&target, cmd, json!({})).await {
                Ok(reply) => require_ok(reply),
                Err(e) => Err(e),
            }
        }
        "didactum_telemetry_peek" => {
            let limit = args
                .get("limit")
                .and_then(Value::as_u64)
                .unwrap_or(100)
                .clamp(1, 500);
            match control_request(
                &target,
                Method::GET,
                &format!("/mcp/telemetry?limit={limit}"),
                None,
                DEFAULT_HTTP_TIMEOUT,
            )
            .await
            {
                Ok(reply) => require_ok(reply),
                Err(e) => Err(e),
            }
        }
        "didactum_ui_inspect" => {
            match control_request(
                &target,
                Method::POST,
                "/mcp/ui_eval",
                Some(args),
                DEFAULT_HTTP_TIMEOUT,
            )
            .await
            {
                Ok(reply) => require_ok(reply),
                Err(e) => Err(e),
            }
        }
        "didactum_command" => {
            let Some(cmd_name) = args
                .get("name")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                return Ok(Err("didactum_command requires a non-empty 'name'".to_string()));
            };
            let cmd_args = args.get("args").cloned().unwrap_or_else(|| json!({}));
            match call_cmd(&target, cmd_name, cmd_args).await {
                Ok(reply) => require_ok(reply),
                Err(e) => Err(e),
            }
        }
        _ => unreachable!(),
    };

    Ok(res)
}

async fn handle_engines(target: &ControlTarget) -> Result<Value, String> {
    let settings = require_ok(call_cmd(target, "get_settings", json!({})).await?)?;
    let omlx_status = require_ok(call_cmd(target, "omlx_status", json!({})).await?)?;
    let omlx_models = require_ok(call_cmd(target, "omlx_models", json!({})).await?)?;
    let agy_status = require_ok(call_cmd(target, "agy_status", json!({})).await?)?;

    let claude_status = match call_cmd(target, "claude_status", json!({})).await {
        Ok(reply) if reply.status.is_success() => reply.body,
        _ => detect_claude_cli_on_path(),
    };

    Ok(json!({
        "active": {
            "provider": settings.get("engineProvider").cloned().unwrap_or(Value::Null),
            "omlxModel": settings.get("activeModel").cloned().unwrap_or(Value::Null),
            "agyModel": settings.get("agyModel").cloned().unwrap_or(Value::Null),
            "agyEffort": settings.get("agyEffort").cloned().unwrap_or(Value::Null),
            "claudeModel": settings.get("claudeModel").cloned().unwrap_or(Value::Null),
            "claudeEffort": settings.get("claudeEffort").cloned().unwrap_or(Value::Null),
            "offlineMode": settings.get("offlineMode").cloned().unwrap_or(Value::Null),
        },
        "omlx": {
            "status": omlx_status,
            "models": omlx_models,
        },
        "agy": agy_status,
        "claude": claude_status,
    }))
}

async fn handle_select_engine(target: &ControlTarget, args: &Value) -> Result<Value, String> {
    let provider = args
        .get("provider")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "missing required string field 'provider'".to_string())?;
    let model = args
        .get("model")
        .or_else(|| {
            if provider == "claude" {
                args.get("claudeModel")
            } else {
                args.get("agyModel")
            }
        })
        .or_else(|| args.get("modelId"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let effort = args
        .get("effort")
        .or_else(|| {
            if provider == "claude" {
                args.get("claudeEffort")
            } else {
                args.get("agyEffort")
            }
        })
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let mut sel_args = Map::new();
    sel_args.insert("provider".to_string(), json!(provider));
    if provider == "claude" {
        if let Some(m) = model {
            sel_args.insert("claudeModel".to_string(), json!(m));
        }
        if let Some(e) = effort {
            sel_args.insert("claudeEffort".to_string(), json!(e));
        }
    } else if provider == "agy" {
        if let Some(m) = model {
            sel_args.insert("agyModel".to_string(), json!(m));
        }
        if let Some(e) = effort {
            sel_args.insert("agyEffort".to_string(), json!(e));
        }
    }

    let selection =
        require_ok(call_cmd(target, "set_inference_selection", Value::Object(sel_args)).await?)?;

    if provider == "omlx" {
        if let Some(m) = model {
            let omlx_reply =
                require_ok(call_cmd(target, "omlx_set_active_model", json!({ "modelId": m })).await?)?;
            return Ok(json!({
                "selection": selection,
                "omlx": omlx_reply,
            }));
        }
    }

    Ok(selection)
}

async fn handle_settings(target: &ControlTarget, args: &Value) -> Result<Value, String> {
    let Some(obj) = args.as_object() else {
        return Err("didactum_settings expects a JSON object".to_string());
    };
    if obj.is_empty() {
        return require_ok(call_cmd(target, "get_settings", json!({})).await?);
    }

    let mut update = Map::new();
    for (k, v) in obj {
        if k == "updateSource" {
            update.insert("updateUrl".to_string(), v.clone());
        } else {
            update.insert(k.clone(), v.clone());
        }
    }
    require_ok(call_cmd(target, "update_settings", Value::Object(update)).await?)
}

async fn handle_profiles(target: &ControlTarget, args: &Value) -> Result<Value, String> {
    let action = args
        .get("action")
        .and_then(Value::as_str)
        .unwrap_or("list")
        .trim();
    let (cmd, payload) = match action {
        "list" => ("profiles_list", json!({})),
        "create" => (
            "profiles_create",
            json!({
                "name": args.get("name").cloned().unwrap_or(Value::Null),
                "color": args.get("color").cloned().unwrap_or(Value::Null),
                "switchTo": args.get("switchTo").cloned().unwrap_or(json!(false)),
            }),
        ),
        "switch" => (
            "profiles_switch",
            json!({ "id": args.get("id").cloned().unwrap_or(Value::Null) }),
        ),
        "rename" => (
            "profiles_rename",
            json!({
                "id": args.get("id").cloned().unwrap_or(Value::Null),
                "name": args.get("name").cloned().unwrap_or(Value::Null),
                "color": args.get("color").cloned().unwrap_or(Value::Null),
            }),
        ),
        "delete" => (
            "profiles_delete",
            json!({ "id": args.get("id").cloned().unwrap_or(Value::Null) }),
        ),
        other => {
            return Err(format!(
                "invalid profiles action '{other}' (expected list|create|switch|rename|delete)"
            ));
        }
    };
    require_ok(call_cmd(target, cmd, payload).await?)
}

async fn handle_kiosk(target: &ControlTarget, args: &Value) -> Result<Value, String> {
    let action = args
        .get("action")
        .and_then(Value::as_str)
        .unwrap_or("status")
        .trim();
    let (cmd, payload) = match action {
        "status" => ("kiosk_status", json!({})),
        "set_password" => (
            "kiosk_set_password",
            json!({
                "currentPassword": args.get("currentPassword").cloned().unwrap_or(Value::Null),
                "newPassword": args.get("newPassword").or_else(|| args.get("password")).cloned().unwrap_or(Value::Null),
            }),
        ),
        "set_auto_enter" => (
            "kiosk_set_auto_enter",
            json!({
                "autoEnter": args.get("autoEnter").cloned().unwrap_or(Value::Null),
                "password": args.get("password").cloned().unwrap_or(Value::Null),
            }),
        ),
        "enable" => (
            "kiosk_enable",
            json!({
                "password": args.get("password").cloned().unwrap_or(Value::Null),
                "autoEnter": args.get("autoEnter").cloned().unwrap_or(Value::Null),
            }),
        ),
        "disable" => (
            "kiosk_disable",
            json!({
                "secret": args.get("secret").cloned().unwrap_or(Value::Null),
                "password": args.get("password").cloned().unwrap_or(Value::Null),
            }),
        ),
        other => {
            return Err(format!(
                "invalid kiosk action '{other}' (expected status|set_password|set_auto_enter|enable|disable)"
            ));
        }
    };
    require_ok(call_cmd(target, cmd, payload).await?)
}

/* ---------------- JSON-RPC 2.0 stdio transport ---------------- */

fn read_next_message<R: BufRead>(reader: &mut R) -> io::Result<Option<(Framing, String)>> {
    let mut line = String::new();
    loop {
        line.clear();
        let n = reader.read_line(&mut line)?;
        if n == 0 {
            return Ok(None);
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(len_str) = strip_header_prefix(trimmed, "content-length:") {
            let content_length: usize = len_str.trim().parse().map_err(|_| {
                io::Error::new(io::ErrorKind::InvalidData, "invalid Content-Length")
            })?;
            // Consume remaining headers up to the blank separator line.
            loop {
                line.clear();
                let hn = reader.read_line(&mut line)?;
                if hn == 0 || line.trim().is_empty() {
                    break;
                }
            }
            let mut body = vec![0u8; content_length];
            reader.read_exact(&mut body)?;
            let text = String::from_utf8(body)
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "non-UTF-8 MCP body"))?;
            return Ok(Some((Framing::ContentLength, text)));
        }
        return Ok(Some((Framing::Newline, trimmed.to_string())));
    }
}

fn strip_header_prefix<'a>(line: &'a str, prefix_lower: &str) -> Option<&'a str> {
    if line.len() >= prefix_lower.len()
        && line[..prefix_lower.len()].eq_ignore_ascii_case(prefix_lower)
    {
        Some(&line[prefix_lower.len()..])
    } else {
        None
    }
}

fn write_message<W: Write>(writer: &mut W, framing: Framing, payload: &Value) -> io::Result<()> {
    let json_text = serde_json::to_string(payload).unwrap_or_else(|_| "{}".to_string());
    match framing {
        Framing::Newline => {
            writer.write_all(json_text.as_bytes())?;
            writer.write_all(b"\n")?;
        }
        Framing::ContentLength => {
            let header = format!("Content-Length: {}\r\n\r\n", json_text.len());
            writer.write_all(header.as_bytes())?;
            writer.write_all(json_text.as_bytes())?;
        }
    }
    writer.flush()
}

fn jsonrpc_ok(id: Value, result: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": result,
    })
}

fn jsonrpc_err(id: Value, code: i64, message: impl Into<String>) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": code,
            "message": message.into(),
        },
    })
}

async fn handle_rpc(opts: &CliOptions, msg: Value) -> Option<Value> {
    let id = msg.get("id").cloned();
    let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
    let params = msg.get("params").cloned().unwrap_or_else(|| json!({}));

    // Notifications (no id) never receive a JSON-RPC response.
    let id = id?;

    let response = match method {
        "initialize" => jsonrpc_ok(
            id,
            json!({
                "protocolVersion": PROTOCOL_VERSION,
                "capabilities": {
                    "tools": {},
                    "resources": {},
                    "prompts": {}
                },
                "serverInfo": {
                    "name": SERVER_NAME,
                    "version": SERVER_VERSION
                },
                "instructions": TUTOR_INSTRUCTIONS
            }),
        ),
        "ping" => jsonrpc_ok(id, json!({})),
        "tools/list" => jsonrpc_ok(id, json!({ "tools": tool_definitions() })),
        "resources/list" => jsonrpc_ok(id, resources_list(opts)),
        "resources/read" => match resource_read(opts, params.get("uri").and_then(Value::as_str).unwrap_or("")) {
            Ok(v) => jsonrpc_ok(id, v),
            Err(m) => jsonrpc_err(id, -32602, m),
        },
        "prompts/list" => jsonrpc_ok(id, prompts_list()),
        "prompts/get" => match prompt_get(
            params.get("name").and_then(Value::as_str).unwrap_or(""),
            params.get("arguments").unwrap_or(&Value::Null),
        ) {
            Ok(v) => jsonrpc_ok(id, v),
            Err(m) => jsonrpc_err(id, -32602, m),
        },
        "tools/call" => {
            let Some(name) = params.get("name").and_then(Value::as_str) else {
                return Some(jsonrpc_err(id, -32602, "tools/call missing 'name'"));
            };
            let arguments = params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            match execute_tool(opts, name, arguments).await {
                Ok(Ok(value)) => {
                    let text = serde_json::to_string_pretty(&value)
                        .unwrap_or_else(|_| value.to_string());
                    jsonrpc_ok(
                        id,
                        json!({
                            "content": [{ "type": "text", "text": text }],
                            "isError": false,
                        }),
                    )
                }
                Ok(Err(err_msg)) => jsonrpc_ok(
                    id,
                    json!({
                        "content": [{ "type": "text", "text": err_msg }],
                        "isError": true,
                    }),
                ),
                Err((code, err_msg)) => jsonrpc_err(id, code, err_msg),
            }
        }
        other => jsonrpc_err(id, -32601, format!("method not found: {other}")),
    };

    Some(response)
}

fn main() {
    let opts = match parse_cli_args() {
        Ok(o) => o,
        Err(err) => {
            eprintln!("didactum_mcp: {err}");
            std::process::exit(2);
        }
    };

    let rt = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(err) => {
            eprintln!("didactum_mcp: failed to build async runtime: {err}");
            std::process::exit(1);
        }
    };

    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut reader = BufReader::new(stdin.lock());
    let mut writer = stdout.lock();

    loop {
        match read_next_message(&mut reader) {
            Ok(None) => break,
            Ok(Some((framing, raw))) => {
                let parsed: Value = match serde_json::from_str(&raw) {
                    Ok(v) => v,
                    Err(err) => {
                        let resp = jsonrpc_err(Value::Null, -32700, format!("parse error: {err}"));
                        if write_message(&mut writer, framing, &resp).is_err() {
                            break;
                        }
                        continue;
                    }
                };
                if let Some(resp) = rt.block_on(handle_rpc(&opts, parsed)) {
                    if write_message(&mut writer, framing, &resp).is_err() {
                        break;
                    }
                }
            }
            Err(err) => {
                eprintln!("didactum_mcp stdio read error: {err}");
                break;
            }
        }
    }
}
