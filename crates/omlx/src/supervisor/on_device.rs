//! Choosing between a server someone else runs and Didactum's built-in engine.
//!
//! Picking an on-device model the connected server does not have sets that server aside and
//! runs the model here; picking one only that server has goes back to it. The picker lists
//! both, and says so when nothing here can run a model.

use std::sync::atomic::Ordering as AtomicOrdering;
use std::time::Duration;

use ::http::Method;
use protocol::{ModelCatalogItem, OmlxStatus};

use super::{extract_all_status_models, models_dir_has_model, BackoffCancel, OmlxSupervisor};
use crate::catalog::{family_label, model_catalog_for_engine, model_family, model_short_name};
use crate::discover::DiscoveredServer;
use crate::engine::EngineKind;
use crate::error::{OmlxError, Result};
use crate::http::{self, Server};
use crate::installer::ProgressSink;
use crate::oxil_installer::OxilInstaller;

const SET_ASIDE_TIMEOUT: Duration = Duration::from_secs(2);
/// Holds the on-device model the learner chose over a connected server, across launches.
const CHOICE_FILE: &str = "on-device-model";

/// A server set aside for the built-in engine.
#[derive(Debug, Clone)]
pub(super) struct Detached {
    server: DiscoveredServer,
    /// It came from configuration rather than discovery.
    configured: bool,
}

/// A picker row.
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PickerModel {
    #[serde(flatten)]
    pub item: ModelCatalogItem,
    /// The engine that must be installed before this model can run.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub needs_engine: Option<&'static str>,
}

pub(super) fn engine_name(kind: Option<EngineKind>) -> &'static str {
    match kind {
        Some(EngineKind::Oxil) => "OXIL",
        Some(EngineKind::Omlx) => "oMLX",
        None => "server",
    }
}

