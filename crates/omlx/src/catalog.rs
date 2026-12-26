//! RAM-tiered Inkling catalog and the local model folder scanner.
//!
//! A model's `id` is its folder name, which is also the model id oMLX serves it
//! under, so catalog ids can be passed straight to the inference API.

use std::collections::HashSet;
use std::path::{Component, Path, PathBuf};

use protocol::{HardwareProfile, ModelCatalogItem};

use crate::engine::{DadeEngine, LocalEngine};
use crate::error::{OmlxError, Result};
use crate::hardware::{free_disk_bytes, TIER_BALANCED, TIER_COMPACT, TIER_HIGH, TIER_UNSUPPORTED};

/// RAM bracket edges (GiB). A "24 GB" Mac reports 24.0; the half-gigabyte slack keeps a
/// machine that reports a hair under its marketing size in its own bracket.
const BRACKET_16: f64 = 15.5;
const BRACKET_24: f64 = 23.5;
const BRACKET_36: f64 = 35.5;
const BRACKET_48: f64 = 47.5;

/// Swap usage threshold (MB) above which 16 GB compact Macs are likely to hit HTTP 507
/// on 6+ GB models unless the learner closes other apps or picks the 3.1 GB model.
pub const COMPACT_HIGH_SWAP_MB: u64 = 2048;
/// Repo id of the ultra-compact 4-bit VLM recommended for 8 GB Macs and swap-constrained 16 GB Macs.
pub const ULTRA_COMPACT_REPO_ID: &str = "mlx-community/Qwen3.5-4B-MLX-4bit";

pub const GEMMA4_E2B_REPO_ID: &str = "mlx-community/gemma-4-e2b-it-4bit";
pub const GEMMA4_E4B_REPO_ID: &str = "mlx-community/gemma-4-e4b-it-4bit";

/// Two model families for one RAM bracket (GiB, `[min, max)`): one leads, one checks.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DualModelTier {
    pub min_ram_gb: f64,
    pub max_ram_gb: f64,
    pub lead: &'static str,
    pub verifier: &'static str,
}

pub const DUAL_MODEL_TIERS: [DualModelTier; 3] = [
    DualModelTier {
        min_ram_gb: 0.0,
        max_ram_gb: BRACKET_16,
        lead: "mlx-community/Qwen3.5-2B-MLX-4bit",
        verifier: "mlx-community/Llama-3.2-3B-Instruct-4bit",
    },
    DualModelTier {
        min_ram_gb: BRACKET_16,
        max_ram_gb: BRACKET_24,
        lead: ULTRA_COMPACT_REPO_ID,
        verifier: "mlx-community/gemma-3-4b-it-4bit",
    },
    DualModelTier {
        min_ram_gb: BRACKET_24,
        max_ram_gb: BRACKET_36,
        lead: "mlx-community/Qwen3.5-9B-MLX-4bit",
        verifier: "mlx-community/gemma-3-12b-it-4bit",
    },
];

/// The pair for a Mac with `total_ram_gb`; `None` from 36 GB, where one large model serves.
pub fn dual_model_tier(total_ram_gb: f64) -> Option<&'static DualModelTier> {
    DUAL_MODEL_TIERS
        .iter()
        .find(|t| total_ram_gb >= t.min_ram_gb && total_ram_gb < t.max_ram_gb)
}

pub const GEMMA4_FAMILY: &str = "gemma4";
pub const QWEN_FAMILY: &str = "qwen";
pub const INKLING_FAMILY: &str = "inkling";
pub const QWEN4_FAMILY: &str = "qwen4";
pub const GEMMA3_FAMILY: &str = "gemma3";
pub const LLAMA_FAMILY: &str = "llama";

/// True when `lower` holds `base`, an optional `-`, then `tail` (`gemma4`/`gemma-4`).
fn has_versioned(lower: &str, base: &str, tail: &str) -> bool {
    lower.match_indices(base).any(|(at, _)| {
        let rest = &lower[at + base.len()..];
        rest.strip_prefix('-').unwrap_or(rest).starts_with(tail)
    })
}

