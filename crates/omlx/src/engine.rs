//! The seam between the supervisor and the local inference engine it runs.
//!
//! The supervisor owns the process, watchdog, health loop and HTTP contract; an engine only
//! says where its binary is, how to launch it, which models it serves and how to read its
//! health answer.

mod dade;
mod omlx;

use std::ffi::{OsStr, OsString};
use std::fmt;
use std::path::{Path, PathBuf};
use std::process::Command;

pub use self::dade::DadeEngine;
pub use self::omlx::OmlxEngine;
pub use crate::installer::DetectedBinary;

/// Names the engine to run, for development: `dade` or `omlx`. There is no UI setting.
pub(crate) const ENGINE_ENV: &str = "DIDACTUM_ENGINE";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EngineKind {
    Omlx,
    Dade,
}

const REDACTED: &str = "<redacted>";

/// Everything an engine needs to build its command line.
#[derive(Clone, Default)]
pub struct LaunchConfig {
    pub binary: PathBuf,
    pub host: String,
    pub port: u16,
    /// Didactum's engine folder (oMLX `--base-path`).
    pub base_dir: PathBuf,
    pub models_dir: PathBuf,
    /// The ephemeral key the server must require.
    pub api_key: Option<String>,
    pub offline: bool,
    /// Consent to run model-supplied code (oMLX only; `dade` never runs any).
    pub trust_remote_code: bool,
    pub total_ram_gb: f64,
    /// Output of `serve --help`, to pass only flags this oMLX build knows.
    pub serve_help: String,
    /// A panel folder to serve instead of `models_dir` (`dade` only).
    pub panel_dir: Option<PathBuf>,
}

/// Hand-written so the key never reaches a log.
impl fmt::Debug for LaunchConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LaunchConfig")
            .field("binary", &self.binary)
            .field("host", &self.host)
            .field("port", &self.port)
            .field("base_dir", &self.base_dir)
            .field("models_dir", &self.models_dir)
            .field("api_key", &self.api_key.as_ref().map(|_| REDACTED))
            .field("offline", &self.offline)
            .field("trust_remote_code", &self.trust_remote_code)
            .field("total_ram_gb", &self.total_ram_gb)
            .field("serve_help", &self.serve_help)
            .field("panel_dir", &self.panel_dir)
            .finish()
    }
}

/// A command line, with `None` marking an inherited variable to remove.
#[derive(Clone, PartialEq, Eq)]
pub struct LaunchSpec {
    pub program: PathBuf,
    pub args: Vec<OsString>,
    pub env: Vec<(String, Option<OsString>)>,
}

impl fmt::Debug for LaunchSpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let env: Vec<_> = self
            .env
            .iter()
            .map(|(name, value)| match value {
                Some(_) if name.ends_with("API_KEY") => (name, Some(OsStr::new(REDACTED))),
                value => (name, value.as_deref()),
            })
            .collect();
        f.debug_struct("LaunchSpec")
            .field("program", &self.program)
            .field("args", &self.args)
            .field("env", &env)
            .finish()
    }
}

impl LaunchSpec {
    pub(crate) fn new(program: &Path) -> Self {
        Self {
            program: program.to_path_buf(),
            args: Vec::new(),
            env: Vec::new(),
        }
    }

    pub(crate) fn arg(&mut self, arg: impl Into<OsString>) -> &mut Self {
        self.args.push(arg.into());
        self
    }

    pub(crate) fn args<I: IntoIterator<Item = T>, T: Into<OsString>>(
        &mut self,
        args: I,
    ) -> &mut Self {
        self.args.extend(args.into_iter().map(Into::into));
        self
    }

    pub(crate) fn env(&mut self, name: &str, value: impl Into<OsString>) -> &mut Self {
        self.env.push((name.into(), Some(value.into())));
        self
    }

    pub(crate) fn env_remove(&mut self, name: &str) -> &mut Self {
        self.env.push((name.into(), None));
        self
    }

    pub(crate) fn command(&self) -> Command {
        let mut command = Command::new(&self.program);
        command.args(&self.args);
        for (name, value) in &self.env {
            match value {
                Some(value) => command.env(name, value),
                None => command.env_remove(name),
            };
        }
        command
    }
}

/// What a `/health` answer means.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HealthProbe {
    Ready {
        default_model: Option<String>,
        version: Option<String>,
    },
    Loading,
    Down(String),
}

pub trait LocalEngine: Send + Sync {
    fn kind(&self) -> EngineKind;
    /// The server binary, preferring Didactum's own copy under `base_dir`.
    fn detect(&self, base_dir: &Path) -> Option<DetectedBinary>;
    fn launch_spec(&self, cfg: &LaunchConfig) -> LaunchSpec;
    /// Whether this engine can serve `model_id`, stored at `model_dir` when on disk.
    fn supports_model(&self, model_id: &str, model_dir: Option<&Path>) -> bool;
    fn parse_health(&self, status: u16, body: &[u8]) -> HealthProbe;
}

pub(crate) fn engine_for_kind(kind: EngineKind) -> &'static dyn LocalEngine {
    match kind {
        EngineKind::Omlx => &OmlxEngine,
        EngineKind::Dade => &DadeEngine,
    }
}

pub(crate) fn parse_preference(value: Option<&str>) -> Option<EngineKind> {
    match value?.trim().to_ascii_lowercase().as_str() {
        // `oxil` is what older development scripts say.
        "dade" | "oxil" => Some(EngineKind::Dade),
        "omlx" => Some(EngineKind::Omlx),
        _ => None,
    }
}

/// The fields of a health answer that both engines phrase alike.
pub(crate) fn health_fields(body: &serde_json::Value, model_field: &str) -> HealthProbe {
    HealthProbe::Ready {
        default_model: body[model_field]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        version: body["version"]
            .as_str()
            .and_then(crate::installer::extract_semver),
    }
}

#[cfg(test)]
mod tests;
