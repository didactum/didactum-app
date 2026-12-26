//! Which engine the supervisor runs. There is no setting: `dade` is used when it is here, can
//! serve the active model and proves it honours Didactum's server contract; else oMLX.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use ::http::Method;

use crate::catalog::scan_models_dir;
use crate::engine::{engine_for_kind, DadeEngine, DetectedBinary, EngineKind, LocalEngine};
use crate::error::{OmlxError, Result};
use crate::http::Server;
use crate::panel::PANEL_MODEL;
use crate::supervisor::OmlxSupervisor;

const CONTRACT_TIMEOUT: Duration = Duration::from_secs(5);

/// A binary that failed to launch or lacks the contract, until it is replaced on disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Rejected {
    path: PathBuf,
    modified: Option<SystemTime>,
}

impl Rejected {
    pub(crate) fn new(path: &Path) -> Self {
        Self {
            path: path.to_path_buf(),
            modified: std::fs::metadata(path).and_then(|m| m.modified()).ok(),
        }
    }
}

/// How the engine is chosen; fixed for a supervisor's life.
#[derive(Debug, Clone, Default)]
pub(crate) struct Routing {
    pub preference: Option<EngineKind>,
    pub dade_override: Option<PathBuf>,
    /// `DIDACTUM_PANEL=1`: serve a ready panel. Off because a panel takes no tool calls.
    pub panel: bool,
}

impl OmlxSupervisor {
    /// Use this `dade-server` instead of searching for one (for tests).
    #[doc(hidden)]
    pub fn with_dade_binary(mut self, path: impl Into<PathBuf>) -> Self {
        self.routing.dade_override = Some(path.into());
        self
    }

    /// Override what `DIDACTUM_PANEL` asked for (for tests).
    #[doc(hidden)]
    pub fn with_panel(mut self, panel: bool) -> Self {
        self.routing.panel = panel;
        self
    }

    /// Override what `DIDACTUM_ENGINE` asked for (for tests).
    #[doc(hidden)]
    pub fn with_engine_preference(mut self, preference: Option<EngineKind>) -> Self {
        self.routing.preference = preference;
        self
    }

    /// The engine of the managed server that is running.
    pub fn running_engine(&self) -> Option<EngineKind> {
        self.running_kind()
    }

    pub(crate) fn dade_binary(&self) -> Option<DetectedBinary> {
        let config = self.config();
        let found = match &self.routing.dade_override {
            Some(path) => path.is_file().then(|| DetectedBinary {
                path: path.clone(),
                source: "override",
            }),
            // An explicit oMLX binary is a request for exactly that server.
            None if config.binary_override.is_some() => None,
            None => DadeEngine.detect(&config.base_dir),
        }?;
        (!self.is_rejected(&Rejected::new(&found.path))).then_some(found)
    }

    /// `dade` when nothing else was picked, unless `DIDACTUM_ENGINE` asked for oMLX.
    pub(crate) fn fallback_dade(&self) -> Option<DetectedBinary> {
        self.dade_binary()
            .filter(|_| self.routing.preference != Some(EngineKind::Omlx))
    }

    /// Whether the built-in engine can only be `dade`: no oMLX here, and oMLX not asked for.
    /// True even with `dade` missing, since it is the only engine the app ships.
    /// A connected server does not change what runs on this Mac.
    pub fn is_dade_only(&self) -> bool {
        self.routing.preference != Some(EngineKind::Omlx) && self.binary().is_none()
    }

    /// The engine and binary that would serve `model`.
    pub(crate) fn select_engine(
        &self,
        model: Option<&str>,
    ) -> Option<(&'static dyn LocalEngine, DetectedBinary)> {
        let pick = |kind, binary| Some((engine_for_kind(kind), binary));
        let omlx = || pick(EngineKind::Omlx, self.binary()?);
        if self.routing.preference == Some(EngineKind::Omlx) {
            return omlx();
        }
        let Some(dade) = self.dade_binary() else {
            return omlx();
        };
        let dade = pick(EngineKind::Dade, dade);
        if self.routing.preference == Some(EngineKind::Dade) {
            return dade;
        }
        // The panel is not a model folder: only `dade` answers to its name.
        match model.filter(|m| !m.trim().is_empty() && *m != PANEL_MODEL) {
            Some(model) if !self.dade_supports(model) => omlx(),
            _ => dade,
        }
    }

    pub(crate) fn dade_supports(&self, model: &str) -> bool {
        let models_dir = &self.config().models_dir;
        let leaf = model.rsplit('/').next().unwrap_or(model);
        let dir = scan_models_dir(models_dir)
            .into_iter()
            .find(|m| {
                m.id.eq_ignore_ascii_case(model)
                    || m.relative.eq_ignore_ascii_case(model)
                    || m.id.eq_ignore_ascii_case(leaf)
            })
            .map(|m| models_dir.join(m.relative));
        DadeEngine.supports_model(model, dir.as_deref())
    }
}

/// A build Didactum may manage refuses keyless callers and lists models with their
/// load state. Builds without that could serve no `--no-load` model, or serve it to anyone.
pub(crate) async fn check_dade_contract(server: &Server) -> Result<()> {
    let ask = |api_key| async {
        Server {
            base_url: server.base_url.clone(),
            api_key,
        }
        .call_within(Method::GET, "/v1/models/status", None, CONTRACT_TIMEOUT)
        .await
        .map(|(status, _)| status)
    };
    let keyless = ask(None).await?;
    let keyed = ask(server.api_key.clone()).await?;
    if matches!(keyless, 401 | 403) && matches!(keyed, 200 | 503) {
        return Ok(());
    }
    Err(OmlxError::Unavailable(format!(
        "this engine build cannot be managed by Didactum (model status answered HTTP {keyed} with the key, {keyless} without)"
    )))
}
