//! OXIL (`masterfasa/oxil`): the native Rust/Metal engine.

use std::path::{Path, PathBuf};

use super::{
    health_fields, DetectedBinary, EngineKind, HealthProbe, LaunchConfig, LaunchSpec, LocalEngine,
};
use crate::catalog::is_qwen_3_5;
use crate::installer::executable;

pub const OXIL_RELEASES_URL: &str = "https://api.github.com/repos/masterfasa/oxil/releases/latest";
pub(crate) const OXIL_SERVER: &str = "oxil-server";
/// Beside a managed `oxil-server`: the release tag it was installed from.
pub(crate) const OXIL_VERSION_FILE: &str = ".oxil-version";

/// The release a Didactum-installed `binary` came from. Nothing is run to find out.
/// `None` once the binary no longer has the size and modification time it was recorded with.
pub(crate) fn detect_oxil_version(binary: &Path) -> Option<String> {
    let record = std::fs::read_to_string(binary.with_file_name(OXIL_VERSION_FILE)).ok()?;
    let (version, stamp) = record.split_once('\n')?;
    let current = binary_stamp(binary).ok()?;
    Some(version.trim().to_string()).filter(|v| !v.is_empty() && stamp.trim() == current)
}

/// Record that `binary`, as it is now, came from release `version`. Written aside and renamed
/// so a reader never sees half a record.
pub(crate) fn write_oxil_version(binary: &Path, version: &str) -> std::io::Result<()> {
    let record = format!("{version}\n{}\n", binary_stamp(binary)?);
    let file = binary.with_file_name(OXIL_VERSION_FILE);
    let temp = binary.with_file_name(format!("{OXIL_VERSION_FILE}.tmp"));
    std::fs::write(&temp, record)?;
    std::fs::rename(&temp, &file)
}

/// Size and modification time, enough to tell that a binary was replaced.
fn binary_stamp(binary: &Path) -> std::io::Result<String> {
    let meta = std::fs::metadata(binary)?;
    let modified = meta
        .modified()?
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(std::io::Error::other)?;
    Ok(format!("{} {}", meta.len(), modified.as_nanos()))
}

/// `config.json` `model_type`s OXIL has kernels for.
const MODEL_TYPES: [&str; 18] = [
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
];

#[derive(Debug, Clone, Copy, Default)]
pub struct OxilEngine;

impl LocalEngine for OxilEngine {
    fn kind(&self) -> EngineKind {
        EngineKind::Oxil
    }

    fn detect(&self, base_dir: &Path) -> Option<DetectedBinary> {
        let exe = std::env::current_exe().ok();
        let search: Vec<PathBuf> = std::env::var_os("PATH")
            .map(|p| std::env::split_paths(&p).collect())
            .unwrap_or_default();
        detect_in(
            base_dir,
            exe.as_deref().and_then(Path::parent),
            dirs::home_dir().as_deref(),
            Path::new("/opt/homebrew/bin"),
            &search,
        )
    }

    fn launch_spec(&self, cfg: &LaunchConfig) -> LaunchSpec {
        let mut spec = LaunchSpec::new(&cfg.binary);
        spec.args(["--host", &cfg.host, "--port"])
            .arg(cfg.port.to_string())
            .arg("--model-dir")
            .arg(&cfg.models_dir)
            .args(["--kv-quant", "tq4", "--vision", "auto", "--ssd-cache-dir"])
            // Apart from oMLX's cache: the two on-disk formats differ.
            .arg(cfg.base_dir.join("cache/oxil"))
            .args(["--ssd-max-gb", "20", "--no-load"]);
        // Spare the SSD: write only on eviction, only long prefixes, within a daily budget.
        spec.env("OXIL_SSD_POLICY", "eviction")
            .env("OXIL_SSD_MIN_TOKENS", "16384")
            .env("OXIL_SSD_WRITE_BUDGET_GB_DAY", "8");
        match &cfg.api_key {
            Some(key) => spec.env("OXIL_API_KEY", key),
            None => spec.env_remove("OXIL_API_KEY"),
        };
        spec
    }

