//! Everything Didactum needs to run Inkling locally through oMLX: hardware probe,
//! model catalog, installer, process supervisor and model downloads.

pub mod bundle;
pub mod catalog;
pub mod discover;
mod download;
pub mod engine;
mod engine_routing;
pub mod error;
pub mod hardware;
pub mod http;
pub mod installer;
pub mod panel;
mod process;
pub mod remote;
pub mod supervisor;

pub use catalog::{
    dual_model_tier, family_label, import_local_model_dir, model_catalog, model_catalog_for_engine,
    model_catalog_with_pressure, model_family, model_short_name, DualModelTier, DUAL_MODEL_TIERS,
};
pub use discover::{
    api_keys_in_home, discover_local_engines, discover_running_omlx, env_configured_server,
    is_loopback_url, local_api_keys, probe_candidates, probe_local_engines, probe_openai_models,
    DiscoveredServer, DiscoveryCandidate, LocalEngine, LocalEngineKind,
};
pub use engine::{DadeEngine, EngineKind, OmlxEngine};
pub use error::{OmlxError, Result};
pub use hardware::{classify_hardware, memory_pressure, probe_hardware, swap_used_mb};
pub use http::{post_json, PostOutcome};
pub use installer::{
    compare_versions, detect_omlx_binary, detect_omlx_version, DetectedBinary, OmlxInstaller,
    ProgressSink,
};
pub use panel::sync_dual_panel;
pub use supervisor::{
    FaultObserver, LogRing, OmlxConfig, OmlxFault, OmlxSupervisor, PickerModel, EXTERNAL_KEY_REJECTED,
    SERVER_KEY_REJECTED,
    LOG_RING_LINES,
};
