//! Choosing between a server someone else runs and Didactum's built-in engine.
//!
//! Picking an on-device model the connected server does not have sets that server aside and
//! runs the model here; picking one only that server has goes back to it. The picker lists
//! both, and says so when nothing here can run a model.

use std::path::Path;
use std::sync::atomic::Ordering as AtomicOrdering;
use std::sync::PoisonError;
use std::time::Duration;

use ::http::Method;
use protocol::{ModelCatalogItem, ModelFit, LocalEngineStatus};

use super::{
    extract_all_status_models, models_dir_has_model, unsupported_model, BackoffCancel,
    LocalEngineSupervisor,
};
use crate::catalog::{
    catalog_entry, clean_model_name, family_label, is_compact_memory_constrained,
    model_catalog_with_pressure, model_family, model_short_name, name_apart, same_model,
    MOST_RAM_GB,
};
use crate::discover::DiscoveredServer;
use crate::engine::{DadeEngine, EngineKind, LocalEngine};
use crate::error::{LocalEngineError, Result};
use crate::http::{self, Server};
use crate::panel::PANEL_MODEL;
use crate::recommend::Pace;
use crate::tiers;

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

/// A picker row in the making.
struct Row {
    item: ModelCatalogItem,
    /// Something here can run this model.
    runs: bool,
    /// A server's model already stands in this row, and whether it is loaded.
    seat: Option<bool>,
}

fn missing_engine(model_id: &str) -> LocalEngineError {
    LocalEngineError::Unavailable(format!(
        concat!("This copy of ", protocol::brand_display!(), " is missing the engine that runs {}. Reinstall ", protocol::brand_display!(), "."),
        model_short_name(model_id)
    ))
}

pub(super) fn engine_name(kind: Option<EngineKind>) -> &'static str {
    match kind {
        Some(EngineKind::Dade) => concat!(protocol::brand_display!(), " Engine"),
        None => "server",
    }
}