/// `qwen3.5` in any spelling (`Qwen3_5`, `qwen-3.5`, `Qwen35`).
pub(crate) fn is_qwen_3_5(lower: &str) -> bool {
    lower.match_indices("qwen").any(|(at, _)| {
        let rest = &lower[at + 4..];
        let rest = rest.strip_prefix('-').unwrap_or(rest);
        rest.strip_prefix('3').is_some_and(|r| {
            let r = r.strip_prefix(['.', '_', '-']).unwrap_or(r);
            r.starts_with('5')
        })
    })
}

/// Return the canonical model family (`"gemma4"`, `"gemma3"`, `"qwen4"`, `"qwen"`, `"llama"`,
/// `"inkling"`, or `"mlx"`).
pub fn model_family(model_id: &str) -> &'static str {
    let lower = model_id.to_ascii_lowercase();
    if has_versioned(&lower, "gemma", "4") {
        GEMMA4_FAMILY
    } else if has_versioned(&lower, "qwen", "4") {
        QWEN4_FAMILY
    } else if lower.contains("qwen") {
        QWEN_FAMILY
    } else if lower.contains("inkling") {
        INKLING_FAMILY
    } else if has_versioned(&lower, "gemma", "3") {
        GEMMA3_FAMILY
    } else if lower.contains("llama") {
        LLAMA_FAMILY
    } else {
        "mlx"
    }
}

/// Return a short display name for a model identifier (`"Gemma 4"`, `"Qwen4"`, `"Qwen 3.5"`,
/// `"Qwen"`, `"Inkling"`, or the clean leaf name for custom MLX models).
pub fn model_short_name(model_id: &str) -> String {
    match model_family(model_id) {
        GEMMA4_FAMILY => "Gemma 4".to_string(),
        QWEN4_FAMILY => "Qwen4".to_string(),
        QWEN_FAMILY if is_qwen_3_5(&model_id.to_ascii_lowercase()) => "Qwen 3.5".to_string(),
        QWEN_FAMILY => "Qwen".to_string(),
        INKLING_FAMILY => "Inkling".to_string(),
        _ => {
            let trimmed = model_id.trim().trim_end_matches('/');
            let leaf = trimmed.rsplit('/').next().unwrap_or(trimmed).trim();
            if leaf.is_empty() {
                trimmed.to_string()
            } else {
                leaf.to_string()
            }
        }
    }
}

/// The brand name of a [`model_family`], empty for families the catalog does not know.
pub fn family_label(family: &str) -> &'static str {
    match family {
        GEMMA4_FAMILY => "Gemma 4",
        QWEN_FAMILY => "Qwen",
        QWEN4_FAMILY => "Qwen4",
        INKLING_FAMILY => "Inkling",
        _ => "",
    }
}

/// A downloadable catalog model. Sizes are the published repository sizes (GB).
#[derive(Debug, Clone, Copy)]
pub struct CatalogEntry {
    pub tier: &'static str,
    pub family: &'static str,
    pub repo_id: &'static str,
    pub display_name: &'static str,
    pub size_gb: f64,
    pub min_ram_gb: u32,
    /// The host RAM bracket (GiB, `[min, max)`) this entry is the one recommendation for.
    /// The brackets tile the whole range, so every supported Mac gets exactly one.
    pub min_recommend_ram_gb: f64,
    pub max_recommend_ram_gb: f64,
}

