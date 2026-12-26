//! `dade`: Didactum's own engine, shipped signed inside the app bundle. Nothing is downloaded.

use std::path::{Path, PathBuf};

use super::{
    health_fields, DetectedBinary, EngineKind, HealthProbe, LaunchConfig, LaunchSpec, LocalEngine,
};
use crate::catalog::is_qwen_3_5;
use crate::installer::executable;

const DADE_SERVER: &str = "dade-server";

/// `config.json` `model_type`s `dade` takes.
const MODEL_TYPES: [&str; 23] = [
    "gemma4",
    "gemma4_text",
    "inkling2",
    "qwen3_5",
    "qwen3_5_text",
    "qwen3_vl",
    "qwen3_vl_text",
    "qwen4",
    "qwen4_moe",
    "qwen4_moe_text",
    "mistral5",
    "mistral_large5",
    "muse_glimmer",
    "muse_glimmer_text",
    "llama",
    "qwen2",
    "qwen3",
    "gemma2",
    "gemma3",
    "gemma3_text",
    "mistral",
    "phi3",
    "phi4",
];

/// Gemma 4 sizes without the routed-expert block, which `dade`'s loader refuses.
const DENSE_GEMMA4: [&str; 4] = ["e2b", "e4b", "12b", "31b"];

#[derive(Debug, Clone, Copy, Default)]
pub struct DadeEngine;

impl LocalEngine for DadeEngine {
    fn kind(&self) -> EngineKind {
        EngineKind::Dade
    }

    fn detect(&self, base_dir: &Path) -> Option<DetectedBinary> {
        let exe = std::env::current_exe().ok();
        let search: Vec<PathBuf> = std::env::var_os("PATH")
            .map(|p| std::env::split_paths(&p).collect())
            .unwrap_or_default();
        detect_in(
            base_dir,
            exe.as_deref().and_then(Path::parent),
            std::env::var_os("DADE_SERVER_BIN").map(PathBuf::from),
            dirs::home_dir().as_deref(),
            &search,
        )
    }

    fn launch_spec(&self, cfg: &LaunchConfig) -> LaunchSpec {
        let mut spec = LaunchSpec::new(&cfg.binary);
        spec.args(["--host", &cfg.host, "--port"])
            .arg(cfg.port.to_string())
            .args(["--kv-quant", "tq4", "--vision", "auto", "--no-ssd-cache"])
            .arg("--model-dir");
        match &cfg.panel_dir {
            // A panel loads its members at startup.
            Some(panel) => spec.arg(panel),
            None => spec.arg(&cfg.models_dir).arg("--no-load"),
        };
        // `dade` reads a `DADE_X` only when `OXIL_X` is unset, so an inherited one must go.
        spec.env_remove("OXIL_BINARY_ARCHIVE_MAX_MB")
            .env("DADE_BINARY_ARCHIVE_MAX_MB", "256")
            .env_remove("OXIL_API_KEY");
        match &cfg.api_key {
            Some(key) => spec.env("DADE_API_KEY", key),
            None => spec.env_remove("DADE_API_KEY"),
        };
        spec
    }

    /// `config.json` decides when it names a `model_type`; otherwise the model's name does.
    fn supports_model(&self, model_id: &str, model_dir: Option<&Path>) -> bool {
        match model_dir.and_then(declared_type) {
            Some((kind, routed)) => {
                MODEL_TYPES.contains(&kind.as_str()) && (routed || !kind.starts_with("gemma4"))
            }
            None => supports_name(model_id),
        }
    }

    /// `dade` names the model `loaded_model`; an oMLX-shaped answer is read too.
    fn parse_health(&self, status: u16, body: &[u8]) -> HealthProbe {
        let body: serde_json::Value = serde_json::from_slice(body).unwrap_or_default();
        match status {
            200 | 503 if body["status"] == "loading" => HealthProbe::Loading,
            200 if body.get("loaded_model").is_some() => health_fields(&body, "loaded_model"),
            200 => health_fields(&body, "default_model"),
            _ => HealthProbe::Down(format!("engine health check answered HTTP {status}")),
        }
    }
}

