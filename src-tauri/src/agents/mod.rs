//! The coding agents on this Mac: find them, point them at the local gateway, put them back.
//!
//! The rules that keep a user's settings safe:
//! - the file is backed up byte for byte before the first write, and that backup is never
//!   overwritten;
//! - writes are atomic and follow symlinks, so a dotfiles checkout keeps its link;
//! - turning an agent off restores the exact bytes, unless the user edited the file since,
//!   in which case only our entries are taken out;
//! - a file we cannot read or edit safely is left alone.

mod formats;
mod preview;

use std::io::Write as _;
use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};

use protocol::brand;
use protocol::clock::now_secs;
use protocol::{ApiError, ErrorCode};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

pub use formats::Format;
use preview::unified_diff;

const RECORD_FILE: &str = "record.json";
/// Larger than any hand-kept settings file; beyond it we do not touch the file.
const MAX_CONFIG_BYTES: u64 = 4 * 1024 * 1024;

/// What turning an agent on changes for the person using it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Effect {
    /// The agent now runs on the local model.
    Default,
    /// The local model joins the agent's own model list.
    Model,
    /// The app joins the agent's tools (MCP).
    Tool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Pi,
    Omp,
    Claude,
    Codex,
    OpenCode,
    Zed,
    Continue,
    Aider,
    Cline,
    Cursor,
    Windsurf,
    Antigravity,
    Hermes,
}

struct Spec {
    kind: Kind,
    id: &'static str,
    name: &'static str,
    /// Config files relative to home; the one in use wins, else the first is created.
    paths: &'static [&'static str],
    format: Format,
    effect: Effect,
    binary: Option<&'static str>,
    /// Folders or an app bundle that show the agent is installed.
    home_dirs: &'static [&'static str],
    app: Option<&'static str>,
}

macro_rules! spec {
    ($kind:ident, $id:literal, $name:literal, $paths:expr, $format:ident, $effect:ident, $binary:expr, $dirs:expr, $app:expr) => {
        Spec {
            kind: Kind::$kind,
            id: $id,
            name: $name,
            paths: &$paths,
            format: Format::$format,
            effect: Effect::$effect,
            binary: $binary,
            home_dirs: &$dirs,
            app: $app,
        }
    };
}

#[rustfmt::skip]
const SPECS: [Spec; 13] = [
    spec!(Claude, "claude", "Claude Code", [".claude/settings.json"], Jsonc, Default, Some("claude"), [".claude"], None),
    spec!(Codex, "codex", "Codex", [".codex/config.toml"], Toml, Default, Some("codex"), [".codex"], None),
    spec!(Cursor, "cursor", "Cursor", [".cursor/mcp.json"], Jsonc, Tool, Some("cursor"), [".cursor"], Some("Cursor.app")),
    spec!(Pi, "pi", "pi", [".pi/agent/models.json"], Jsonc, Model, Some("pi"), [".pi/agent"], None),
    spec!(Aider, "aider", "Aider", [".aider.conf.yml"], Yaml, Default, Some("aider"), [], None),
    spec!(Zed, "zed", "Zed", [".config/zed/settings.json"], Jsonc, Model, Some("zed"), [".config/zed"], Some("Zed.app")),
    spec!(OpenCode, "opencode", "OpenCode", [".config/opencode/opencode.jsonc", ".config/opencode/opencode.json"], Jsonc, Model, Some("opencode"), [".config/opencode"], None),
    spec!(Cline, "cline", "Cline", [".cline/data/settings/providers.json"], Jsonc, Default, Some("cline"), [".cline", "Library/Application Support/Code/User/globalStorage/saoudrizwan.claude-dev"], None),
    spec!(Continue, "continue", "Continue", [".continue/config.yaml"], Yaml, Model, None, [".continue"], None),
    spec!(Omp, "omp", "omp", [".omp/agent/models.yml"], Yaml, Model, Some("omp"), [".omp/agent"], None),
    spec!(Windsurf, "windsurf", "Windsurf", [".codeium/windsurf/mcp_config.json"], Jsonc, Tool, Some("windsurf"), [".codeium/windsurf"], Some("Windsurf.app")),
    spec!(Antigravity, "agy", "Antigravity (agy)", [".gemini/config/mcp_config.json"], Jsonc, Tool, Some("agy"), [".gemini/config", ".gemini/antigravity-cli"], None),
    spec!(Hermes, "hermes", "Hermes", [".hermes/config.yaml"], Yaml, Model, Some("hermes"), [".hermes"], None),
];