/// Repository ids and sizes were checked against huggingface.co on 2026-11-29, 2026-12-12 and
/// 2026-12-26.
pub const INKLING_CATALOG: [CatalogEntry; 9] = [
    CatalogEntry {
        tier: TIER_COMPACT,
        family: QWEN_FAMILY,
        repo_id: ULTRA_COMPACT_REPO_ID,
        display_name: "Qwen 3.5 4B · Ultra-Compact (4-bit)",
        size_gb: 3.06,
        min_ram_gb: 8,
        min_recommend_ram_gb: 0.0,
        max_recommend_ram_gb: BRACKET_16,
    },
    CatalogEntry {
        tier: TIER_COMPACT,
        family: GEMMA4_FAMILY,
        repo_id: "lmstudio-community/gemma-4-12B-it-MLX-4bit",
        display_name: "Gemma 4 12B · Compact (4-bit)",
        size_gb: 6.77,
        min_ram_gb: 16,
        min_recommend_ram_gb: BRACKET_16,
        max_recommend_ram_gb: BRACKET_24,
    },
    CatalogEntry {
        tier: TIER_COMPACT,
        family: QWEN_FAMILY,
        repo_id: "mlx-community/Qwen3.5-9B-MLX-4bit",
        display_name: "Qwen 3.5 9B · Compact (4-bit)",
        size_gb: 5.98,
        min_ram_gb: 16,
        min_recommend_ram_gb: 0.0,
        max_recommend_ram_gb: 0.0,
    },
    CatalogEntry {
        tier: TIER_COMPACT,
        family: GEMMA4_FAMILY,
        repo_id: GEMMA4_E2B_REPO_ID,
        display_name: "Gemma 4 E2B · Compact (4-bit)",
        size_gb: 3.58,
        min_ram_gb: 8,
        min_recommend_ram_gb: 0.0,
        max_recommend_ram_gb: 0.0,
    },
    CatalogEntry {
        tier: TIER_COMPACT,
        family: GEMMA4_FAMILY,
        repo_id: GEMMA4_E4B_REPO_ID,
        display_name: "Gemma 4 E4B · Compact (4-bit)",
        size_gb: 5.18,
        min_ram_gb: 16,
        min_recommend_ram_gb: 0.0,
        max_recommend_ram_gb: 0.0,
    },
    CatalogEntry {
        tier: TIER_COMPACT,
        family: INKLING_FAMILY,
        repo_id: "mlx-community/Inkling-2-Mini-oQ2.5e-mtp",
        display_name: "Inkling 2 Mini · Compact (2.5-bit)",
        size_gb: 11.6,
        min_ram_gb: 16,
        min_recommend_ram_gb: 0.0,
        max_recommend_ram_gb: 0.0,
    },
    CatalogEntry {
        tier: TIER_BALANCED,
        family: INKLING_FAMILY,
        repo_id: "mlx-community/Inkling-2-Mini-oQ4e-mtp",
        display_name: "Inkling 2 Mini · Balanced (4-bit)",
        size_gb: 16.9,
        min_ram_gb: 24,
        min_recommend_ram_gb: BRACKET_24,
        max_recommend_ram_gb: BRACKET_36,
    },
    CatalogEntry {
        tier: TIER_HIGH,
        family: INKLING_FAMILY,
        repo_id: "lmstudio-community/Inkling-2-Mini-MLX-6bit",
        display_name: "Inkling 2 Mini · High precision (6-bit)",
        size_gb: 17.7,
        min_ram_gb: 36,
        min_recommend_ram_gb: BRACKET_36,
        max_recommend_ram_gb: BRACKET_48,
    },
    CatalogEntry {
        tier: TIER_HIGH,
        family: QWEN4_FAMILY,
        repo_id: "mlx-community/Qwen4-35B-A3B-oQ4e-mtp",
        display_name: "Qwen4 35B-A3B · High-Capacity VLM (4-bit)",
        size_gb: 35.2,
        min_ram_gb: 48,
        min_recommend_ram_gb: BRACKET_48,
        max_recommend_ram_gb: f64::INFINITY,
    },
];

/// A complete model folder found under the models directory.
#[derive(Debug, Clone)]
pub struct LocalModel {
    pub id: String,
    /// `name` or `org/name`, relative to the models directory.
    pub relative: String,
    pub path: PathBuf,
    pub size_bytes: u64,
    pub model_type: Option<String>,
    pub supports_vision: bool,
}

/// Catalog entries (marked installed when present on disk) followed by any other
/// local MLX model folders.
pub fn model_catalog(hw: &HardwareProfile, models_dir: &Path) -> Vec<ModelCatalogItem> {
    model_catalog_with_pressure(hw, models_dir, None, None)
}

/// Catalog entries annotated with live macOS swap / memory-pressure awareness.
///
/// On a 16 GB compact Mac experiencing heavy swap usage (`>= 2 GiB`) or non-normal
/// memory pressure, 6+ GB models routinely trip oMLX's dynamic memory guard (HTTP 507)
/// on load; warn before download and steer unloaded hosts toward Qwen 3.5 4B (3.1 GB).
pub fn model_catalog_with_pressure(
    hw: &HardwareProfile,
    models_dir: &Path,
    swap_used_mb: Option<u64>,
    memory_pressure: Option<&str>,
) -> Vec<ModelCatalogItem> {
    model_catalog_for_engine(hw, models_dir, swap_used_mb, memory_pressure, false)
}

