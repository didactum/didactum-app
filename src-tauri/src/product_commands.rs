//! The commands behind Code mode, the licence and the hardware report.

use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::sync::Arc;

use protocol::{ApiError, ErrorCode, ModelCatalogItem};
use serde_json::{json, Value};

use crate::agents::{self, AgentEnv, Provider};
use crate::gateway::{Resolver, Upstream};
use crate::license::{self, Gate, LicenseStatus};
use crate::state::AppState;

/// What agents are told a model reads at once when its folder does not say.
const DEFAULT_CONTEXT_TOKENS: u32 = 131_072;

fn agent_env(state: &AppState) -> Result<AgentEnv, ApiError> {
    AgentEnv::system(state.data_dir.join("enrollments"))
}

async fn blocking<T: Send + 'static>(
    state: &Arc<AppState>,
    work: impl FnOnce(&AppState) -> Result<T, ApiError> + Send + 'static,
) -> Result<T, ApiError> {
    let state = Arc::clone(state);
    tokio::task::spawn_blocking(move || work(&state))
        .await
        .map_err(|e| ApiError::internal(format!("background task failed: {e}")))?
}

async fn license_status(state: &Arc<AppState>) -> Result<LicenseStatus, ApiError> {
    blocking(state, |s| license::status(&s.machine_db)).await
}

fn catalog(state: &AppState) -> Vec<ModelCatalogItem> {
    state.local_engine.catalog()
}

/// The entry for `model`, by any of the names it goes by.
fn find_model<'a>(catalog: &'a [ModelCatalogItem], model: &str) -> Option<&'a ModelCatalogItem> {
    catalog.iter().find(|m| {
        [Some(&m.id), Some(&m.repo_id), m.local_id.as_ref(), m.local_path.as_ref()]
            .into_iter()
            .flatten()
            .any(|name| name.eq_ignore_ascii_case(model))
    })
}

/// Drop from `models` what the licence does not cover.
fn covered(status: &LicenseStatus, catalog: &[ModelCatalogItem], models: Vec<String>) -> Vec<String> {
    models
        .into_iter()
        .filter(|model| license::check_tier(status, find_model(catalog, model).and_then(|m| m.tier)).is_ok())
        .collect()
}

/// Refuse a model the licence does not cover. Free of work in builds without a licence gate.
pub async fn require_model(state: &Arc<AppState>, model: &str) -> Result<(), ApiError> {
    if !Gate::BUILD.enabled {
        return Ok(());
    }
    let model = model.to_string();
    blocking(state, move |s| {
        let status = license::status(&s.machine_db)?;
        if status.unlocked {
            return Ok(());
        }
        license::check_tier(&status, find_model(&catalog(s), &model).and_then(|m| m.tier))
    })
    .await
}

/* ---------------- the gateway ---------------- */

/// Wakes the local engine and says where it is, for each request an agent makes.
fn resolver(state: &Arc<AppState>) -> Resolver {
    let state = Arc::downgrade(state);
    Arc::new(move || {
        let state = state.upgrade();
        Box::pin(async move {
            let state = state.ok_or("the app is closing")?;
            // Agent traffic is use: a silent update must not restart the app under it.
            state.touch_activity();
            if !state.local_engine.is_serving() {
                state.local_engine.await_ready(crate::commands::LOCAL_ENGINE_READY_WAIT).await;
            }
            let base_url = state
                .local_engine
                .base_url()
                .ok_or("The local model server is not running.")?;
            let model = state.resolve_active_model().ok_or("No local model is downloaded yet.")?;
            require_model(&state, &model).await.map_err(|e| e.message)?;
            // An agent may name any of these, so none may be one the licence does not cover.
            let mut known = state.local_engine.server_models();
            if Gate::BUILD.enabled {
                known = blocking(&state, move |s| {
                    let status = license::status(&s.machine_db)?;
                    Ok(if status.unlocked { known } else { covered(&status, &catalog(s), known) })
                })
                .await
                .map_err(|e| e.message)?;
            }
            Ok(Upstream {
                base_url,
                api_key: state.local_engine.api_key().unwrap_or_default(),
                model,
                known,
                custom_instructions: state.custom_instructions().ok().flatten(),
            })
        }) as Pin<Box<dyn Future<Output = Result<Upstream, String>> + Send>>
    })
}