/// Where to look and where to keep backups. Tests point all of it at a temporary folder.
#[derive(Debug, Clone)]
pub struct AgentEnv {
    pub home: PathBuf,
    pub bin_dirs: Vec<PathBuf>,
    pub app_dirs: Vec<PathBuf>,
    pub backups: PathBuf,
}

impl AgentEnv {
    /// This Mac. A GUI app's `PATH` is nearly empty, so the usual install folders are added.
    pub fn system(backups: PathBuf) -> Result<Self, ApiError> {
        // With no home folder, relative paths would edit files wherever the app was started.
        let home = dirs::home_dir()
            .filter(|h| h.is_absolute())
            .ok_or_else(|| ApiError::internal("This Mac did not say where your home folder is."))?;
        let mut bin_dirs: Vec<PathBuf> = std::env::var_os("PATH")
            .map(|p| std::env::split_paths(&p).collect())
            .unwrap_or_default();
        bin_dirs.extend(["/opt/homebrew/bin", "/usr/local/bin"].map(PathBuf::from));
        bin_dirs.extend(
            [
                ".local/bin", ".opencode/bin", ".bun/bin", ".cargo/bin", ".npm-global/bin", ".volta/bin", "Library/pnpm",
                ".deno/bin", ".asdf/shims", ".local/share/mise/shims", "bin",
            ]
            .map(|d| home.join(d)),
        );
        for entry in std::fs::read_dir(home.join(".nvm/versions/node")).into_iter().flatten().flatten() {
            bin_dirs.push(entry.path().join("bin"));
        }
        Ok(Self {
            app_dirs: vec![PathBuf::from("/Applications"), home.join("Applications")],
            home,
            bin_dirs,
            backups,
        })
    }
}