/// [`model_catalog_with_pressure`] for the engine this host has. With `dade_only` the one
/// recommendation is always a model `dade` can run, and the catalog models it cannot run say
/// they need oMLX.
pub fn model_catalog_for_engine(
    hw: &HardwareProfile,
    models_dir: &Path,
    swap_used_mb: Option<u64>,
    memory_pressure: Option<&str>,
    dade_only: bool,
) -> Vec<ModelCatalogItem> {
    let mut local = scan_models_dir(models_dir);
    let mut items = Vec::with_capacity(INKLING_CATALOG.len() + local.len());
    let compact_constrained = is_compact_memory_constrained(hw, swap_used_mb, memory_pressure);
    let gemma4_installed = local.iter().any(|m| {
        m.id == "gemma-4-12B-it-MLX-4bit"
            || m.relative == "lmstudio-community/gemma-4-12B-it-MLX-4bit"
    });
    // An installed Gemma 4 keeps its place only where an engine can run it.
    let prefer_ultra_compact = compact_constrained && (dade_only || !gemma4_installed);

    for entry in INKLING_CATALOG {
        let name = entry.repo_id.rsplit('/').next().unwrap_or(entry.repo_id);
        let found = local
            .iter()
            .position(|m| m.id == name && (m.relative == name || m.relative == entry.repo_id))
            .map(|index| local.remove(index));
        let recommended = if hw.tier == TIER_UNSUPPORTED {
            false
        } else if prefer_ultra_compact {
            entry.repo_id == ULTRA_COMPACT_REPO_ID
        } else {
            entry.max_recommend_ram_gb > entry.min_recommend_ram_gb
                && hw.total_ram_gb >= entry.min_recommend_ram_gb
                && hw.total_ram_gb < entry.max_recommend_ram_gb
        };
        items.push(ModelCatalogItem {
            id: name.to_string(),
            display_name: entry.display_name.to_string(),
            repo_id: entry.repo_id.to_string(),
            family: entry.family.to_string(),
            short_name: model_short_name(name),
            family_label: family_label(entry.family).to_string(),
            size_gb: entry.size_gb,
            min_ram_gb: entry.min_ram_gb,
            supports_vision: true,
            recommended_for_host: recommended,
            short_of_ram: short_of_ram(hw, entry.min_ram_gb),
            fit_label: fit_label(
                hw,
                entry.size_gb,
                entry.min_ram_gb,
                recommended,
                found.is_some(),
                swap_used_mb,
                memory_pressure,
            ),
            installed: found.is_some(),
            local_path: found.map(|m| m.path.display().to_string()),
        });
    }

    for model in local {
        // oMLX serves one model per id; a second folder with the same name is unreachable.
        if items.iter().any(|item| item.id == model.id) {
            continue;
        }
        let mut item = local_item(&model);
        item.short_of_ram = short_of_ram(hw, item.min_ram_gb);
        item.fit_label = fit_label(
            hw,
            item.size_gb,
            item.min_ram_gb,
            false,
            true,
            swap_used_mb,
            memory_pressure,
        );
        items.push(item);
    }
    if dade_only && hw.tier != TIER_UNSUPPORTED {
        restrict_to_dade(hw, &mut items, swap_used_mb, memory_pressure);
    }
    items
}

fn restrict_to_dade(
    hw: &HardwareProfile,
    items: &mut [ModelCatalogItem],
    swap_used_mb: Option<u64>,
    memory_pressure: Option<&str>,
) {
    let runs = |item: &ModelCatalogItem| {
        let dir = item.local_path.as_deref().map(Path::new);
        DadeEngine.supports_model(&item.repo_id, dir)
    };
    let in_catalog =
        |item: &ModelCatalogItem| INKLING_CATALOG.iter().any(|e| e.repo_id == item.repo_id);

    let stranded = items.iter().any(|m| m.recommended_for_host && !runs(m));
    if stranded {
        let largest = items
            .iter()
            .enumerate()
            .filter(|(_, m)| in_catalog(m) && !m.short_of_ram && runs(m))
            .max_by(|(_, a), (_, b)| a.size_gb.total_cmp(&b.size_gb))
            .map(|(index, _)| index);
        for (index, item) in items.iter_mut().enumerate() {
            let recommended = Some(index) == largest;
            if item.recommended_for_host != recommended {
                item.recommended_for_host = recommended;
                item.fit_label = fit_label(
                    hw,
                    item.size_gb,
                    item.min_ram_gb,
                    recommended,
                    item.installed,
                    swap_used_mb,
                    memory_pressure,
                );
            }
        }
    }
    for item in items.iter_mut() {
        if !item.installed && !runs(item) {
            item.fit_label = "Requires oMLX".to_string();
        }
    }
}