impl OmlxSupervisor {
    /// The name of whatever serves models now.
    pub(super) fn serving_name(&self) -> &'static str {
        if self.is_external() {
            return engine_name(self.state().external_kind);
        }
        let model = self.state().active_model.clone();
        engine_name(self.running_kind().or_else(|| {
            self.select_engine(model.as_deref())
                .map(|(engine, _)| engine.kind())
        }))
    }

    /// Whether the built-in engines, installed or installable by Didactum, can run `model_id`.
    pub(super) fn builtin_can_run(&self, model_id: &str) -> bool {
        self.routing.preference == Some(EngineKind::Omlx)
            || self.binary().is_some()
            || self.oxil_supports(model_id)
    }

    /// Whether `model_id` is on disk here and an installed engine would serve it.
    pub(super) fn can_leave_server_for(&self, model_id: &str) -> bool {
        models_dir_has_model(&self.inner.config.models_dir, model_id)
            && self.select_engine(Some(model_id)).is_some()
    }

    /// Why the connected server's refusal of `model_id` is final.
    pub(super) fn missing_on_server(&self, model_id: &str) -> OmlxError {
        let kind = self.state().external_kind;
        let name = engine_name(kind);
        let models_dir = &self.inner.config.models_dir;
        if !models_dir_has_model(models_dir, model_id) {
            return OmlxError::NotFound(format!(
                "Connected external {name} has no model named {model_id}"
            ));
        }
        // Only another oMLX can be pointed at the folder and load what is in it.
        if kind == Some(EngineKind::Omlx) {
            return OmlxError::NotFound(format!(
                "Connected external oMLX has no model named {model_id}. Weights are in Didactum's folder ({}); add that folder to your external oMLX model paths.",
                models_dir.display()
            ));
        }
        if !self.builtin_can_run(model_id) {
            return super::needs_omlx(model_id);
        }
        OmlxError::Unavailable(format!(
            "{} runs on OXIL, which is not installed on this Mac",
            model_short_name(model_id)
        ))
    }

    /// Stop using the connected server, so the built-in engine takes over. Nothing on that
    /// server is stopped or unloaded.
    pub(super) fn detach_server(&self) {
        let Some(base_url) = self.external_url() else {
            return;
        };
        let configured = self.configured_external_url().is_some();
        self.signal_pending_heal_backoff(BackoffCancel::Abort);
        let mut state = self.state();
        // Another caller set it aside while this one waited; its record holds what the server was.
        if configured && self.inner.config_detached.load(AtomicOrdering::SeqCst) {
            return;
        }
        let server = if configured {
            let config = &self.inner.config;
            DiscoveredServer {
                base_url,
                api_key: config.external_api_key.clone(),
                source: config
                    .external_source
                    .clone()
                    .unwrap_or_else(|| "external".into()),
                version: state.external_version.clone(),
                engine: state.external_kind,
            }
        } else {
            match state.discovered.take() {
                Some(server) => server,
                None => return,
            }
        };
        if configured {
            self.inner
                .config_detached
                .store(true, AtomicOrdering::SeqCst);
        }
        state.detached = Some(Detached { server, configured });
        state.prefer_managed = true;
        // A probe of that server still in flight must not write back.
        state.generation += 1;
        state.external_version = None;
        state.external_kind = None;
        state.clear_server();
        state.last_error = None;
    }

    /// Stop the built-in engine and go back to the server that was set aside.
    pub(super) async fn reattach_server(&self) {
        let _lifecycle = self.inner.lifecycle.lock().await;
        if self.state().detached.is_none() {
            return;
        }
        if let Err(error) = self.terminate().await {
            tracing::warn!(%error, "could not stop the built-in engine");
        }
        let mut state = self.state();
        let Some(detached) = state.detached.take() else {
            return;
        };
        state.prefer_managed = false;
        state.generation += 1;
        state.last_error = None;
        state.external_version = detached.server.version.clone();
        state.external_kind = detached.server.engine;
        if detached.configured {
            self.inner
                .config_detached
                .store(false, AtomicOrdering::SeqCst);
        } else {
            state.discovered = Some(detached.server);
        }
    }

    /// What the set-aside server serves; empty when there is none or it does not answer.
    async fn set_aside_models(&self) -> Vec<String> {
        let (server, offline) = {
            let state = self.state();
            let Some(detached) = &state.detached else {
                return Vec::new();
            };
            let server = Server {
                base_url: detached.server.base_url.clone(),
                api_key: state
                    .user_api_key
                    .clone()
                    .or_else(|| detached.server.api_key.clone()),
            };
            (server, state.offline_mode)
        };
        if offline && !http::is_loopback_url(&server.base_url) {
            return Vec::new();
        }
        let get = |path| server.call_within(Method::GET, path, None, SET_ASIDE_TIMEOUT);
        if let Ok((200, value)) = get("/v1/models/status").await {
            let ids = extract_all_status_models(&value);
            if !ids.is_empty() {
                return ids;
            }
        }
        match get("/v1/models").await {
            Ok((200, value)) => value["data"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|m| m["id"].as_str().map(str::to_string))
                .collect(),
            _ => Vec::new(),
        }
    }

    /// Whether only the set-aside server can serve `model_id`.
    pub(super) async fn only_set_aside_serves(&self, model_id: &str) -> bool {
        !self.can_leave_server_for(model_id)
            && super::match_server_model_id(&self.set_aside_models().await, model_id).is_some()
    }

    fn choice_file(&self) -> std::path::PathBuf {
        self.inner.config.base_dir.join(CHOICE_FILE)
    }

    /// Record, after a switch to `model_id` worked, whether the learner is on-device by choice.
    pub(super) fn remember_choice(&self, model_id: &str) {
        let file = self.choice_file();
        let chose_here = self.state().detached.is_some() || file.is_file();
        let result = if self.is_external() || !chose_here {
            std::fs::remove_file(file)
        } else {
            std::fs::create_dir_all(&self.inner.config.base_dir)
                .and_then(|()| std::fs::write(file, model_id))
        };
        if let Err(error) = result.or_else(|e| match e.kind() {
            std::io::ErrorKind::NotFound => Ok(()),
            _ => Err(e),
        }) {
            tracing::warn!(%error, "could not save the on-device choice");
        }
    }

    /// Whether the remembered model is the one chosen on-device and can still run here.
    pub(super) fn chose_on_device(&self) -> bool {
        let Some(model) = self.state().active_model.clone() else {
            return false;
        };
        std::fs::read_to_string(self.choice_file()).is_ok_and(|chosen| chosen == model)
            && self.can_leave_server_for(&model)
    }

    /// The learner asked to use `model_id` on this Mac. Installs OXIL first when the connected
    /// server does not have the model and no built-in engine is here to run it.
    pub async fn use_model(
        &self,
        model_id: &str,
        installer: &OxilInstaller,
        progress: ProgressSink,
    ) -> Result<OmlxStatus> {
        let no_engine = self.is_external()
            && self.routing.preference != Some(EngineKind::Omlx)
            && self.binary().is_none()
            && self.oxil_binary().is_none()
            && models_dir_has_model(&self.inner.config.models_dir, model_id)
            && self.oxil_supports(model_id);
        if no_engine {
            let server = self.server();
            let served = match &server {
                Some(server) => Self::resolve_server_model_id(server, model_id).await,
                None => None,
            };
            if served.is_none() {
                if self.state().offline_mode {
                    return Err(OmlxError::Unavailable(format!(
                        "{} runs on OXIL, which is not installed. Turn off Strict Offline Mode so Didactum can download it, then choose Use again.",
                        model_short_name(model_id)
                    )));
                }
                installer.install(progress).await?;
            }
        }
        self.set_active_model(model_id).await
    }

    /// The picker: the catalog and local folders, plus what the connected (or set-aside)
    /// server has. `vision` answers for a model only a server knows. Models nothing here can
    /// run come last.
    pub async fn picker_models(
        &self,
        swap_used_mb: Option<u64>,
        memory_pressure: Option<&str>,
        vision: impl Fn(&str) -> bool,
    ) -> Vec<PickerModel> {
        let status = self.status();
        let external = self.is_external();
        // Another oMLX fetches its own copy of what only oMLX can run. An unidentified server
        // may be anything, so it has to prove it is oMLX first.
        let server_downloads = external && self.state().external_kind == Some(EngineKind::Omlx);
        let mut models: Vec<PickerModel> = model_catalog_for_engine(
            &status.hardware,
            &self.inner.config.models_dir,
            swap_used_mb,
            memory_pressure,
            self.is_oxil_only(),
        )
        .into_iter()
        .map(|mut item| {
            let runs = self.builtin_can_run(&item.repo_id);
            if !runs && server_downloads {
                item.installed = false;
                item.local_path = None;
            }
            PickerModel {
                item,
                needs_engine: (!runs && !server_downloads).then_some("oMLX"),
            }
        })
        .collect();

        let mut advertised: Vec<(String, bool)> = status
            .loaded_models
            .iter()
            .map(|id| (id.clone(), true))
            .collect();
        for id in self.server_models() {
            if !advertised.iter().any(|(existing, _)| existing == &id) {
                advertised.push((id, false));
            }
        }
        let set_aside = self.set_aside_models().await;
        if !set_aside.is_empty() {
            let kind = self.state().detached.as_ref().and_then(|d| d.server.engine);
            for id in set_aside {
                if !advertised.iter().any(|(existing, _)| existing == &id) {
                    self.merge(&mut models, id, engine_name(kind), false, true, &vision);
                }
            }
        }
        let name = self.serving_name();
        for (id, loaded) in advertised {
            // A managed engine lists every folder it sees, runnable or not.
            self.merge(&mut models, id, name, loaded, external, &vision);
        }
        models.sort_by_key(|m| m.needs_engine.is_some());
        models
    }

    /// Add one advertised model. `elsewhere` means a server other than the built-in engine
    /// has it.
    fn merge(
        &self,
        models: &mut Vec<PickerModel>,
        server_id: String,
        name: &str,
        loaded: bool,
        elsewhere: bool,
        vision: &impl Fn(&str) -> bool,
    ) {
        let name = if name == "server" {
            "local server"
        } else {
            name
        };
        let label = if loaded {
            format!("Loaded & ready on {name}")
        } else {
            format!("Ready on {name}")
        };
        let leaf = |id: &str| id.rsplit('/').next().unwrap_or(id).to_ascii_lowercase();
        let found = models.iter_mut().find(|m| {
            m.item.id.eq_ignore_ascii_case(&server_id)
                || m.item.repo_id.eq_ignore_ascii_case(&server_id)
                || leaf(&m.item.repo_id) == leaf(&server_id)
        });
        match found {
            Some(row) => {
                // Set aside, a model that also runs here stays on this Mac.
                if elsewhere && !self.is_external() && self.can_leave_server_for(&row.item.id) {
                    return;
                }
                row.item.id = server_id;
                row.item.installed = true;
                row.item.fit_label = label;
                if elsewhere {
                    row.needs_engine = None;
                }
            }
            None => {
                let family = model_family(&server_id);
                models.insert(
                    0,
                    PickerModel {
                        item: ModelCatalogItem {
                            id: server_id.clone(),
                            display_name: server_id.clone(),
                            short_name: model_short_name(&server_id),
                            supports_vision: vision(&server_id),
                            repo_id: server_id,
                            family: family.to_string(),
                            family_label: family_label(family).to_string(),
                            size_gb: 0.0,
                            min_ram_gb: 0,
                            recommended_for_host: family != "mlx",
                            short_of_ram: false,
                            fit_label: label,
                            installed: true,
                            local_path: None,
                        },
                        needs_engine: None,
                    },
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::PoisonError;

    use super::*;
    use crate::supervisor::OmlxConfig;

    #[test]
    fn two_callers_detaching_at_once_keep_what_the_server_was() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = OmlxConfig::new(dir.path(), dir.path().join("models"));
        config.external_base_url = Some("http://127.0.0.1:9".into());
        let supervisor = OmlxSupervisor::new(config);
        {
            let mut state = supervisor.state();
            state.external_kind = Some(EngineKind::Oxil);
            state.external_version = Some("0.2.3".into());
        }

        std::thread::scope(|scope| {
            // Holds both callers after they have seen the server and before either takes it.
            let gate = supervisor
                .inner
                .heal
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            for _ in 0..2 {
                scope.spawn(|| supervisor.detach_server());
            }
            std::thread::sleep(Duration::from_millis(200));
            drop(gate);
        });

        let state = supervisor.state();
        let server = &state.detached.as_ref().expect("set aside").server;
        assert_eq!(server.engine, Some(EngineKind::Oxil));
        assert_eq!(server.version.as_deref(), Some("0.2.3"));
    }
}