/// The loopback server agents are pointed at.
#[derive(Debug, Clone)]
pub struct Provider {
    /// `http://127.0.0.1:<port>`, without a path.
    pub base_url: String,
    /// The model server behind it, which a person may have pointed an agent at by hand.
    pub engine_url: Option<String>,
    pub model_id: String,
    /// How much the model reads at once.
    pub context_tokens: u32,
    pub vision: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentStatus {
    pub id: String,
    pub name: String,
    pub effect: Effect,
    pub detected: bool,
    pub enrolled: bool,
    /// Not by our switch, but an entry of the person's own points it here: that entry's name.
    pub via: Option<String>,
    /// Shown to the user, with `~` for their home.
    pub config_path: String,
    pub backup_path: Option<String>,
    /// Unified diff of what turning it on would write; secrets in the file are masked.
    pub diff: String,
    /// Why this agent's file cannot be changed, when it cannot.
    pub problem: Option<String>,
    /// What the person still has to do in the agent itself.
    pub next_step: Option<String>,
}

/// How turning an agent off left its file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Restored {
    /// Byte for byte as before.
    Exact,
    /// We had created the file, and it is gone again.
    Removed,
    /// The user edited it since: our entries are out, their edits stay.
    Edited,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Record {
    path: PathBuf,
    existed: bool,
    written_sha256: String,
    /// The file changed between two of our writes, so the backup is not what to put back.
    drifted: bool,
    /// What we set, so a later change of the user's own is never taken back.
    written: Settings,
}

/* ---------------- what each agent is told ---------------- */

/// The settings that enroll one agent, as `(path, value)`.
type Settings = Vec<(Vec<String>, Value)>;

fn path(steps: &[&str]) -> Vec<String> {
    steps.iter().map(|s| (*s).to_string()).collect()
}

fn settings(spec: &Spec, doc: &Value, provider: &Provider) -> Settings {
    let slug = brand::SLUG;
    let name = brand::DISPLAY;
    let root = provider.base_url.trim_end_matches('/');
    let v1 = format!("{root}/v1");
    let model = provider.model_id.as_str();
    match spec.kind {
        Kind::Pi => vec![(
            path(&["providers", slug]),
            json!({ "baseUrl": v1, "api": "openai-completions", "apiKey": "local", "models": [{ "id": model }] }),
        )],
        Kind::Omp => vec![(
            path(&["providers", slug]),
            json!({ "baseUrl": v1, "api": "openai-completions", "apiKey": "local", "models": [{ "id": model }] }),
        )],
        Kind::Claude => vec![
            (path(&["env", "ANTHROPIC_BASE_URL"]), json!(root)),
            (path(&["env", "ANTHROPIC_AUTH_TOKEN"]), json!("local")),
            (path(&["env", "ANTHROPIC_MODEL"]), json!(model)),
        ],
        Kind::Codex => vec![
            (path(&["model"]), json!(model)),
            (path(&["model_provider"]), json!(slug)),
            (
                path(&["model_providers", slug]),
                json!({ "name": name, "base_url": v1, "wire_api": "responses", "requires_openai_auth": false }),
            ),
        ],
        // OpenCode 2 reads `providers`; a file still written for 1.x keeps its own shape.
        Kind::OpenCode if doc.get("provider").is_some() && doc.get("providers").is_none() => vec![(
            path(&["provider", slug]),
            json!({
                "npm": "@ai-sdk/openai-compatible", "name": name,
                "options": { "baseURL": v1, "apiKey": "local" }, "models": { model: {} },
            }),
        )],
        Kind::OpenCode => vec![(
            path(&["providers", slug]),
            json!({
                "package": "@opencode/ai/providers/openai-compatible",
                "settings": { "baseURL": v1, "apiKey": "local" }, "models": { model: {} },
            }),
        )],
        Kind::Zed => vec![(
            path(&["language_models", "openai_compatible", name]),
            json!({
                "api_url": v1,
                "available_models": [{
                    "name": model,
                    "max_tokens": provider.context_tokens,
                    "capabilities": {
                        "tools": true, "images": provider.vision,
                        "parallel_tool_calls": true, "prompt_cache_key": false,
                    },
                }],
            }),
        )],
        Kind::Continue => {
            let mut out: Settings = Vec::new();
            // A file we create needs the header Continue expects.
            if doc.as_object().is_some_and(serde_json::Map::is_empty) {
                out.push((path(&["name"]), json!(name)));
                out.push((path(&["version"]), json!("1.0.0")));
                out.push((path(&["schema"]), json!("v1")));
            }
            out.push((
                path(&["models", &format!("name={name}")]),
                json!({
                    "name": name, "provider": "openai", "model": model, "apiBase": v1,
                    "apiKey": "local", "roles": ["chat", "edit", "apply"],
                }),
            ));
            out
        }
        Kind::Aider => vec![
            (path(&["model"]), json!(format!("openai/{model}"))),
            (path(&["openai-api-base"]), json!(v1)),
            (path(&["openai-api-key"]), json!("local")),
        ],
        Kind::Cline => {
            let mut out: Settings = Vec::new();
            if doc.get("version").is_none() {
                out.push((path(&["version"]), json!(1)));
            }
            out.push((path(&["lastUsedProvider"]), json!("openai-compatible")));
            let entry = path(&["providers", "openai-compatible"]);
            // The same stamp on a re-run, so an enrolled file does not read as changed.
            let updated = formats::get(doc, &entry)
                .filter(|old| old["settings"]["baseUrl"] == v1.as_str())
                .and_then(|old| old["updatedAt"].as_str())
                .map_or_else(|| iso_utc(now_secs()), str::to_string);
            out.push((
                entry,
                json!({
                    "settings": {
                        "provider": "openai-compatible", "client": "openai-compatible", "protocol": "openai-chat",
                        "baseUrl": v1, "model": model, "apiKey": "local",
                    },
                    "updatedAt": updated, "tokenSource": "manual",
                }),
            ));
            out
        }
        Kind::Hermes => vec![(
            path(&["providers", slug]),
            json!({ "name": name, "api": v1, "api_key": "local", "transport": "chat_completions", "default_model": model }),
        )],
        Kind::Cursor | Kind::Antigravity => vec![(path(&["mcpServers", slug]), json!({ "url": format!("{root}/mcp") }))],
        Kind::Windsurf => vec![(path(&["mcpServers", slug]), json!({ "serverUrl": format!("{root}/mcp") }))],
    }
}

/// Whether our own entry in the file points this agent here.
fn is_enrolled(spec: &Spec, doc: &Value, base_url: &str) -> bool {
    let root = base_url.trim_end_matches('/');
    let v1 = format!("{root}/v1");
    let at = |steps: &[&str]| formats::get(doc, &path(steps));
    let slug = brand::SLUG;
    let name = brand::DISPLAY;
    match spec.kind {
        Kind::Pi | Kind::Omp => at(&["providers", slug, "baseUrl"]).is_some_and(|v| *v == v1),
        Kind::Claude => at(&["env", "ANTHROPIC_BASE_URL"]).is_some_and(|v| v == root),
        Kind::Codex => at(&["model_providers", slug, "base_url"]).is_some_and(|v| *v == v1),
        Kind::OpenCode => {
            at(&["providers", slug, "settings", "baseURL"]).is_some_and(|v| *v == v1)
                || at(&["provider", slug, "options", "baseURL"]).is_some_and(|v| *v == v1)
        }
        Kind::Zed => at(&["language_models", "openai_compatible", name, "api_url"]).is_some_and(|v| *v == v1),
        Kind::Continue => at(&["models", &format!("name={name}"), "apiBase"]).is_some_and(|v| *v == v1),
        Kind::Aider => at(&["openai-api-base"]).is_some_and(|v| *v == v1),
        Kind::Cline => at(&["providers", "openai-compatible", "settings", "baseUrl"]).is_some_and(|v| *v == v1),
        Kind::Hermes => at(&["providers", slug, "api"]).is_some_and(|v| *v == v1),
        Kind::Cursor | Kind::Antigravity => at(&["mcpServers", slug, "url"]).is_some_and(|v| *v == format!("{root}/mcp")),
        Kind::Windsurf => at(&["mcpServers", slug, "serverUrl"]).is_some_and(|v| *v == format!("{root}/mcp")),
    }
}

/// The port of a `http://<this Mac>:<port>` address, whatever this Mac is called in it.
fn loopback_port(url: &str) -> Option<u16> {
    let url = tauri::Url::parse(url).ok()?;
    let here = matches!(url.host_str()?, "localhost" | "[::1]") || url.host_str()?.starts_with("127.");
    (here && matches!(url.path().trim_end_matches('/'), "" | "/v1" | "/mcp")).then(|| url.port_or_known_default())?
}

/// The entry of the person's own, under any name, that points this agent at one of `ports`.
fn via(spec: &Spec, doc: &Value, ports: &[u16]) -> Option<String> {
    let here = |value: &Value| value.as_str().and_then(loopback_port).is_some_and(|port| ports.contains(&port));
    // The one place an agent keeps a single address has no name to show but the address.
    let single = |steps: &[&str]| {
        let value = formats::get(doc, &path(steps)).filter(|v| here(v))?;
        Some(format!("localhost:{}", loopback_port(value.as_str()?)?))
    };
    let named = |parent: &[&str], address: &[&str]| {
        let entries = formats::get(doc, &path(parent))?;
        if let Some(list) = entries.as_array() {
            return list.iter().find(|e| formats::get(e, &path(address)).is_some_and(here))?["name"].as_str().map(str::to_string);
        }
        let (name, _) = entries.as_object()?.iter().find(|(_, e)| formats::get(e, &path(address)).is_some_and(here))?;
        Some(name.clone())
    };
    match spec.kind {
        Kind::Pi | Kind::Omp => named(&["providers"], &["baseUrl"]),
        Kind::Claude => single(&["env", "ANTHROPIC_BASE_URL"]),
        Kind::Codex => named(&["model_providers"], &["base_url"]),
        Kind::OpenCode => named(&["providers"], &["settings", "baseURL"]).or_else(|| named(&["provider"], &["options", "baseURL"])),
        Kind::Zed => named(&["language_models", "openai_compatible"], &["api_url"]),
        Kind::Continue => named(&["models"], &["apiBase"]),
        Kind::Aider => single(&["openai-api-base"]),
        Kind::Cline => named(&["providers"], &["settings", "baseUrl"]),
        Kind::Hermes => named(&["providers"], &["api"]).or_else(|| named(&["providers"], &["base_url"])),
        Kind::Cursor | Kind::Antigravity => named(&["mcpServers"], &["url"]),
        Kind::Windsurf => named(&["mcpServers"], &["serverUrl"]),
    }
}

/// [`via`] in any of the files the agent reads.
fn via_any(env: &AgentEnv, spec: &Spec, ports: &[u16]) -> Option<String> {
    spec.paths.iter().find_map(|p| {
        let text = read_config(&env.home.join(p)).ok().flatten()?;
        via(spec, &formats::parse(spec.format, &text).ok()?, ports)
    })
}

fn enrolled_text(spec: &Spec, current: &str, provider: &Provider) -> Result<String, String> {
    let doc = formats::parse(spec.format, current)?;
    let mut text = current.to_string();
    for (at, value) in settings(spec, &doc, provider) {
        if formats::get(&doc, &at) != Some(&value) {
            text = formats::edit(spec.format, &text, &at, Some(&value))?;
        }
    }
    Ok(text)
}

/// Take our entries out, putting back whatever `original` had in their place.
fn stripped_text(
    spec: &Spec,
    current: &str,
    original: &str,
    base_url: &str,
    written: &Settings,
) -> Result<String, String> {
    let doc = formats::parse(spec.format, current)?;
    let before = formats::parse(spec.format, original)?;
    let provider = Provider { base_url: base_url.to_string(), engine_url: None, model_id: String::new(), context_tokens: 0, vision: false };
    let gateway = base_url.trim_end_matches('/');
    let mut text = current.to_string();
    for (at, _) in settings(spec, &doc, &provider).iter().rev() {
        // Headers a file needs to stay valid are not ours to take back.
        if at.len() == 1 && ["name", "version", "schema"].contains(&at[0].as_str()) {
            continue;
        }
        let Some(now) = formats::get(&doc, at) else {
            continue;
        };
        // Ours by name, or still pointing here, or exactly what we wrote. Anything else is a
        // choice the user made since.
        let ours = at.iter().any(|step| step == brand::SLUG || step.ends_with(brand::DISPLAY))
            || now.to_string().contains(gateway)
            || written.iter().any(|(path, value)| path == at && value == now);
        if !ours {
            continue;
        }
        let old = formats::get(&before, at);
        text = formats::edit(spec.format, &text, at, old)?;
        if old.is_some() {
            continue;
        }
        // Containers we created, now empty, go too.
        for depth in (1..at.len()).rev() {
            let parent = &at[..depth];
            let now = formats::parse(spec.format, &text)?;
            let empty = formats::get(&now, parent).is_some_and(|v| {
                v.is_null()
                    || v.as_object().is_some_and(serde_json::Map::is_empty)
                    || v.as_array().is_some_and(Vec::is_empty)
            });
            if !empty || formats::get(&before, parent).is_some() {
                break;
            }
            text = formats::edit(spec.format, &text, parent, None)?;
        }
    }
    Ok(text)
}

/* ---------------- files ---------------- */

fn spec(id: &str) -> Result<&'static Spec, ApiError> {
    SPECS
        .iter()
        .find(|s| s.id == id)
        .ok_or_else(|| ApiError::not_found(format!("unknown coding agent '{id}'")))
}