/// Whether `repo_id` is a catalog model `dade` cannot run, so fetching it without oMLX
/// would only waste the download.
pub(crate) fn is_omlx_only_entry(repo_id: &str) -> bool {
    INKLING_CATALOG
        .iter()
        .any(|e| e.repo_id.eq_ignore_ascii_case(repo_id))
        && !DadeEngine.supports_model(repo_id, None)
}

fn is_compact_memory_constrained(
    hw: &HardwareProfile,
    swap_used_mb: Option<u64>,
    memory_pressure: Option<&str>,
) -> bool {
    if hw.tier != TIER_COMPACT {
        return false;
    }
    let high_swap = swap_used_mb.is_some_and(|mb| mb >= COMPACT_HIGH_SWAP_MB);
    let high_pressure = matches!(memory_pressure, Some("warn" | "critical"));
    high_swap || high_pressure
}

fn local_item(model: &LocalModel) -> ModelCatalogItem {
    let size_gb = (model.size_bytes as f64 / 1e9 * 100.0).round() / 100.0;
    let min_ram_gb = (model.size_bytes as f64 / (1u64 << 30) as f64 / 0.65).ceil() as u32;
    let family = match model_family(&model.id) {
        f @ (GEMMA4_FAMILY | QWEN_FAMILY | QWEN4_FAMILY | INKLING_FAMILY) => f.to_string(),
        _ => match model
            .model_type
            .as_deref()
            .map(model_family)
            .filter(|&f| f != "mlx")
        {
            Some(f) => f.to_string(),
            None => model.model_type.clone().unwrap_or_else(|| "mlx".into()),
        },
    };
    ModelCatalogItem {
        id: model.id.clone(),
        display_name: model.id.clone(),
        repo_id: model.relative.clone(),
        short_name: model_short_name(&model.id),
        family_label: family_label(&family).to_string(),
        family,
        size_gb,
        min_ram_gb,
        supports_vision: model.supports_vision,
        recommended_for_host: false,
        short_of_ram: false,
        fit_label: "Local model".to_string(),
        installed: true,
        local_path: Some(model.path.display().to_string()),
    }
}

fn short_of_ram(hw: &HardwareProfile, min_ram_gb: u32) -> bool {
    hw.total_ram_gb + 0.5 < f64::from(min_ram_gb)
}

fn fit_label(
    hw: &HardwareProfile,
    size_gb: f64,
    min_ram_gb: u32,
    recommended: bool,
    installed: bool,
    swap_used_mb: Option<u64>,
    memory_pressure: Option<&str>,
) -> String {
    if hw.tier == TIER_UNSUPPORTED {
        return "Needs an Apple Silicon Mac on macOS 15 or later".to_string();
    }
    let short_of_ram = short_of_ram(hw, min_ram_gb);
    let budget_gb = hw.recommended_ram_budget_gb * (1u64 << 30) as f64 / 1e9;
    let compact_constrained = is_compact_memory_constrained(hw, swap_used_mb, memory_pressure);
    let mut label = if !installed && compact_constrained && size_gb >= 5.0 {
        if let Some(mb) = swap_used_mb.filter(|mb| *mb >= COMPACT_HIGH_SWAP_MB) {
            format!(
                "Tight right now ({:.1} GB swap in use): close other apps or try Qwen 3.5 4B (3.1 GB)",
                mb as f64 / 1024.0
            )
        } else {
            "Tight right now (high memory pressure): close other apps or try Qwen 3.5 4B (3.1 GB)"
                .to_string()
        }
    } else if recommended && short_of_ram {
        format!("Best option here, but tight below {min_ram_gb} GB RAM")
    } else if recommended {
        "Recommended for your Mac".to_string()
    } else if short_of_ram {
        format!("Needs {min_ram_gb} GB RAM")
    } else if size_gb <= budget_gb {
        "Fits comfortably".to_string()
    } else {
        "Tight fit: close other apps".to_string()
    };
    if !installed && hw.free_disk_gb < size_gb {
        label.push_str(&format!(" · free up {size_gb:.0} GB of disk first"));
    }
    label
}

