//! `dade`: Didactum's own engine, shipped signed inside the app bundle. Nothing is downloaded.

use std::path::{Path, PathBuf};

use super::{
    executable, health_fields, DetectedBinary, HealthProbe, LaunchConfig, LaunchSpec, LocalEngine,
};
use crate::catalog::{is_qwen_3_5, native_mistral, NATIVE_MISTRAL_TYPE};
use crate::engine_update::updated_engine;

const DADE_SERVER: &str = "dade-server";

/// The `config.json` `model_type`s `dade-server`'s loader takes.
const MODEL_TYPES: [&str; 21] = [
    "inkling2_loop",
    "qwen2",
    "qwen3",
    "qwen3_5",
    "qwen3_5_text",
    "qwen3_vl",
    "qwen3_vl_text",
    "qwen4_moe",
    "qwen4_moe_text",
    "llama",
    "gemma2",
    "gemma3",
    "gemma3_text",
    "gemma4",
    "gemma4_text",
    "mistral",
    "mistral_large5",
    "muse_glimmer",
    "muse_glimmer_text",
    "ouro",
    "deepseek_v41",
];

#[derive(Debug, Clone, Copy, Default)]
pub struct DadeEngine;

impl LocalEngine for DadeEngine {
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
        // Capture and validation slow the engine down and can write what it computes to disk.
        spec.env_remove("MTL_CAPTURE_ENABLED")
            .env_remove("MTL_DEBUG_LAYER")
            .env_remove("MTL_SHADER_VALIDATION");
        if cfg.safe_mode {
            spec.arg("--no-dflash").env("DADE_NO_METAL4_NAX", "1");
        }
        match &cfg.api_key {
            Some(key) => spec.env("DADE_API_KEY", key),
            None => spec.env_remove("DADE_API_KEY"),
        };
        spec
    }

    /// The folder's own files decide when they name an architecture; otherwise the model's
    /// name does.
    fn supports_model(&self, model_id: &str, model_dir: Option<&Path>) -> bool {
        match model_dir.and_then(declared_type) {
            Some((kind, loadable)) => loadable && MODEL_TYPES.contains(&kind.as_str()),
            None => supports_name(model_id),
        }
    }

    /// `dade` names the model `loaded_model`; other servers may name a `default_model`.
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

fn read_json(path: &Path) -> Option<serde_json::Value> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

/// The architecture the folder declares, and whether its settings are ones `dade` loads.
/// A drafter is not a servable model.
fn declared_type(dir: &Path) -> Option<(String, bool)> {
    let Some(config) = read_json(&dir.join("config.json")) else {
        return native_mistral(dir).map(|_| (NATIVE_MISTRAL_TYPE.into(), true));
    };
    if config.get("dflash_config").is_some() {
        return Some(("dflash".into(), false));
    }
    let text = config
        .get("text_config")
        .filter(|v| v.is_object())
        .unwrap_or(&config);
    let kind = config["model_type"]
        .as_str()
        .or_else(|| text["model_type"].as_str())?
        .to_ascii_lowercase();
    let loadable = match &*kind {
        "inkling2_loop" => loadable_inkling(dir),
        gemma if gemma.starts_with("gemma4") => loadable_gemma4(text),
        _ => true,
    };
    Some((kind, loadable))
}

/// `dade` knows the published tensor names. The oQ builds rename them (`model.embed.weight`).
fn loadable_inkling(dir: &Path) -> bool {
    let index = read_json(&dir.join("model.safetensors.index.json"));
    index.is_none_or(|index| index["weight_map"].get("model.embed.weight").is_none())
}

/// `dade`'s `Gemma4Config::parse` guards: only the routed-expert layout loads.
fn loadable_gemma4(text: &serde_json::Value) -> bool {
    let flag = |key: &str| text[key].as_bool().unwrap_or(false);
    let zero = |key: &str| text[key].as_u64().unwrap_or(0) == 0;
    flag("enable_moe_block")
        && zero("hidden_size_per_layer_input")
        && zero("num_kv_shared_layers")
        && !flag("use_double_wide_mlp")
        && !flag("attention_bias")
        && text["use_bidirectional_attention"].as_str() != Some("all")
}

fn supports_name(model_id: &str) -> bool {
    let leaf = model_id.rsplit('/').next().unwrap_or(model_id);
    let lower = leaf.to_ascii_lowercase().replace(' ', "-");
    if MODEL_TYPES.contains(&lower.as_str()) && !lower.starts_with("gemma4") {
        return true;
    }
    let name: String = lower.chars().filter(|c| *c != '-').collect();
    if name.contains("gemma4") {
        // Only the routed-expert size loads.
        return name.contains("26b") || name.contains("a4b");
    }
    if name.contains("inkling2") {
        return !lower.split(['-', '_']).any(|part| part.starts_with("oq"));
    }
    // `Qwen3-5` and `Qwen35` are 3.5 too, which only the hyphenated name can tell from a size.
    if is_qwen_3_5(&lower) {
        // Its sizes with experts (`35B-A3B`) are an architecture of their own.
        return !lower.split(['-', '_']).any(|part| {
            let active = part.strip_prefix('a').and_then(|rest| rest.strip_suffix('b'));
            active.is_some_and(|n| n.parse::<f64>().is_ok())
        });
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
        "mistral",
        "nemochonk",
        "glimmer",
        "qwen3",
        "qwen2",
        "llama",
        "gemma2",
        "gemma3",
        "ouro",
        "deepseekv41",
        "deepseekv4.1",
        "deepseek_v41",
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
    explicit
        .and_then(|path| found(path, "dade-override"))
        .or_else(|| found(updated_engine(base_dir)?, "dade-updated"))
        .or_else(|| at(exe_dir.map(Path::to_path_buf), "dade-vendored"))
        .or_else(|| at(Some(base_dir.join("bin")), "dade-managed"))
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
    fn the_override_wins_then_the_sidecar_then_managed_then_user_builds() {
        use std::os::unix::fs::PermissionsExt;

        let root = tempfile::tempdir().unwrap();
        let r = |p: &str| root.path().join(p);
        let dirs = [
            r("env"),
            r("App/MacOS"),
            r("base/bin"),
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
                Some(&dirs[1]),
                Some(dirs[0].join(DADE_SERVER)),
                Some(&r("home")),
                &dirs[4..],
            )
        };
        let sources = [
            "dade-override",
            "dade-vendored",
            "dade-managed",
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
