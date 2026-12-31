//! The seam between the supervisor and the local inference engine it runs.
//!
//! The supervisor owns the process, watchdog, health loop and HTTP contract; an engine only
//! says where its binary is, how to launch it, which models it serves and how to read its
//! health answer.

mod dade;

use std::ffi::{OsStr, OsString};
use std::fmt;
use std::path::{Path, PathBuf};
use std::process::Command;

pub use self::dade::DadeEngine;

/// Names the engine a server is, where its health answer tells.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EngineKind {
    Dade,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetectedBinary {
    pub path: PathBuf,
    /// `override`, or where `dade-server` was found (`dade-vendored`, `dade-managed`, ...).
    pub source: &'static str,
}

/// `path` if it is an executable file whose name matches case-sensitively.
pub(crate) fn executable(path: PathBuf) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;

    let metadata = std::fs::metadata(&path).ok()?;
    if !metadata.is_file() || metadata.permissions().mode() & 0o111 == 0 {
        return None;
    }
    let name = path.file_name()?;
    std::fs::read_dir(path.parent()?)
        .ok()?
        .flatten()
        .any(|entry| entry.file_name() == name)
        .then_some(path)
}

const REDACTED: &str = "<redacted>";

/// Everything an engine needs to build its command line.
#[derive(Clone, Default)]
pub struct LaunchConfig {
    pub binary: PathBuf,
    pub host: String,
    pub port: u16,
    pub models_dir: PathBuf,
    /// The ephemeral key the server must require.
    pub api_key: Option<String>,
    /// A panel folder to serve instead of `models_dir`.
    pub panel_dir: Option<PathBuf>,
    /// Leave out the engine's fastest paths, after it crashed twice in a row.
    pub safe_mode: bool,
}

/// Hand-written so the key never reaches a log.
impl fmt::Debug for LaunchConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LaunchConfig")
            .field("binary", &self.binary)
            .field("host", &self.host)
            .field("port", &self.port)
            .field("models_dir", &self.models_dir)
            .field("api_key", &self.api_key.as_ref().map(|_| REDACTED))
            .field("panel_dir", &self.panel_dir)
            .field("safe_mode", &self.safe_mode)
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
        /// Work sent to the GPU never came back; it stays so until a restart.
        gpu_stalled: bool,
    },
    Loading,
    Down(String),
}

pub trait LocalEngine: Send + Sync {
    /// The server binary, preferring Didactum's own copy under `base_dir`.
    fn detect(&self, base_dir: &Path) -> Option<DetectedBinary>;
    fn launch_spec(&self, cfg: &LaunchConfig) -> LaunchSpec;
    /// Whether this engine can serve `model_id`, stored at `model_dir` when on disk.
    fn supports_model(&self, model_id: &str, model_dir: Option<&Path>) -> bool;
    fn parse_health(&self, status: u16, body: &[u8]) -> HealthProbe;
}

/// The fields of a ready health answer.
pub(crate) fn health_fields(body: &serde_json::Value, model_field: &str) -> HealthProbe {
    HealthProbe::Ready {
        default_model: body[model_field]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        version: body["version"]
            .as_str()
            .and_then(protocol::version::extract_semver),
        gpu_stalled: body["gpu_stalled"] == true,
    }
}

#[cfg(test)]
mod tests;