/// Complete model folders, one or two levels deep (`name/` or `org/name/`),
/// matching how oMLX discovers them. Hidden folders (partial work) are skipped.
pub fn scan_models_dir(models_dir: &Path) -> Vec<LocalModel> {
    let mut found = Vec::new();
    for entry in visible_dirs(models_dir) {
        let Some(name) = file_name(&entry) else {
            continue;
        };
        if entry.join("config.json").is_file() {
            found.extend(inspect_model(&entry, name.clone(), name));
            continue;
        }
        for child in visible_dirs(&entry) {
            if let Some(leaf) = file_name(&child) {
                let relative = format!("{name}/{leaf}");
                found.extend(inspect_model(&child, leaf, relative));
            }
        }
    }
    found.sort_by(|a, b| a.relative.cmp(&b.relative));
    let mut seen = HashSet::new();
    found.retain(|m| seen.insert(m.relative.clone()));
    found
}

fn visible_dirs(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir() && file_name(p).is_some_and(|n| !n.starts_with('.')))
        .collect()
}

fn file_name(path: &Path) -> Option<String> {
    path.file_name()?.to_str().map(str::to_string)
}

fn inspect_model(path: &Path, id: String, relative: String) -> Option<LocalModel> {
    let size_bytes = validate_model_dir(path).ok()?;
    let config = read_json(&path.join("config.json"));
    Some(LocalModel {
        id,
        relative,
        path: path.to_path_buf(),
        size_bytes,
        model_type: config
            .as_ref()
            .and_then(|c| c.get("model_type")?.as_str().map(str::to_string)),
        supports_vision: config
            .as_ref()
            .is_some_and(|c| c.get("vision_config").is_some()),
    })
}

fn read_json(path: &Path) -> Option<serde_json::Value> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

/// Check that `path` is a complete MLX model folder and return its weight bytes.
/// A half-finished download (missing shards) is rejected.
pub fn validate_model_dir(path: &Path) -> Result<u64> {
    let invalid = |why: String| OmlxError::InvalidInput(format!("{}: {why}", path.display()));
    if !path.is_dir() {
        return Err(invalid("not a folder".into()));
    }
    if read_json(&path.join("config.json")).is_none_or(|c| !c.is_object()) {
        return Err(invalid("missing or unreadable config.json".into()));
    }

    let mut shards = Vec::new();
    let mut size_bytes = 0u64;
    for entry in std::fs::read_dir(path).map_err(OmlxError::io("read model folder"))? {
        let entry = entry.map_err(OmlxError::io("read model folder"))?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.ends_with(".safetensors") || name.starts_with('.') {
            continue;
        }
        // Follow symlinks: Hugging Face cache snapshots link to blob files.
        let len = std::fs::metadata(entry.path())
            .map(|m| m.len())
            .unwrap_or(0);
        if len == 0 {
            return Err(invalid(format!("{name} is empty or a broken link")));
        }
        size_bytes += len;
        shards.push(name);
    }
    if shards.is_empty() {
        return Err(invalid("no .safetensors weights".into()));
    }

    let index = path.join("model.safetensors.index.json");
    if index.exists() {
        let weights = read_json(&index)
            .and_then(|v| v.get("weight_map")?.as_object().cloned())
            .ok_or_else(|| invalid("unreadable model.safetensors.index.json".into()))?;
        for shard in weights.values().filter_map(|v| v.as_str()) {
            if !shards.iter().any(|s| s == shard) {
                return Err(invalid(format!("missing weight shard {shard}")));
            }
        }
    } else if let Some((total, present)) = numbered_shards(&shards) {
        if present < total {
            return Err(invalid(format!("only {present} of {total} weight shards")));
        }
    }
    Ok(size_bytes)
}

/// For `model-00001-of-00003.safetensors` style names: (declared total, present).
fn numbered_shards(shards: &[String]) -> Option<(usize, usize)> {
    let totals: Vec<usize> = shards
        .iter()
        .filter_map(|name| {
            name.strip_suffix(".safetensors")?
                .rsplit_once("-of-")?
                .1
                .parse()
                .ok()
        })
        .collect();
    Some((*totals.iter().max()?, totals.len()))
}