fn config_path(env: &AgentEnv, spec: &Spec) -> PathBuf {
    // A link to nothing is still the person's file.
    let here = spec.paths.iter().map(|p| env.home.join(p)).filter(|p| std::fs::symlink_metadata(p).is_ok());
    let found: Vec<PathBuf> = here.collect();
    if let [_, _, ..] = found.as_slice() {
        // The file we wrote, else the one that says the most about models. The first wins a tie.
        if let Some(record) = backup(env, spec, &found[0]).record().filter(|r| found.contains(&r.path)) {
            return record.path;
        }
        let says = |path: &PathBuf| {
            let doc = read_config(path).ok().flatten().and_then(|text| formats::parse(spec.format, &text).ok());
            let has = |key: &str| doc.as_ref().is_some_and(|d| d[key].as_object().is_some_and(|m| !m.is_empty()));
            match doc.as_ref().and_then(Value::as_object) {
                Some(_) if has("provider") || has("providers") => 2,
                Some(map) if !map.is_empty() => 1,
                _ => 0,
            }
        };
        if let Some(best) = found.iter().rev().max_by_key(|p| says(p)) {
            return best.clone();
        }
    }
    found.into_iter().next().unwrap_or_else(|| env.home.join(spec.paths[0]))
}

fn detected(env: &AgentEnv, spec: &Spec) -> bool {
    config_path(env, spec).is_file()
        || spec.home_dirs.iter().any(|d| env.home.join(d).is_dir())
        || spec.binary.is_some_and(|b| env.bin_dirs.iter().any(|d| d.join(b).is_file()))
        || spec.app.is_some_and(|a| env.app_dirs.iter().any(|d| d.join(a).is_dir()))
}

