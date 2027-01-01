//! Everything Didactum needs to run a model on this Mac: hardware probe, model catalog,
//! engine process supervisor and model downloads. Also connects to model servers elsewhere.

pub mod archive;
pub mod bundle;
pub mod catalog;
pub mod cleanup;
pub mod discover;
mod download;
pub mod engine;
mod engine_routing;
mod engine_update;
pub mod error;
pub mod hardware;
pub mod http;
pub mod panel;
mod process;
mod progress;
pub mod recommend;
pub mod remote;
pub mod supervisor;
mod tiers;

pub use catalog::{
    dual_model_tier, family_label, import_local_model_dir, model_catalog, model_catalog_with_pressure, model_context_tokens, model_family, model_short_name, published_model, DualModelTier, DUAL_MODEL_TIERS,
};
pub use cleanup::{
    delete_all_local_models, delete_local_model, model_ids_match, reclaim_legacy_engines,
    LegacyCleanupReport, ModelCleanupReport,
};
pub use discover::{
    api_keys_in_home, discover_local_engines, discover_external_server, env_configured_server,
    is_loopback_url, local_api_keys, probe_candidates, probe_local_engines, probe_openai_models,
    DiscoveredServer, DiscoveryCandidate, LocalEngine, LocalEngineKind, SERVER_KEY_VARS,
    SERVER_URL_VARS,
};
pub use engine::{DadeEngine, DetectedBinary, EngineKind};
pub use engine_update::{EngineRelease, MAX_ENGINE_ARCHIVE_BYTES};
pub use error::{LocalEngineError, Result};
pub use hardware::{classify_hardware, memory_pressure, probe_hardware, swap_used_mb};
pub use http::{delete_for_json, post_for_json, post_json, PostOutcome};
pub use panel::sync_dual_panel;
pub use progress::ProgressSink;
pub use recommend::{Advice, Pace};
pub use supervisor::{
    FaultObserver, LogRing, LocalEngineConfig, LocalEngineFault, LocalEngineSupervisor, LOG_RING_LINES,
    SERVER_KEY_REJECTED,
};
