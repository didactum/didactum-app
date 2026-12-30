//! CLI argument parsing for `didactum-mcp`.

use std::path::PathBuf;

use crate::ipc::canonical_control_sock_path;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Transport {
    Stdio,
    Http(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BackendMode {
    /// Standalone in-memory backend (with optional JSON file persistence).
    Standalone(Option<PathBuf>),
    /// Connect to a running `Didactum.app` via `control.sock`.
    ControlSock(PathBuf),
    /// Auto-detect: use canonical `control.sock` when present, else standalone.
    Auto,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CliConfig {
    pub transport: Transport,
    pub backend: BackendMode,
    pub reach: Option<String>,
    pub in_app: bool,
    pub show_help: bool,
    pub show_version: bool,
}

impl Default for CliConfig {
    fn default() -> Self {
        Self {
            transport: Transport::Stdio,
            backend: BackendMode::Auto,
            reach: None,
            in_app: false,
            show_help: false,
            show_version: false,
        }
    }
}

impl CliConfig {
    pub fn parse<I, S>(args: I) -> Result<Self, String>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let mut cfg = Self::default();
        let mut warned_scope = false;

        let mut iter = args.into_iter().map(|s| s.as_ref().to_string());
        while let Some(arg) = iter.next() {
            match arg.as_str() {
                "-h" | "--help" => cfg.show_help = true,
                "-V" | "--version" => cfg.show_version = true,
                "--stdio" => cfg.transport = Transport::Stdio,
                "--http" => {
                    let addr = iter
                        .next()
                        .ok_or_else(|| "missing value for --http <127.0.0.1:port>".to_string())?;
                    cfg.transport = Transport::Http(addr);
                }
                "--standalone" => cfg.backend = BackendMode::Standalone(None),
                "--state-file" => {
                    let path = iter
                        .next()
                        .ok_or_else(|| "missing value for --state-file <path>".to_string())?;
                    cfg.backend = BackendMode::Standalone(Some(PathBuf::from(path)));
                }
                "--socket" => {
                    let path = iter
                        .next()
                        .ok_or_else(|| "missing value for --socket <path>".to_string())?;
                    cfg.backend = BackendMode::ControlSock(PathBuf::from(path));
                }
                "--reach" => {
                    let raw = iter
                        .next()
                        .ok_or_else(|| "missing value for --reach <tutor>".to_string())?;
                    if raw.trim() != "tutor" {
                        return Err(format!(
                            "unknown reach '{raw}' (only '--reach tutor' is accepted)"
                        ));
                    }
                    cfg.reach = Some("tutor".to_string());
                }
                "--in-app" => cfg.in_app = true,
                "--scope" | "--scopes" => {
                    let _ignored = iter
                        .next()
                        .ok_or_else(|| "missing value for --scope".to_string())?;
                    if !warned_scope {
                        eprintln!(
                            "didactum-mcp: ignoring deprecated --scope flag; Didactum decides control level per peer"
                        );
                        warned_scope = true;
                    }
                }
                other => {
                    return Err(format!("unknown argument '{other}' (try --help)"));
                }
            }
        }
        Ok(cfg)
    }

    pub fn resolve_control_sock(&self) -> PathBuf {
        match &self.backend {
            BackendMode::ControlSock(p) => p.clone(),
            _ => canonical_control_sock_path(),
        }
    }
}

pub fn usage() -> &'static str {
    "didactum-mcp — Unified Didactum Living Sheet v1 MCP server\n\n\
     USAGE:\n\
       didactum-mcp [--stdio | --http 127.0.0.1:8788] [--reach tutor] [--in-app]\n\
                    [--standalone | --state-file <path> | --socket <control.sock>]\n\n\
     DEFAULTS:\n\
       Transport : stdio\n\
       Tools     : express, find, look, read, record, plan, make, see, show, wait, act\n\
       Standalone: also stage_explainer, stage_undo, stage_redo, stage_command_history\n\
       In-app    : find, look, read, see, show, wait (--in-app)\n\
       Socket    : ~/Library/Application Support/didactum/control.sock (auto-detect)\n"
}