async fn connected(state: &Arc<AppState>) -> Result<Vec<String>, ApiError> {
    let base_url = state.gateway.base_url();
    blocking(state, move |s| Ok(agents::enrolled_ids(&agent_env(s)?, &base_url))).await
}

/// Whether the port has to be held: an agent may have been pointed at it by hand.
async fn in_use(state: &Arc<AppState>) -> Result<bool, ApiError> {
    let base_url = state.gateway.base_url();
    blocking(state, move |s| Ok(agents::in_use(&agent_env(s)?, &base_url))).await
}

/// What agents are told: this address, and the model the app is on.
fn provider(state: &AppState, base_url: String, model: Option<String>) -> Provider {
    let catalog = catalog(state);
    let entry = model.as_deref().and_then(|m| find_model(&catalog, m));
    let folder = entry.and_then(|m| m.local_path.as_deref()).map(Path::new);
    Provider {
        base_url,
        engine_url: state.local_engine.base_url(),
        context_tokens: folder.and_then(local_engine::model_context_tokens).unwrap_or(DEFAULT_CONTEXT_TOKENS),
        vision: entry.is_some_and(|m| m.supports_vision),
        model_id: model.unwrap_or_default(),
    }
}

/// Listen again after a launch, for agents that are already connected.
pub async fn resume_agent_gateway(state: Arc<AppState>) {
    if !protocol::product::has_mode("code") {
        return;
    }
    if in_use(&state).await.is_ok_and(|used| used) {
        if let Err(error) = state.gateway.start(resolver(&state)).await {
            tracing::warn!(error = %error.message, "connected agents cannot reach the app");
        }
    }
}

/// Tell connected agents which model the app moved to. Their open sessions still name the old
/// one, and the gateway answers those with the new one too.
pub async fn refresh_agents(state: Arc<AppState>) {
    if !state.gateway.is_running().await {
        return;
    }
    let _one_at_a_time = state.agents_lock.lock().await;
    let (base_url, model) = (state.gateway.base_url(), state.resolve_active_model());
    if model.is_none() {
        return;
    }
    let left = blocking(&state, move |s| {
        Ok(agents::refresh_enrolled(&agent_env(s)?, &provider(s, base_url, model)))
    })
    .await;
    match left {
        Ok(left) if left.is_empty() => {}
        Ok(left) => tracing::warn!(agents = ?left, "could not write the new model into every connected agent"),
        Err(error) => tracing::warn!(error = %error.message, "could not update connected agents"),
    }
}

/* ---------------- Code ---------------- */

fn require_code(state: &AppState) -> Result<(), ApiError> {
    if !protocol::product::has_mode("code") {
        return Err(ApiError::not_found("This app has no Code mode."));
    }
    if state.kiosk.is_active() {
        return Err(ApiError::new(ErrorCode::Forbidden, "Unlock Kiosk Mode to use Code."));
    }
    Ok(())
}

pub async fn agents_list(state: &Arc<AppState>) -> Result<Value, ApiError> {
    require_code(state)?;
    let mut problem = None;
    if in_use(state).await? {
        problem = state.gateway.start(resolver(state)).await.err().map(|e| e.message);
    }
    let gateway_url = state.gateway.base_url();
    let base_url = gateway_url.clone();
    let (model, found) = blocking(state, move |s| {
        let model = s.resolve_active_model();
        Ok((model.clone(), agents::detect_coding_agents(&agent_env(s)?, &provider(s, base_url, model))))
    })
    .await?;
    Ok(json!({ "agents": found, "model": model, "gatewayUrl": gateway_url, "problem": problem }))
}