fn shown(env: &AgentEnv, path: &Path) -> String {
    match path.strip_prefix(&env.home) {
        Ok(rest) => format!("~/{}", rest.display()),
        Err(_) => path.display().to_string(),
    }
}

fn internal(action: &str, path: &Path, error: impl std::fmt::Display) -> ApiError {
    ApiError::internal(format!("cannot {action} {}: {error}", path.display()))
}

fn dangling(path: &Path) -> ApiError {
    let target = std::fs::read_link(path).unwrap_or_default();
    ApiError::new(
        ErrorCode::Conflict,
        format!("{} is a link to {}, which is not there. Restore that file or remove the link.", path.display(), target.display()),
    )
}

/// The file's text, or `None` when there is no file.
fn read_config(path: &Path) -> Result<Option<String>, ApiError> {
    match std::fs::metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return match std::fs::symlink_metadata(path) {
                Ok(_) => Err(dangling(path)),
                Err(_) => Ok(None),
            };
        }
        Err(e) => return Err(internal("read", path, e)),
        Ok(meta) if !meta.is_file() || meta.len() > MAX_CONFIG_BYTES => {
            return Err(ApiError::new(ErrorCode::Conflict, format!("{} is not a settings file", path.display())));
        }
        Ok(_) => {}
    }
    std::fs::read_to_string(path).map(Some).map_err(|e| internal("read", path, e))
}

