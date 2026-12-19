//! CLI argument & environment parsing for `stage-mcp`.

use std::path::PathBuf;

use crate::attach::{
    env_non_empty, validate_loopback_url, AttachClient, AttachError, ENV_CONTROL_FILE,
    ENV_CONTROL_TOKEN, ENV_CONTROL_TOKEN_FALLBACK, ENV_CONTROL_URL, ENV_CONTROL_URL_FALLBACK,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Transport {
    Stdio,
    Http(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AttachMode {
    /// Pure standalone in-memory Stage + HTML export.
    Standalone,
    /// Auto-discover `mcp-control.json`; fall back gracefully to standalone if no app is running.
    AutoDiscover { control_file: Option<PathBuf> },
    /// Explicit loopback URL + bearer token (refuses non-loopback URLs immediately).
    Explicit { url: String, token: Option<String> },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CliConfig {
    pub transport: Transport,
    pub attach: AttachMode,
    pub show_help: bool,
    pub show_version: bool,
}

impl CliConfig {
    /// Parses CLI arguments and environment variables.
    /// Rejects non-loopback `--attach <url>`, `--control-url <url>`, or `DIDACTUM_MCP_CONTROL_URL`
    /// immediately before any network activity.
    pub fn parse<I, S>(args: I) -> Result<Self, String>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let env_url = env_non_empty(ENV_CONTROL_URL)
            .or_else(|| env_non_empty(ENV_CONTROL_URL_FALLBACK));
        let env_token = env_non_empty(ENV_CONTROL_TOKEN)
            .or_else(|| env_non_empty(ENV_CONTROL_TOKEN_FALLBACK));
        let env_control_file = env_non_empty(ENV_CONTROL_FILE).map(PathBuf::from);
        Self::parse_with_env(args, env_url, env_token, env_control_file)
    }

    pub fn parse_with_env<I, S>(
        args: I,
        env_url: Option<String>,
        env_token: Option<String>,
        env_control_file: Option<PathBuf>,
    ) -> Result<Self, String>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let mut transport = Transport::Stdio;
        let mut attach_requested = false;
        let mut url = env_url;
        let mut token = env_token;
        let mut control_file = env_control_file;
        let mut show_help = false;
        let mut show_version = false;

        let mut iter = args.into_iter().map(|s| s.as_ref().to_string()).peekable();
        while let Some(arg) = iter.next() {
            match arg.as_str() {
                "-h" | "--help" => show_help = true,
                "-V" | "--version" => show_version = true,
                "--http" => {
                    let addr = iter
                        .next()
                        .ok_or_else(|| "missing address for --http (expected 127.0.0.1:<port>)".to_string())?;
                    transport = Transport::Http(addr);
                }
                "--attach" => {
                    attach_requested = true;
                    if let Some(next) = iter.peek() {
                        if !next.starts_with('-') {
                            url = iter.next();
                        }
                    }
                }
                "--control-url" => {
                    let val = iter
                        .next()
                        .ok_or_else(|| "missing value for --control-url".to_string())?;
                    attach_requested = true;
                    url = Some(val);
                }
                "--token" => {
                    let val = iter
                        .next()
                        .ok_or_else(|| "missing value for --token".to_string())?;
                    token = Some(val);
                }
                "--control-file" => {
                    let val = iter
                        .next()
                        .ok_or_else(|| "missing value for --control-file".to_string())?;
                    attach_requested = true;
                    control_file = Some(PathBuf::from(val));
                }
                other if other.starts_with("--attach=") => {
                    attach_requested = true;
                    let val = &other["--attach=".len()..];
                    if !val.is_empty() {
                        url = Some(val.to_string());
                    }
                }
                other if other.starts_with("--http=") => {
                    let val = &other["--http=".len()..];
                    if val.is_empty() {
                        return Err("missing address for --http".into());
                    }
                    transport = Transport::Http(val.to_string());
                }
                other => {
                    return Err(format!("unknown argument '{other}' (try --help)"));
                }
            }
        }

        let attach = if let Some(u) = url {
            // Strictly enforce loopback at parse time so remote/SSRF URLs are always refused.
            validate_loopback_url(&u).map_err(|e| e.to_string())?;
            AttachMode::Explicit { url: u, token }
        } else if attach_requested {
            AttachMode::AutoDiscover { control_file }
        } else {
            AttachMode::Standalone
        };

        Ok(Self {
            transport,
            attach,
            show_help,
            show_version,
        })
    }

    /// Resolves the attach client from parsed CLI/env configuration.
    /// - `Standalone`: returns `Ok(None)`.
    /// - `Explicit`: validates loopback URL and requires a bearer token; returns `Ok(Some(client))` or `Err`.
    /// - `AutoDiscover`: checks explicit control file (if given) or default Didactum control file;
    ///   returns `Ok(None)` cleanly if no live Didactum instance is running so standalone works seamlessly.
    pub fn resolve_attach_client(&self) -> Result<Option<AttachClient>, AttachError> {
        match &self.attach {
            AttachMode::Standalone => Ok(None),
            AttachMode::Explicit { url, token } => {
                let tok = token.as_deref().ok_or(AttachError::MissingToken)?;
                Ok(Some(AttachClient::new(url, tok)?))
            }
            AttachMode::AutoDiscover { control_file } => {
                if let Some(path) = control_file {
                    if !path.is_file() {
                        return Ok(None);
                    }
                    match AttachClient::from_control_file(path) {
                        Ok(client) => Ok(Some(client)),
                        Err(AttachError::ControlFile(_)) => Ok(None),
                        Err(other) => Err(other),
                    }
                } else {
                    AttachClient::discover_default()
                }
            }
        }
    }
}

pub fn usage() -> &'static str {
    concat!(
        "stage-mcp ",
        env!("CARGO_PKG_VERSION"),
        "\n\
Standalone O(1) 3-tool MCP server for Didactum Stage.\n\n\
USAGE:\n\
  stage-mcp [--http 127.0.0.1:<port>] [--attach [http://127.0.0.1:<port>]] [--token <hex>] [--control-file <path>]\n\n\
OPTIONS:\n\
  --http <addr>           Serve Streamable HTTP (/mcp + SSE) instead of stdio\n\
  --attach [url]          Attach to a running local Didactum.app loopback control server\n\
  --control-url <url>     Explicit loopback http://127.0.0.1:<port> control URL\n\
  --token <hex>           Bearer token for Didactum loopback control server\n\
  --control-file <path>   Explicit path to mcp-control.json\n\
  -h, --help              Print help\n\
  -V, --version           Print version\n\n\
ENV:\n\
  DIDACTUM_MCP_CONTROL_URL    Explicit loopback control URL (127.0.0.1 / localhost / [::1] only)\n\
  DIDACTUM_MCP_CONTROL_TOKEN  Bearer token (fallback: DIDACTUM_MCP_TOKEN)\n\
  DIDACTUM_MCP_CONTROL_FILE   Path to mcp-control.json\n"
    )
}