    /// `config.json` decides when it names a `model_type`; otherwise the model's name does.
    fn supports_model(&self, model_id: &str, model_dir: Option<&Path>) -> bool {
        match model_dir.and_then(declared_type) {
            Some(kind) => MODEL_TYPES.contains(&kind.as_str()),
            None => supports_name(model_id),
        }
    }

    /// OXIL names the model `loaded_model`; an oMLX-shaped answer is read too.
    fn parse_health(&self, status: u16, body: &[u8]) -> HealthProbe {
        let body: serde_json::Value = serde_json::from_slice(body).unwrap_or_default();
        match status {
            200 | 503 if body["status"] == "loading" => HealthProbe::Loading,
            200 if body.get("loaded_model").is_some() => health_fields(&body, "loaded_model"),
            200 => health_fields(&body, "default_model"),
            _ => HealthProbe::Down(format!("OXIL health check answered HTTP {status}")),
        }
    }

    fn release_source(&self) -> &'static str {
        OXIL_RELEASES_URL
    }
}

/// The `model_type` of the folder's `config.json`; a drafter is not a servable model.
fn declared_type(dir: &Path) -> Option<String> {
    let raw = std::fs::read(dir.join("config.json")).ok()?;
    let config: serde_json::Value = serde_json::from_slice(&raw).ok()?;
    if config.get("dflash_config").is_some() {
        return Some("dflash".into());
    }
    config["model_type"]
        .as_str()
        .or_else(|| config["text_config"]["model_type"].as_str())
        .map(str::to_ascii_lowercase)
}

fn supports_name(model_id: &str) -> bool {
    let leaf = model_id.rsplit('/').next().unwrap_or(model_id);
    let lower = leaf.to_ascii_lowercase().replace(' ', "-");
    let name: String = lower.chars().filter(|c| !matches!(c, '-' | ' ')).collect();
    if ["gemma4", "inkling"].iter().any(|n| name.contains(n)) {
        return false;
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
    home: Option<&Path>,
    homebrew: &Path,
    search: &[PathBuf],
) -> Option<DetectedBinary> {
    let at = |dir: Option<PathBuf>, source| {
        Some(DetectedBinary {
            path: executable(dir?.join(OXIL_SERVER))?,
            source,
        })
    };
    at(Some(base_dir.join("bin")), "oxil-managed")
        .or_else(|| at(exe_dir.map(Path::to_path_buf), "oxil-bundled"))
        .or_else(|| at(home.map(|h| h.join(".local/bin")), "oxil-user"))
        .or_else(|| at(Some(homebrew.to_path_buf()), "oxil-homebrew"))
        .or_else(|| {
            search
                .iter()
                .find_map(|dir| at(Some(dir.clone()), "oxil-path"))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detection_order_is_managed_bundled_user_homebrew_path() {
        use std::os::unix::fs::PermissionsExt;

        let root = tempfile::tempdir().unwrap();
        let r = |p: &str| root.path().join(p);
        let dirs = [
            r("base/bin"),
            r("App/MacOS"),
            r("home/.local/bin"),
            r("brew"),
            r("path"),
        ];
        for dir in &dirs {
            std::fs::create_dir_all(dir).unwrap();
            let binary = dir.join(OXIL_SERVER);
            std::fs::write(&binary, "#!/bin/sh\n").unwrap();
            std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let find = || {
            detect_in(
                &r("base"),
                Some(&dirs[1]),
                Some(&r("home")),
                &dirs[3],
                &dirs[4..],
            )
        };
        let sources = [
            "oxil-managed",
            "oxil-bundled",
            "oxil-user",
            "oxil-homebrew",
            "oxil-path",
        ];
        for (dir, source) in dirs.iter().zip(sources) {
            let found = find().unwrap();
            assert_eq!((found.source, found.path), (source, dir.join(OXIL_SERVER)));
            std::fs::remove_file(dir.join(OXIL_SERVER)).unwrap();
        }
        assert_eq!(find(), None);
    }
}