fn private_dir(path: &Path) -> Result<(), ApiError> {
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)
        .map_err(|e| internal("create", path, e))
}

/// Temp file beside the target, then rename. Symlinks are followed and the mode is kept.
fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), ApiError> {
    let target = match std::fs::canonicalize(path) {
        Ok(target) => target,
        Err(_) if std::fs::symlink_metadata(path).is_ok() => return Err(dangling(path)),
        Err(_) => path.to_path_buf(),
    };
    let parent = target.parent().ok_or_else(|| internal("write", &target, "no folder"))?;
    std::fs::create_dir_all(parent).map_err(|e| internal("create", parent, e))?;
    let mode = std::fs::metadata(&target).map_or(0o600, |m| m.permissions().mode() & 0o777);
    let mut name = target.file_name().unwrap_or_default().to_os_string();
    name.push(format!(".{}-{}.tmp", brand::SLUG, uuid::Uuid::new_v4().simple()));
    let temp = parent.join(name);
    let written = (|| {
        let mut file = std::fs::OpenOptions::new().write(true).create_new(true).mode(mode).open(&temp)?;
        file.write_all(bytes)?;
        file.set_permissions(std::fs::Permissions::from_mode(mode))?;
        file.sync_all()?;
        std::fs::rename(&temp, &target)
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    written.map_err(|e| internal("write", &target, e))
}

fn sha(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

struct Backup {
    dir: PathBuf,
    orig: PathBuf,
}

fn backup(env: &AgentEnv, spec: &Spec, config: &Path) -> Backup {
    let dir = env.backups.join(spec.id);
    let mut name = config.file_name().unwrap_or_default().to_os_string();
    name.push(".orig");
    Backup { orig: dir.join(name), dir }
}

impl Backup {
    fn record(&self) -> Option<Record> {
        serde_json::from_slice(&std::fs::read(self.dir.join(RECORD_FILE)).ok()?).ok()
    }

    /// Keep the file as it is now. Whole or not at all: a half-written backup would be restored.
    fn keep(&self, text: &str) -> Result<(), ApiError> {
        if std::fs::symlink_metadata(&self.orig).is_ok() {
            return Err(internal("back up to", &self.orig, "a backup is already there"));
        }
        private_dir(&self.dir)?;
        write_atomic(&self.orig, text.as_bytes())
    }

    fn save(&self, record: &Record) -> Result<(), ApiError> {
        private_dir(&self.dir)?;
        let bytes = serde_json::to_vec_pretty(record).map_err(|e| ApiError::internal(e.to_string()))?;
        write_atomic(&self.dir.join(RECORD_FILE), &bytes)
    }

    /// The session is over: the backup moves to `history/`, so nothing is ever lost.
    fn retire(&self) -> Result<(), ApiError> {
        if let (true, Some(name)) = (self.orig.is_file(), self.orig.file_name()) {
            let history = self.dir.join("history");
            private_dir(&history)?;
            let kept = history.join(format!("{}-{}-{}", now_secs(), uuid::Uuid::new_v4().simple(), name.to_string_lossy()));
            std::fs::rename(&self.orig, &kept).map_err(|e| internal("keep", &kept, e))?;
        }
        let _ = std::fs::remove_file(self.dir.join(RECORD_FILE));
        Ok(())
    }
}

/* ---------------- the three operations ---------------- */

/// The file as it was before it was enrolled: the backup, nothing when we created it, else
/// what is left without our entries.
fn before(spec: &Spec, backup: &Backup, current: &str, base_url: &str) -> Result<String, String> {
    if let Ok(original) = std::fs::read_to_string(&backup.orig) {
        return Ok(original);
    }
    match backup.record() {
        Some(record) if !record.existed => Ok(String::new()),
        record => stripped_text(spec, current, "", base_url, &record.map(|r| r.written).unwrap_or_default()),
    }
}

fn status(env: &AgentEnv, spec: &Spec, provider: &Provider) -> AgentStatus {
    let config = config_path(env, spec);
    let backup = backup(env, spec, &config);
    let found = detected(env, spec);
    let mut enrolled = false;
    let mut diff = String::new();
    let mut problem = None;
    if found {
        match read_config(&config) {
            Err(error) => problem = Some(error.message),
            Ok(current) => {
                let text = current.unwrap_or_default();
                match formats::parse(spec.format, &text) {
                    Err(error) => problem = Some(format!("{} cannot be read: {error}", shown(env, &config))),
                    Ok(doc) => {
                        enrolled = is_enrolled(spec, &doc, &provider.base_url);
                        // Off: what turning it on writes. On: how the file differs from before.
                        let sides = if enrolled {
                            before(spec, &backup, &text, &provider.base_url).map(|old| (old, text))
                        } else {
                            enrolled_text(spec, &text, provider).map(|next| (text, next))
                        };
                        match sides {
                            Ok((old, new)) => diff = unified_diff(spec.format, &old, &new, provider),
                            Err(error) => problem = Some(error),
                        }
                    }
                }
            }
        }
    }
    AgentStatus {
        id: spec.id.into(),
        name: spec.name.into(),
        effect: spec.effect,
        detected: found,
        enrolled,
        via: if enrolled || !found { None } else { via_any(env, spec, &ports(provider)) },
        config_path: shown(env, &config),
        backup_path: backup.orig.is_file().then(|| shown(env, &backup.orig)),
        diff,
        problem,
        // Zed takes a provider's key only from its own settings window.
        next_step: (enrolled && spec.kind == Kind::Zed)
            .then(|| format!("In Zed’s AI settings, enter “local” as the {} API key.", brand::DISPLAY)),
    }
}

/// Every known agent, installed or not, with a preview of what enrolling would write.
pub fn detect_coding_agents(env: &AgentEnv, provider: &Provider) -> Vec<AgentStatus> {
    SPECS.iter().map(|s| status(env, s, provider)).collect()
}

fn ports(provider: &Provider) -> Vec<u16> {
    [Some(&provider.base_url), provider.engine_url.as_ref()].into_iter().flatten().filter_map(|url| loopback_port(url)).collect()
}

/// Whether any agent asks this address, by our switch or by an entry of the person's own.
pub fn in_use(env: &AgentEnv, base_url: &str) -> bool {
    let port: Vec<u16> = loopback_port(base_url).into_iter().collect();
    SPECS.iter().any(|s| via_any(env, s, &port).is_some())
}

/// The agents that currently have our settings.
pub fn enrolled_ids(env: &AgentEnv, base_url: &str) -> Vec<String> {
    SPECS
        .iter()
        .filter(|s| {
            read_config(&config_path(env, s))
                .ok()
                .flatten()
                .and_then(|text| formats::parse(s.format, &text).ok())
                .is_some_and(|doc| is_enrolled(s, &doc, base_url))
        })
        .map(|s| s.id.to_string())
        .collect()
}

/// Write `provider`'s model into every agent already connected, after the app moved to it.
/// Answers the agents whose file could not be changed; the gateway still routes those.
pub fn refresh_enrolled(env: &AgentEnv, provider: &Provider) -> Vec<String> {
    enrolled_ids(env, &provider.base_url)
        .into_iter()
        .filter(|id| enroll_coding_agent(env, id, provider).is_err())
        .collect()
}

pub fn enroll_coding_agent(env: &AgentEnv, id: &str, provider: &Provider) -> Result<AgentStatus, ApiError> {
    let spec = spec(id)?;
    let base_url = provider.base_url.as_str();
    if !detected(env, spec) {
        return Err(ApiError::not_found(format!("{} is not installed on this Mac", spec.name)));
    }
    let config = config_path(env, spec);
    let current = read_config(&config)?;
    let text = current.clone().unwrap_or_default();
    let refuse = |error: String| {
        ApiError::new(ErrorCode::Conflict, format!("{} was left as it is: {error}", shown(env, &config)))
    };
    let doc = formats::parse(spec.format, &text).map_err(refuse)?;
    let next = enrolled_text(spec, &text, provider).map_err(refuse)?;
    let written = settings(spec, &doc, provider);

    let backup = backup(env, spec, &config);
    let ours = is_enrolled(spec, &doc, base_url);
    let mut record = backup.record().filter(|r| r.path == config);
    // Our entries are gone, so whoever removed them ended that session.
    if record.is_some() && !ours {
        backup.retire()?;
        record = None;
    }
    let mut record = match record {
        Some(mut record) => {
            record.drifted |= sha(text.as_bytes()) != record.written_sha256;
            record
        }
        None => {
            if !ours {
                backup.retire()?;
                if current.is_some() {
                    backup.keep(&text)?;
                }
            }
            Record {
                path: config.clone(),
                existed: current.is_some(),
                written_sha256: String::new(),
                drifted: ours,
                written: Vec::new(),
            }
        }
    };
    record.written_sha256 = sha(next.as_bytes());
    record.written = written;
    // Recorded first: a crash after the config write must still be undoable.
    backup.save(&record)?;
    if current.as_deref() != Some(next.as_str()) {
        write_atomic(&config, next.as_bytes())?;
    }
    Ok(status(env, spec, provider))
}

pub fn disenroll_coding_agent(env: &AgentEnv, id: &str, base_url: &str) -> Result<Restored, ApiError> {
    let spec = spec(id)?;
    let config = config_path(env, spec);
    let backup = backup(env, spec, &config);
    let record = backup.record().filter(|r| r.path == config);
    let Some(current) = read_config(&config)? else {
        backup.retire()?;
        return Ok(Restored::Removed);
    };
    let untouched = record
        .as_ref()
        .is_some_and(|r| !r.drifted && r.written_sha256 == sha(current.as_bytes()));
    let restored = if let (true, Some(record)) = (untouched, record.as_ref()) {
        if record.existed {
            let original = std::fs::read(&backup.orig).map_err(|e| internal("read", &backup.orig, e))?;
            write_atomic(&config, &original)?;
            if std::fs::read(&config).map_err(|e| internal("read", &config, e))? != original {
                return Err(ApiError::internal(format!(
                    "{} was not restored; the original is at {}",
                    config.display(),
                    backup.orig.display()
                )));
            }
            Restored::Exact
        } else {
            std::fs::remove_file(&config).map_err(|e| internal("remove", &config, e))?;
            Restored::Removed
        }
    } else {
        let original = std::fs::read_to_string(&backup.orig).unwrap_or_default();
        let refuse = |error: String| {
            ApiError::new(ErrorCode::Conflict, format!("{} was left as it is: {error}", shown(env, &config)))
        };
        let doc = formats::parse(spec.format, &current).map_err(refuse)?;
        if !is_enrolled(spec, &doc, base_url) {
            backup.retire()?;
            return Ok(Restored::Edited);
        }
        let written = record.map(|r| r.written).unwrap_or_default();
        let next = stripped_text(spec, &current, &original, base_url, &written).map_err(refuse)?;
        write_atomic(&config, next.as_bytes())?;
        Restored::Edited
    };
    backup.retire()?;
    Ok(restored)
}

/// `YYYY-MM-DDTHH:MM:SSZ` for a Unix time.
fn iso_utc(secs: i64) -> String {
    let (days, rest) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    // Howard Hinnant's civil-from-days.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        rest / 3600,
        rest % 3600 / 60,
        rest % 60
    )
}

#[cfg(test)]
mod tests;
