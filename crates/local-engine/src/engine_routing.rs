//! Whether `dade-server` can serve a model, and proves it honours Didactum's server contract.

use std::path::Path;
use std::time::Duration;

use ::http::Method;

use crate::catalog::scan_models_dir;
use crate::engine::{DadeEngine, DetectedBinary, EngineKind, LocalEngine};
use crate::error::{LocalEngineError, Result};
use crate::http::Server;
use crate::panel::PANEL_MODEL;
use crate::supervisor::LocalEngineSupervisor;

const CONTRACT_TIMEOUT: Duration = Duration::from_secs(5);

impl LocalEngineSupervisor {
    /// Override what `DIDACTUM_PANEL` asked for (for tests).
    #[doc(hidden)]
    pub fn with_panel(mut self, panel: bool) -> Self {
        self.panel = panel;
        self
    }

    /// The engine of the managed server that is running.
    pub fn running_engine(&self) -> Option<EngineKind> {
        self.process_ids().map(|_| EngineKind::Dade)
    }

    /// The server to launch: the configured one, else the copy Didactum ships.
    pub(crate) fn dade_binary(&self) -> Option<DetectedBinary> {
        let config = self.config();
        match &config.binary_override {
            Some(path) => path.is_file().then(|| DetectedBinary {
                path: path.clone(),
                source: "override",
            }),
            None => DadeEngine.detect(&config.base_dir),
        }
    }

    /// The binary that would serve `model`.
    pub(crate) fn engine_for(&self, model: Option<&str>) -> Option<DetectedBinary> {
        // The panel is not a model folder: only `dade` answers to its name.
        let model = model.filter(|m| !m.trim().is_empty() && *m != PANEL_MODEL);
        self.dade_binary()
            .filter(|_| model.is_none_or(|m| self.dade_supports(m)))
    }

    pub(crate) fn dade_supports(&self, model: &str) -> bool {
        let models_dir = &self.config().models_dir;
        let leaf = model.rsplit('/').next().unwrap_or(model);
        // Judge the folder the engine serves under this id: `org/name` itself, or for a bare
        // name the first folder of that name in path order.
        let local = scan_models_dir(models_dir);
        let dir = local
            .iter()
            .find(|m| model.contains('/') && m.relative.eq_ignore_ascii_case(model))
            .or_else(|| {
                local
                    .iter()
                    .filter(|m| m.id.eq_ignore_ascii_case(leaf))
                    .min_by_key(|m| Path::new(&m.relative))
            })
            .map(|m| m.path.clone());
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
    Err(LocalEngineError::Unavailable(format!(
        "this engine build cannot be managed by Didactum (model status answered HTTP {keyed} with the key, {keyless} without)"
    )))
}
