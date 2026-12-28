//! The dual-model `panel.json` that `dade-server` reads: two model families answering as one.
//!
//! The schema refuses unknown fields. `dade` also needs a fitted `panel_fit` to serve a panel,
//! which only a calibration run can produce, so it is named only when the file is there.

use std::path::{Path, PathBuf};

use protocol::HardwareProfile;
use serde_json::{json, Value};

use crate::catalog::{dual_model_tier, model_family, scan_models_dir, LocalModel};
use crate::catalog::{GEMMA3_FAMILY, GEMMA4_FAMILY, LLAMA_FAMILY, QWEN4_FAMILY, QWEN_FAMILY};
use crate::engine::{DadeEngine, LocalEngine};
use crate::error::{LocalEngineError, Result};

/// The panel folder's name, which is also the model id `dade-server` serves a panel as.
pub(crate) const PANEL_MODEL: &str = "panel";
pub const PANEL_FILE: &str = "panel.json";
pub const PANEL_FIT_FILE: &str = "panel_fit.json";
const GIB: u64 = 1 << 30;

/// Bytes both members' weights may take: `dade-server`'s `ResidencyLedger` ceiling (85 % of its
/// `default_memory_ceiling`) less room for the KV cache.
fn weights_budget(ram_gb: f64) -> u64 {
    let ram = (ram_gb * GIB as f64) as u64;
    let host = match ram {
        r if r <= 10 * GIB => (r * 70 / 100).max(4 * GIB),
        r if r <= 20 * GIB => r.saturating_sub(5 * GIB).max(8 * GIB),
        r if r <= 28 * GIB => r.saturating_sub(7 * GIB).max(12 * GIB),
        r => r
            .saturating_sub((r * 15 / 100).clamp(6 * GIB, 16 * GIB))
            .max(8 * GIB),
    };
    let ceiling = host / 100 * 85;
    // 9 %, not 10 %: the 24 GB pair is 15 MB over a 10 % reserve.
    ceiling - (ceiling * 9 / 100).max(GIB)
}

/// Write `panel_dir/panel.json` for the host's recommended pair, or else any installed Qwen
/// and Gemma or Llama that fit. With no such pair a stale file is removed and the answer is `None`.
pub fn sync_dual_panel(
    hw: &HardwareProfile,
    models_dir: &Path,
    panel_dir: &Path,
) -> Result<Option<PathBuf>> {
    let file = panel_dir.join(PANEL_FILE);
    let local = scan_models_dir(models_dir);
    let Some(pair) = pick_pair(hw.total_ram_gb, &local) else {
        return match std::fs::remove_file(&file) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                Err(LocalEngineError::io("remove the stale panel")(e))
            }
            _ => Ok(None),
        };
    };
    let members: Vec<Value> = pair
        .iter()
        .map(|m| {
            json!({
                "family_id": family_id(m),
                "host_id": "local",
                "endpoint": { "kind": "local", "model_path": m.path },
                "max_concurrent_traces": 1,
                "ram_budget_bytes": m.size_bytes,
            })
        })
        .collect();
    let mut panel = json!({ "members": members });
    if panel_dir.join(PANEL_FIT_FILE).is_file() {
        panel["panel_fit"] = PANEL_FIT_FILE.into();
    }
    let io = || LocalEngineError::io("write the panel");
    std::fs::create_dir_all(panel_dir).map_err(io())?;
    let temp = panel_dir.join(format!("{PANEL_FILE}.tmp"));
    std::fs::write(&temp, format!("{panel:#}\n")).map_err(io())?;
    std::fs::rename(&temp, &file).map_err(io())?;
    Ok(Some(file))
}

/// Whether `dade-server` can load the panel in `panel_dir`: it names a fit that is there, every
/// member is a model `dade` takes, and their weights fit this Mac.
pub(crate) fn servable(panel_dir: &Path, ram_gb: f64) -> bool {
    let Ok(raw) = std::fs::read(panel_dir.join(PANEL_FILE)) else {
        return false;
    };
    let panel: Value = serde_json::from_slice(&raw).unwrap_or_default();
    let fitted = panel["panel_fit"]
        .as_str()
        .is_some_and(|fit| panel_dir.join(fit).is_file());
    let weights = panel["members"].as_array().and_then(|members| {
        members
            .iter()
            .try_fold(0u64, |sum, m| sum.checked_add(m["ram_budget_bytes"].as_u64()?))
    });
    fitted
        && weights.is_some_and(|bytes| bytes <= weights_budget(ram_gb))
        && panel["members"].as_array().is_some_and(|members| {
            members.len() >= 2
                && members.iter().all(|m| {
                    m["endpoint"]["model_path"].as_str().is_some_and(|path| {
                        let dir = panel_dir.join(path);
                        dir.is_dir() && DadeEngine.supports_model(path, Some(&dir))
                    })
                })
        })
}

fn family_id(model: &LocalModel) -> &'static str {
    match model_family(&model.id) {
        GEMMA4_FAMILY => "gemma4",
        GEMMA3_FAMILY => "gemma3",
        LLAMA_FAMILY => "llama",
        QWEN4_FAMILY => "qwen4",
        _ => "qwen",
    }
}

fn pick_pair(ram_gb: f64, local: &[LocalModel]) -> Option<[&LocalModel; 2]> {
    let budget = weights_budget(ram_gb);
    let fits = |a: &LocalModel, b: &LocalModel| a.size_bytes + b.size_bytes <= budget;
    let installed = |repo: &str| {
        let name = repo.rsplit('/').next().unwrap_or(repo);
        local
            .iter()
            .find(|m| m.id == name && (m.relative == name || m.relative == repo))
    };
    let takes = |m: &LocalModel| DadeEngine.supports_model(&m.id, Some(&m.path));
    let recommended = dual_model_tier(ram_gb)
        .and_then(|t| Some([installed(t.lead)?, installed(t.verifier)?]))
        .filter(|[a, b]| fits(a, b) && takes(a) && takes(b));
    recommended.or_else(|| {
        // The largest pair that fits, Qwen leading.
        let of = |families: &'static [&str]| {
            local
                .iter()
                .filter(move |m| families.contains(&model_family(&m.id)))
        };
        of(&[QWEN_FAMILY, QWEN4_FAMILY])
            .flat_map(|q| {
                of(&[GEMMA4_FAMILY, GEMMA3_FAMILY, LLAMA_FAMILY]).map(move |g| [q, g])
            })
            .filter(|[a, b]| fits(a, b) && takes(a) && takes(b))
            .max_by_key(|[a, b]| a.size_bytes + b.size_bytes)
    })
}

#[cfg(test)]
#[path = "panel_tests.rs"]
mod tests;
