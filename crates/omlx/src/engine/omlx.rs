//! oMLX: the Python engine, and the fallback for models OXIL does not serve yet.

use std::path::Path;

use super::{
    health_fields, DetectedBinary, EngineKind, HealthProbe, LaunchConfig, LaunchSpec, LocalEngine,
};
use crate::installer::{detect_omlx_binary, OMLX_RELEASES_URL};
use crate::supervisor::learner_cache_args;

#[derive(Debug, Clone, Copy, Default)]
pub struct OmlxEngine;

impl LocalEngine for OmlxEngine {
    fn kind(&self) -> EngineKind {
        EngineKind::Omlx
    }

    fn detect(&self, base_dir: &Path) -> Option<DetectedBinary> {
        detect_omlx_binary(base_dir)
    }

    fn launch_spec(&self, cfg: &LaunchConfig) -> LaunchSpec {
        let mut spec = LaunchSpec::new(&cfg.binary);
        spec.args(["serve", "--headless", "--host", &cfg.host, "--port"])
            .arg(cfg.port.to_string())
            .arg("--base-path")
            .arg(&cfg.base_dir)
            .arg("--model-dir")
            .arg(&cfg.models_dir)
            .args(["--memory-guard", "balanced"]);
        if let Some(key) = &cfg.api_key {
            spec.env("OMLX_API_KEY", key);
        }
        spec.env("HF_HUB_DISABLE_XET", "1")
            .env("PYTHONUNBUFFERED", "1");
        // Inherited settings must not redirect the server.
        for name in ["OMLX_HOST", "OMLX_PORT", "OMLX_MODEL_DIR", "OMLX_BASE_PATH"] {
            spec.env_remove(name);
        }
        for name in ["HF_HUB_OFFLINE", "TRANSFORMERS_OFFLINE"] {
            if cfg.offline {
                spec.env(name, "1");
            } else {
                spec.env_remove(name);
            }
        }
        // Qwen4 ships custom modelling code. oMLX reads the consent from the
        // environment; it has no command-line flag for it.
        if cfg.trust_remote_code {
            spec.env("OMLX_TRUST_REMOTE_CODE", "1");
        } else {
            spec.env_remove("OMLX_TRUST_REMOTE_CODE");
        }
        // Cache the Neural Engine compile of Qwen3.5-family vision towers across launches.
        spec.env("OMLX_QWEN35_ANE_COMPILE_CACHE", "1");
        // Use the 16 KiB-aligned F_NOCACHE slab SSD cache backend (faster cold prefix
        // restore and zero Unified Buffer Cache bloat on 16/24 GB MacBook Airs; ignored
        // harmlessly by older oMLX builds).
        spec.env("OMLX_SSD_CACHE_BACKEND", "slab");
        spec.args(learner_cache_args(
            &cfg.serve_help,
            &cfg.base_dir,
            cfg.total_ram_gb,
        ));
        spec
    }

    /// The fallback engine: anything it cannot load it reports itself.
    fn supports_model(&self, _model_id: &str, _model_dir: Option<&Path>) -> bool {
        true
    }

    fn parse_health(&self, status: u16, body: &[u8]) -> HealthProbe {
        let body: serde_json::Value = serde_json::from_slice(body).unwrap_or_default();
        match status {
            200 => health_fields(&body, "default_model"),
            503 if body["status"] == "loading" => HealthProbe::Loading,
            _ => HealthProbe::Down(format!("oMLX health check answered HTTP {status}")),
        }
    }

    fn release_source(&self) -> &'static str {
        OMLX_RELEASES_URL
    }
}
