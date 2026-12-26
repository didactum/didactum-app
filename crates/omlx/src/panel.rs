//! The dual-model `panel.json` that `dade-server` reads: two model families answering as one.
//!
//! The schema refuses unknown fields. `dade` also needs a fitted `panel_fit` to serve a panel,
//! which only a calibration run can produce, so it is named only when the file is there.

use std::path::{Path, PathBuf};

use protocol::HardwareProfile;
use serde_json::{json, Value};

use crate::catalog::{dual_model_tier, model_family, scan_models_dir, LocalModel};
use crate::catalog::{GEMMA4_FAMILY, QWEN4_FAMILY, QWEN_FAMILY};
use crate::engine::{DadeEngine, LocalEngine};
use crate::error::{OmlxError, Result};

pub const PANEL_FILE: &str = "panel.json";
pub const PANEL_FIT_FILE: &str = "panel_fit.json";
/// Share of unified memory both members' weights may take, leaving room for KV and macOS.
const WEIGHTS_SHARE: f64 = 0.70;

/// Write `panel_dir/panel.json` for the host's recommended pair, or else any installed Qwen
/// and Gemma that fit. With no such pair a stale file is removed and the answer is `None`.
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
                Err(OmlxError::io("remove the stale panel")(e))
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
    let io = || OmlxError::io("write the panel");
    std::fs::create_dir_all(panel_dir).map_err(io())?;
    let temp = panel_dir.join(format!("{PANEL_FILE}.tmp"));
    std::fs::write(&temp, format!("{panel:#}\n")).map_err(io())?;
    std::fs::rename(&temp, &file).map_err(io())?;
    Ok(Some(file))
}

/// Whether `dade-server` can load the panel in `panel_dir`: it names a fit that is there, and
/// every member is a model `dade` takes.
pub(crate) fn servable(panel_dir: &Path) -> bool {
    let Ok(raw) = std::fs::read(panel_dir.join(PANEL_FILE)) else {
        return false;
    };
    let panel: Value = serde_json::from_slice(&raw).unwrap_or_default();
    let fitted = panel["panel_fit"]
        .as_str()
        .is_some_and(|fit| panel_dir.join(fit).is_file());
    fitted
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
        QWEN4_FAMILY => "qwen4",
        _ => "qwen",
    }
}

fn pick_pair(ram_gb: f64, local: &[LocalModel]) -> Option<[&LocalModel; 2]> {
    let budget = ram_gb * WEIGHTS_SHARE * (1u64 << 30) as f64;
    let fits = |a: &LocalModel, b: &LocalModel| (a.size_bytes + b.size_bytes) as f64 <= budget;
    let installed = |repo: &str| {
        let name = repo.rsplit('/').next().unwrap_or(repo);
        local
            .iter()
            .find(|m| m.id == name && (m.relative == name || m.relative == repo))
    };
    let recommended = dual_model_tier(ram_gb)
        .and_then(|t| Some([installed(t.lead)?, installed(t.verifier)?]))
        .filter(|[a, b]| fits(a, b));
    recommended.or_else(|| {
        // The largest pair that fits, Qwen leading.
        let of = |families: &'static [&str]| {
            local
                .iter()
                .filter(move |m| families.contains(&model_family(&m.id)))
        };
        of(&[QWEN_FAMILY, QWEN4_FAMILY])
            .flat_map(|q| of(&[GEMMA4_FAMILY]).map(move |g| [q, g]))
            .filter(|[a, b]| fits(a, b))
            .max_by_key(|[a, b]| a.size_bytes + b.size_bytes)
    })
}

#[cfg(test)]
#[path = "panel_tests.rs"]
mod tests;
