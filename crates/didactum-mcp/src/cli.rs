//! CLI argument parsing for `didactum-mcp`.

use std::path::PathBuf;

use crate::ipc::canonical_control_sock_path;
use crate::scopes::ScopeSet;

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
    pub scopes: ScopeSet,
    pub show_help: bool,
    pub show_version: bool,
}

impl Default for CliConfig {
    fn default() -> Self {
        Self {
            transport: Transport::Stdio,
            backend: BackendMode::Auto,
            scopes: ScopeSet::tutor_only(),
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
        if let Ok(env_scopes) = std::env::var("DIDACTUM_MCP_SCOPES") {
            if !env_scopes.trim().is_empty() {
                cfg.scopes = ScopeSet::parse_list(&env_scopes)?;
            }
        }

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
                "--scope" | "--scopes" => {
                    let raw = iter
                        .next()
                        .ok_or_else(|| "missing value for --scope <tutor|app:control|kiosk:admin>".to_string())?;
                    cfg.scopes = ScopeSet::parse_list(&raw)?;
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
    "didactum-mcp — Unified Didactum Living Sheet v1 MCP server (T5 O(1) surface)\n\n\
     USAGE:\n\
       didactum-mcp [--stdio | --http 127.0.0.1:8788] [--scope tutor|app:control|kiosk:admin]\n\
                    [--standalone | --state-file <path> | --socket <control.sock>]\n\n\
     DEFAULTS:\n\
       Transport : stdio\n\
       Scopes    : tutor (exact 5 T5 tools: express, find, look, read, record)\n\
       Socket    : ~/Library/Application Support/didactum/control.sock (auto-detect)\n"
}