/// Validate a model folder the user picked and bring it into `models_dir`.
///
/// Files are copied with `std::fs::copy`, which clones on APFS (instant, no extra
/// space), so the original can be moved or deleted afterwards. The copy appears
/// atomically: a failed import leaves nothing behind that looks like a model.
pub fn import_local_model_dir(source_dir: &Path, models_dir: &Path) -> Result<ModelCatalogItem> {
    let source = source_dir
        .canonicalize()
        .map_err(OmlxError::io("open the selected folder"))?;
    let size_bytes = validate_model_dir(&source)?;
    std::fs::create_dir_all(models_dir).map_err(OmlxError::io("create models folder"))?;
    let models_dir = models_dir
        .canonicalize()
        .map_err(OmlxError::io("open models folder"))?;
    if source.starts_with(&models_dir) || models_dir.starts_with(&source) {
        return Err(OmlxError::Conflict(
            "that folder overlaps the models folder already in use".into(),
        ));
    }

    let name = import_name(&source)?;
    if scan_models_dir(&models_dir).iter().any(|m| m.id == name) || models_dir.join(&name).exists()
    {
        return Err(OmlxError::Conflict(format!(
            "a model named {name} is already installed"
        )));
    }

    if !same_volume(&source, &models_dir) && free_disk_bytes(&models_dir) < size_bytes {
        return Err(OmlxError::Unavailable(format!(
            "not enough free disk space to import {name}"
        )));
    }

    let staging = models_dir.join(format!(".import-{name}-{:08x}", rand::random::<u32>()));
    let destination = models_dir.join(&name);
    let copied = copy_tree(&source, &staging, 0).and_then(|()| {
        std::fs::rename(&staging, &destination).map_err(OmlxError::io("finish import"))
    });
    if let Err(error) = copied {
        // Best effort: the hidden staging folder is ignored by every scan anyway.
        let _ = std::fs::remove_dir_all(&staging);
        return Err(error);
    }

    inspect_model(&destination, name.clone(), name)
        .map(|model| local_item(&model))
        .ok_or_else(|| OmlxError::Internal("imported model failed validation".into()))
}

/// Folder name for an import. A Hugging Face cache snapshot is named by commit
/// hash, so take the model name from the enclosing `models--org--name` folder.
fn import_name(source: &Path) -> Result<String> {
    let from_cache = source
        .components()
        .filter_map(|c| match c {
            Component::Normal(part) => part.to_str(),
            _ => None,
        })
        .find_map(|part| part.strip_prefix("models--")?.rsplit("--").next());
    let name = from_cache
        .map(str::to_string)
        .or_else(|| file_name(source))
        .unwrap_or_default();
    let name = name.trim_start_matches('.').to_string();
    if name.is_empty() {
        return Err(OmlxError::InvalidInput(
            "the selected folder has no usable name".into(),
        ));
    }
    Ok(name)
}

fn same_volume(a: &Path, b: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    match (std::fs::metadata(a), std::fs::metadata(b)) {
        (Ok(a), Ok(b)) => a.dev() == b.dev(),
        _ => false,
    }
}

fn copy_tree(source: &Path, destination: &Path, depth: u8) -> Result<()> {
    std::fs::create_dir_all(destination).map_err(OmlxError::io("create model folder"))?;
    for entry in std::fs::read_dir(source).map_err(OmlxError::io("read model folder"))? {
        let entry = entry.map_err(OmlxError::io("read model folder"))?;
        let name = entry.file_name();
        if name.to_string_lossy().starts_with('.') {
            continue;
        }
        let kind = entry
            .file_type()
            .map_err(OmlxError::io("read model file"))?;
        let target = destination.join(&name);
        if kind.is_dir() {
            if depth < 4 {
                copy_tree(&entry.path(), &target, depth + 1)?;
            }
        } else if entry.path().is_file() {
            // Linked files are copied by content; linked folders are not followed.
            std::fs::copy(entry.path(), &target)
                .map_err(OmlxError::io(format!("copy {}", name.to_string_lossy())))?;
        }
    }
    Ok(())
}