impl LocalEngineSupervisor {
    /// The name of whatever serves models now.
    pub(super) fn serving_name(&self) -> &'static str {
        if self.is_external() {
            return engine_name(self.state().external_kind);
        }
        engine_name(Some(EngineKind::Dade))
    }

    /// Whether the built-in engine can run `model_id`.
    pub(super) fn builtin_can_run(&self, model_id: &str) -> bool {
        self.dade_supports(model_id)
    }

    /// Whether `model_id` is on disk here and the installed engine would serve it.
    pub(super) fn can_leave_server_for(&self, model_id: &str) -> bool {
        models_dir_has_model(&self.inner.config.models_dir, model_id)
            && self.engine_for(Some(model_id)).is_some()
    }

    /// Why the connected server's refusal of `model_id` is final.
    pub(super) fn missing_on_server(&self, model_id: &str) -> LocalEngineError {
        let name = engine_name(self.state().external_kind);
        if !models_dir_has_model(&self.inner.config.models_dir, model_id) {
            return LocalEngineError::NotFound(format!(
                "Connected external {name} has no model named {model_id}"
            ));
        }
        if !self.builtin_can_run(model_id) {
            return unsupported_model(model_id);
        }
        missing_engine(model_id)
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

    /// The learner asked to use `model_id` on this Mac. Says why when the connected server does
    /// not have the model and this copy of the app has lost the engine that would run it.
    pub async fn use_model(&self, model_id: &str) -> Result<LocalEngineStatus> {
        let no_engine = self.is_external()
            && self.dade_binary().is_none()
            && models_dir_has_model(&self.inner.config.models_dir, model_id)
            && self.dade_supports(model_id);
        if no_engine {
            let served = match &self.server() {
                Some(server) => Self::resolve_server_model_id(server, model_id).await,
                None => None,
            };
            if served.is_none() {
                return Err(missing_engine(model_id));
            }
        }
        self.set_active_model(model_id).await
    }

    /// What this Mac's speed is judged by.
    pub fn pace(&self) -> Pace {
        let mut pace = self.inner.pace.lock().unwrap_or_else(PoisonError::into_inner).clone();
        let server = self.external_url();
        pace.served.retain(|(at, ..)| Some(at) == server.as_ref());
        pace
    }

    pub fn update_pace(&self, change: impl FnOnce(&mut Pace)) {
        change(&mut self.inner.pace.lock().unwrap_or_else(PoisonError::into_inner));
    }

    /// The catalog and local folders, judged by this Mac's speed.
    pub fn catalog(&self) -> Vec<ModelCatalogItem> {
        let models_dir = &self.inner.config.models_dir;
        model_catalog_with_pressure(&self.inner.hardware, models_dir, None, None, &self.pace())
    }

    /// The picker: the catalog and local folders, plus what the connected (or set-aside)
    /// server has, each tier's pick marked. `vision` answers for a model only a server knows.
    /// A model nothing here can run is left out.
    pub async fn picker_models(
        &self,
        swap_used_mb: Option<u64>,
        memory_pressure: Option<&str>,
        vision: impl Fn(&str) -> bool,
    ) -> Vec<ModelCatalogItem> {
        let status = self.status();
        let external = self.is_external();
        let pace = self.pace();
        let mut models: Vec<Row> = model_catalog_with_pressure(
            &status.hardware,
            &self.inner.config.models_dir,
            swap_used_mb,
            memory_pressure,
            &pace,
        )
        .into_iter()
        .map(|item| Row {
            // A copy on disk is judged by its own folder, whatever else has its name.
            runs: DadeEngine.supports_model(&item.repo_id, item.local_path.as_deref().map(Path::new)),
            item,
            seat: None,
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
        // A model larger than any Mac is listed only by whoever has it.
        let listed = |m: &Row| m.runs && (m.item.installed || m.item.min_ram_gb <= MOST_RAM_GB);
        let mut models: Vec<ModelCatalogItem> =
            models.into_iter().filter(listed).map(|m| m.item).collect();
        let constrained =
            is_compact_memory_constrained(&status.hardware, swap_used_mb, memory_pressure);
        tiers::assign(&status.hardware, &pace, constrained, &mut models, |_| true);
        name_apart(&mut models);
        models
    }

    /// Add one advertised model. `elsewhere` means a server other than the built-in engine
    /// has it.
    fn merge(
        &self,
        models: &mut Vec<Row>,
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
        // The server's id is this card's own: its id, or its folder on disk.
        let holds = |m: &Row| {
            m.item.id.eq_ignore_ascii_case(&server_id)
                || m.item.local_id.as_deref().is_some_and(|id| id.eq_ignore_ascii_case(&server_id))
        };
        let named = models.iter().position(holds).or_else(|| {
            models.iter().position(|m| {
                m.item.repo_id.eq_ignore_ascii_case(&server_id)
                    || leaf(&m.item.repo_id) == leaf(&server_id)
                    || leaf(&m.item.id) == leaf(&server_id)
            })
        });
        // The built-in engine names folders. A folder other than the card's has no card of its
        // own: its `org/name`, or the bare name when the card's copy is a later one.
        let other_folder = |at: usize| {
            let card = &models[at];
            card.item.local_path.is_some()
                && !holds(card)
                && (card.item.id.contains('/')
                    || self.inner.config.models_dir.join(&server_id).is_dir())
        };
        if !elsewhere && named.is_some_and(other_folder) {
            return;
        }
        // A server may name a model its own way (`gemma-4-26b`). The catalog's card takes it
        // first, then a copy on disk.
        let found = named.or_else(|| {
            models
                .iter()
                .enumerate()
                .filter(|(_, m)| {
                    elsewhere
                        && m.seat.is_none()
                        && same_model(&m.item.repo_id, &m.item.display_name, &server_id)
                })
                .min_by_key(|(_, m)| (catalog_entry(&m.item.repo_id).is_none(), !m.item.installed))
                .map(|(at, _)| at)
        });
        // A card on disk keeps its delete key only while the built-in engine has that copy: another
        // server's model is its own, whatever its name, and says nothing of this Mac's speed.
        let remote = elsewhere || found.is_some_and(|at| !holds(&models[at]));
        match found.map(|at| &mut models[at]) {
            Some(row) => {
                // The loaded model keeps its card over another the same server only lists.
                if row.seat == Some(true) && !loaded {
                    return;
                }
                // Set aside, a model that also runs here stays on this Mac.
                if elsewhere && !self.is_external() && self.can_leave_server_for(&row.item.id) {
                    return;
                }
                row.seat = Some(loaded);
                if remote {
                    row.item.local_path = None;
                    row.item.local_id = None;
                }
                row.item.id = server_id;
                row.item.installed = true;
                row.item.fit_label = label;
                if elsewhere {
                    // It runs in that server's memory, not this Mac's.
                    row.runs = true;
                    row.item.short_of_ram = false;
                    row.item.fit = ModelFit::Great;
                }
            }
            None => {
                let family = model_family(&server_id);
                // Two models answering as one stand where this Mac's best single model would.
                let paired = server_id == PANEL_MODEL;
                let ram_gb = self.inner.hardware.total_ram_gb;
                let item = ModelCatalogItem {
                    id: server_id.clone(),
                    display_name: clean_model_name(&server_id),
                    short_name: model_short_name(&server_id),
                    supports_vision: vision(&server_id),
                    repo_id: server_id,
                    family: family.to_string(),
                    family_label: family_label(family).to_string(),
                    size_gb: 0.0,
                    min_ram_gb: 0,
                    recommended_for_host: false,
                    deepest_for_host: false,
                    decode_tok_s: None,
                    estimated_decode_tok_s: None,
                    speed_measured: false,
                    intelligence_grade: crate::recommend::intelligence_of(paired.then(|| tiers::recommended_tier(ram_gb))),
                    speed_grade: 0,
                    is_fast_badge: false,
                    tiny_for_host: false,
                    short_of_ram: false,
                    fit_label: label,
                    fit: ModelFit::Great,
                    tier: paired.then(|| tiers::recommended_tier(ram_gb)),
                    tier_picks: Vec::new(),
                    installed: true,
                    local_path: None,
                    local_id: None,
                };
                models.insert(0, Row { item, runs: true, seat: Some(loaded) });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::supervisor::LocalEngineConfig;

    #[test]
    fn two_callers_detaching_at_once_keep_what_the_server_was() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = LocalEngineConfig::new(dir.path(), dir.path().join("models"));
        config.external_base_url = Some("http://127.0.0.1:9".into());
        let supervisor = LocalEngineSupervisor::new(config);
        {
            let mut state = supervisor.state();
            state.external_kind = Some(EngineKind::Dade);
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
        assert_eq!(server.engine, Some(EngineKind::Dade));
        assert_eq!(server.version.as_deref(), Some("0.2.3"));
    }
}