/// The `model_type` of the folder's `config.json`, and whether it has a routed-expert block;
/// a drafter is not a servable model.
fn declared_type(dir: &Path) -> Option<(String, bool)> {
    let raw = std::fs::read(dir.join("config.json")).ok()?;
    let config: serde_json::Value = serde_json::from_slice(&raw).ok()?;
    if config.get("dflash_config").is_some() {
        return Some(("dflash".into(), false));
    }
    let text = config.get("text_config").unwrap_or(&config);
    let routed = text["enable_moe_block"].as_bool().unwrap_or(false);
    let kind = config["model_type"]
        .as_str()
        .or_else(|| config["text_config"]["model_type"].as_str())?;
    Some((kind.to_ascii_lowercase(), routed))
}

fn supports_name(model_id: &str) -> bool {
    let leaf = model_id.rsplit('/').next().unwrap_or(model_id);
    let lower = leaf.to_ascii_lowercase().replace(' ', "-");
    if MODEL_TYPES.contains(&lower.as_str()) {
        return true;
    }
    let name: String = lower.chars().filter(|c| !matches!(c, '-' | ' ')).collect();
    if name.contains("gemma4") {
        return !DENSE_GEMMA4.iter().any(|size| name.contains(size));
    }
    // `Qwen3-5` and `Qwen35` are 3.5 too, which only the hyphenated name can tell from a size.
    if is_qwen_3_5(&lower) {
        return true;
    }
    // Any other point or underscore release (`qwen3_8`) is a different architecture.
    let point_release = name.match_indices("qwen3").any(|(at, m)| {
        let mut rest = name[at + m.len()..].chars();
        matches!(rest.next(), Some('.' | '_')) && rest.next().is_some_and(|c| c.is_ascii_digit())
    });
    if point_release {
        return false;
    }
    [
        "qwen4",
        "mistral5",
        "nemochonk",
        "glimmer",
        "qwen3",
        "qwen2",
        "llama",
        "gemma2",
        "gemma3",
    ]
    .iter()
    .any(|family| name.contains(family))
}

fn detect_in(
    base_dir: &Path,
    exe_dir: Option<&Path>,
    explicit: Option<PathBuf>,
    home: Option<&Path>,
    search: &[PathBuf],
) -> Option<DetectedBinary> {
    let found = |path: PathBuf, source| {
        Some(DetectedBinary {
            path: executable(path)?,
            source,
        })
    };
    let at = |dir: Option<PathBuf>, source| found(dir?.join(DADE_SERVER), source);
    at(exe_dir.map(Path::to_path_buf), "dade-vendored")
        .or_else(|| at(Some(base_dir.join("bin")), "dade-managed"))
        .or_else(|| found(explicit?, "dade-override"))
        .or_else(|| at(home.map(|h| h.join(".local/bin")), "dade-user"))
        .or_else(|| {
            search
                .iter()
                .find_map(|dir| at(Some(dir.clone()), "dade-path"))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_sidecar_beside_the_app_wins_then_managed_then_developer_builds() {
        use std::os::unix::fs::PermissionsExt;

        let root = tempfile::tempdir().unwrap();
        let r = |p: &str| root.path().join(p);
        let dirs = [
            r("App/MacOS"),
            r("base/bin"),
            r("env"),
            r("home/.local/bin"),
            r("path"),
        ];
        for dir in &dirs {
            std::fs::create_dir_all(dir).unwrap();
            let binary = dir.join(DADE_SERVER);
            std::fs::write(&binary, "#!/bin/sh\n").unwrap();
            std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let find = || {
            detect_in(
                &r("base"),
                Some(&dirs[0]),
                Some(dirs[2].join(DADE_SERVER)),
                Some(&r("home")),
                &dirs[4..],
            )
        };
        let sources = [
            "dade-vendored",
            "dade-managed",
            "dade-override",
            "dade-user",
            "dade-path",
        ];
        for (dir, source) in dirs.iter().zip(sources) {
            let found = find().unwrap();
            assert_eq!((found.source, found.path), (source, dir.join(DADE_SERVER)));
            std::fs::remove_file(dir.join(DADE_SERVER)).unwrap();
        }
        assert_eq!(find(), None);
    }
}