pub async fn agents_enroll(state: &Arc<AppState>, id: String) -> Result<Value, ApiError> {
    require_code(state)?;
    // Counting the connected agents and adding one is a single step.
    let _one_at_a_time = state.agents_lock.lock().await;
    let model = state
        .resolve_active_model()
        .ok_or_else(|| ApiError::unavailable("Download a model first."))?;
    require_model(state, &model).await?;
    let status = license_status(state).await?;
    let others = connected(state).await?.iter().filter(|other| **other != id).count();
    license::check_agents(&status, others)?;
    // Listening first: an agent must never be pointed at a port nobody holds.
    state.gateway.start(resolver(state)).await?;
    let base_url = state.gateway.base_url();
    let agent = blocking(state, move |s| {
        agents::enroll_coding_agent(&agent_env(s)?, &id, &provider(s, base_url, Some(model)))
    })
    .await;
    if agent.is_err() && others == 0 {
        stop_if_unused(state).await;
    }
    crate::commands::to_json(agent?)
}

/// The port is held only while an agent needs it.
async fn stop_if_unused(state: &Arc<AppState>) {
    if in_use(state).await.is_ok_and(|used| !used) {
        state.gateway.stop().await;
    }
}

pub async fn agents_disenroll(state: &Arc<AppState>, id: String) -> Result<Value, ApiError> {
    require_code(state)?;
    let _one_at_a_time = state.agents_lock.lock().await;
    let base_url = state.gateway.base_url();
    let restored = blocking(state, move |s| {
        agents::disenroll_coding_agent(&agent_env(s)?, &id, &base_url)
    })
    .await?;
    stop_if_unused(state).await;
    Ok(json!({ "restored": restored }))
}

pub fn agents_traffic(state: &Arc<AppState>) -> Result<Value, ApiError> {
    require_code(state)?;
    crate::commands::to_json(state.gateway.traffic())
}

/* ---------------- licence and hardware ---------------- */

pub async fn license_get(state: &Arc<AppState>) -> Result<Value, ApiError> {
    crate::commands::to_json(license_status(state).await?)
}

pub async fn license_activate(state: &Arc<AppState>, key: String) -> Result<Value, ApiError> {
    crate::license_server::activate(state, &key).await?;
    license_get(state).await
}

/// Email the keys bought with `email` to that address.
pub async fn license_recover(state: &Arc<AppState>, email: String) -> Result<Value, ApiError> {
    crate::license_server::recover(state, &email).await
}

/// The licence after asking the server about it.
pub async fn license_refresh(state: &Arc<AppState>) -> Result<Value, ApiError> {
    crate::license_server::refresh_now(state).await;
    license_get(state).await
}

pub async fn license_unlink(state: &Arc<AppState>, device: String) -> Result<Value, ApiError> {
    crate::license_server::unlink(state, &device).await?;
    license_get(state).await
}

pub async fn license_portal(state: &Arc<AppState>) -> Result<Value, ApiError> {
    crate::license_server::open_portal(state).await?;
    Ok(Value::Null)
}

/// Take this Mac off the licence.
pub async fn license_deactivate(state: &Arc<AppState>) -> Result<Value, ApiError> {
    crate::license_server::deactivate(state).await?;
    license_get(state).await
}

pub async fn hardware_report(state: &Arc<AppState>) -> Result<Value, ApiError> {
    crate::commands::to_json(crate::hardware_bench::probe(state).await?)
}

pub async fn hardware_tune(state: &Arc<AppState>) -> Result<Value, ApiError> {
    crate::commands::to_json(crate::hardware_bench::tune(state).await?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use protocol::ModelTier;

    #[test]
    fn agents_cannot_name_a_model_the_licence_does_not_cover() {
        let hardware = local_engine::classify_hardware("arm64", "27.0", 64 << 30, None, 0);
        let catalog = local_engine::model_catalog(&hardware, Path::new("/nowhere"));
        let of = |tier| catalog.iter().find(|m| m.tier == Some(tier)).unwrap().repo_id.clone();
        let models = vec![of(ModelTier::Fast), of(ModelTier::Smart), of(ModelTier::Genius), "my-own".into()];
        let free = license::evaluate(
            Gate { enabled: true, public_key_b64: "", prefix: "" },
            None,
            0,
            i64::from(i32::MAX),
            "1.0.0",
        );
        assert_eq!(covered(&free, &catalog, models), [of(ModelTier::Fast), "my-own".into()]);
    }
}
