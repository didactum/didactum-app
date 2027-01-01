//! RAM-tiered model catalog and the local model folder scanner.
//!
//! A model's `id` is its folder name, which is also the model id the engine serves it
//! under, so catalog ids can be passed straight to the inference API.

use std::collections::HashSet;
use std::io::Read;
use std::path::{Component, Path, PathBuf};

use protocol::{HardwareProfile, ModelCatalogItem, ModelFit, ModelTier};

use crate::engine::{DadeEngine, LocalEngine};
use crate::error::{LocalEngineError, Result};
use crate::hardware::{free_disk_bytes, TIER_COMPACT, TIER_UNSUPPORTED};
use crate::recommend::{self, Pace};
use crate::tiers;

/// RAM bracket edges (GiB). A "24 GB" Mac reports 24.0; the half-gigabyte slack keeps a
/// machine that reports a hair under its marketing size in its own bracket.
pub(crate) const BRACKET_16: f64 = 15.5;
pub(crate) const BRACKET_24: f64 = 23.5;
pub(crate) const BRACKET_36: f64 = 35.5;
pub(crate) const BRACKET_64: f64 = 63.5;

/// Swap usage threshold (MB) above which 16 GB compact Macs are likely to hit HTTP 507
/// on 6+ GB models unless the learner closes other apps or picks the 3.1 GB model.
pub const COMPACT_HIGH_SWAP_MB: u64 = 2048;
/// The largest download (GB) offered without a warning while such a Mac is short of memory.
const COMPACT_CONSTRAINED_MAX_GB: f64 = 4.0;
/// The two-bit Inkling, small enough for a 16 GB Mac.
pub const INKLING_VQ2_REPO_ID: &str = "Hewale/Inkling-2-Mini-VQ2";
/// The 95B Mistral at two and a half bits, for 64 GB Macs.
pub const MISTRAL_FITQ_REPO_ID: &str = "Hewale/Mistral-5-Nano-95B-FitQ";
/// The model for 8 GB Macs and swap-constrained 16 GB Macs.
pub const LIGHT_REPO_ID: &str = "mlx-community/Qwen3.5-4B-MLX-4bit";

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
        lead: LIGHT_REPO_ID,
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
pub const MISTRAL_FAMILY: &str = "mistral";
pub const MUSE_GLIMMER_FAMILY: &str = "muse_glimmer";
pub const DEEPSEEK_FAMILY: &str = "deepseek";
/// The most memory any Mac is sold with (GB).
pub(crate) const MOST_RAM_GB: u32 = 512;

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

/// The model's architecture family (`"gemma4"`, `"qwen"`, `"mistral"`, …), or `"mlx"`.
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
    } else if lower.contains("glimmer") {
        MUSE_GLIMMER_FAMILY
    } else if ["mistral", "ministral", "nemochonk"].iter().any(|n| lower.contains(n)) {
        MISTRAL_FAMILY
    } else if lower.contains("llama") {
        LLAMA_FAMILY
    } else if lower.contains("deepseek") {
        DEEPSEEK_FAMILY
    } else {
        "mlx"
    }
}

/// What the tutor is called while this model serves (`"Gemma 4"`, `"Qwen 3.5"`, `"Inkling"`),
/// or the folder name for a model of no known family.
pub fn model_short_name(model_id: &str) -> String {
    let lower = model_id.to_ascii_lowercase();
    match model_family(model_id) {
        GEMMA4_FAMILY => "Gemma 4".to_string(),
        GEMMA3_FAMILY => "Gemma 3".to_string(),
        LLAMA_FAMILY => "Llama".to_string(),
        QWEN4_FAMILY => "Qwen 4".to_string(),
        QWEN_FAMILY if is_qwen_3_5(&lower) => "Qwen 3.5".to_string(),
        QWEN_FAMILY => "Qwen".to_string(),
        INKLING_FAMILY => "Inkling".to_string(),
        MISTRAL_FAMILY if lower.contains("nemochonk") || has_versioned(&lower, "mistral", "5") => {
            "Mistral 5".to_string()
        }
        MISTRAL_FAMILY => "Mistral".to_string(),
        MUSE_GLIMMER_FAMILY => "Muse Glimmer".to_string(),
        DEEPSEEK_FAMILY => "DeepSeek".to_string(),
        _ if model_id == crate::panel::PANEL_MODEL => "Paired tutor".to_string(),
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

/// The families the picker groups by. Every release of a family reads the same; empty for
/// any other.
pub fn family_label(family: &str) -> &'static str {
    match family {
        GEMMA4_FAMILY | GEMMA3_FAMILY => "Gemma",
        INKLING_FAMILY => "Inkling",
        MISTRAL_FAMILY => "Mistral",
        QWEN_FAMILY | QWEN4_FAMILY => "Qwen",
        MUSE_GLIMMER_FAMILY => "Muse Glimmer",
        DEEPSEEK_FAMILY => "DeepSeek",
        _ => "",
    }
}

/// The bits of a vector-quantised build: `vq2`.
fn vector_bits(lower: &str) -> Option<&str> {
    lower.strip_prefix("vq").filter(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

/// A build detail in a folder name that tells a learner nothing: format, precision, tuning.
fn is_build_detail(token: &str) -> bool {
    let lower = token.to_ascii_lowercase();
    let digits_then = |s: &str, tail: &str| {
        s.strip_suffix(tail)
            .is_some_and(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit() || c == '.'))
    };
    let quant = lower.strip_prefix('o').unwrap_or(&lower);
    matches!(
        &*lower,
        "mlx" | "it" | "instruct" | "chat" | "qat" | "mtp" | "text" | "bf16" | "fp16" | "fp8"
            | "mxfp4" | "mxfp8" | "nvfp4" | "dwq" | "optiq" | "fitq"
    ) || digits_then(&lower, "bit")
        || vector_bits(&lower).is_some()
        || lower.strip_prefix('a').is_some_and(|rest| digits_then(rest, "b"))
        || quant
            .strip_prefix('q')
            .is_some_and(|rest| rest.starts_with(|c: char| c.is_ascii_digit()))
}

/// A folder name as a learner reads it: `gemma-4-12B-it-MLX-4bit` is `Gemma 4 · 12B`. A model
/// of no known family keeps its own name.
pub(crate) fn clean_model_name(model_id: &str) -> String {
    let leaf = model_id.rsplit('/').next().unwrap_or(model_id);
    if model_family(leaf) == "mlx" {
        return model_short_name(model_id);
    }
    let mut words: Vec<String> = Vec::new();
    let mut size = None;
    for token in leaf.replace("-bit", "bit").replace("3_5", "3.5").split(['-', '_', ' ']) {
        let number = token.strip_suffix(['b', 'B']).unwrap_or("");
        if token.is_empty() || is_build_detail(token) {
            continue;
        }
        if size.is_none() && number.parse::<f64>().is_ok() {
            size = Some(token.to_ascii_uppercase());
            continue;
        }
        // `Qwen3.5` reads `Qwen 3.5`.
        let letters = token.find(|c: char| c.is_ascii_digit()).unwrap_or(token.len());
        let (name, version) = if ["qwen", "gemma"].contains(&&*token[..letters].to_ascii_lowercase()) {
            token.split_at(letters)
        } else {
            (token, "")
        };
        let mut chars = name.chars();
        words.extend(chars.next().map(|c| format!("{}{}", c.to_uppercase(), chars.as_str())));
        if !version.is_empty() {
            words.push(version.to_string());
        }
    }
    let name = words.join(" ");
    match size {
        Some(size) => format!("{name} · {size}"),
        None => name,
    }
}

/// The weight precision a folder or model name declares (`4-bit`, `3.5-bit`, `BF16`).
fn declared_precision(model_id: &str) -> Option<String> {
    let leaf = model_id.rsplit('/').next().unwrap_or(model_id).to_ascii_lowercase();
    leaf.replace("-bit", "bit").split(['-', '_', ' ']).find_map(|token| {
        if matches!(token, "bf16" | "fp16" | "fp8" | "mxfp4" | "mxfp8" | "nvfp4") {
            return Some(token.to_ascii_uppercase());
        }
        // FitQ is published at one width.
        if token == "fitq" {
            return Some("2.5-bit".into());
        }
        // `4bit`, or a `vq2`/`q4`/`q2.5`/`oQ4e` recipe.
        let bits = match token.strip_suffix("bit").or_else(|| vector_bits(token)) {
            Some(bits) => bits,
            None => {
                let recipe = token.strip_prefix('o').unwrap_or(token).strip_prefix('q')?;
                let end = recipe.find(|c: char| !c.is_ascii_digit() && c != '.').unwrap_or(recipe.len());
                recipe[..end].trim_end_matches('.')
            }
        };
        let number = bits.starts_with(|c: char| c.is_ascii_digit())
            && bits.chars().all(|c| c.is_ascii_digit() || c == '.');
        number.then(|| format!("{bits}-bit"))
    })
}

/// Whether two names read as the same model: family, version and size.
fn reads_alike(a: &str, b: &str) -> bool {
    clean_model_name(a).eq_ignore_ascii_case(&clean_model_name(b))
}

/// Whether `server_id`, which only a server knows, can be the model of the card for `model_id`
/// titled `title`. Only a `server_id` without a precision is a wildcard: one that states a
/// precision needs `model_id` to state the same.
pub(crate) fn same_model(model_id: &str, title: &str, server_id: &str) -> bool {
    (reads_alike(model_id, server_id) || title.eq_ignore_ascii_case(&clean_model_name(server_id)))
        && declared_precision(server_id).is_none_or(|p| declared_precision(model_id) == Some(p))
}

/// Whether an installed folder is the model a catalog card offers: the same model at the same
/// precision, and one the engine can run.
fn fills_slot(entry: &CatalogEntry, model: &LocalModel) -> bool {
    let offered = declared_precision(entry.repo_id);
    let same_weights = match declared_precision(&model.id) {
        // A folder that states none has to weigh about what the card does.
        None if offered.is_some() => {
            (model.size_bytes as f64 / 1e9 - entry.size_gb).abs() <= entry.size_gb * 0.25
        }
        found => found == offered,
    };
    same_weights && reads_alike(&model.id, entry.repo_id) && runnable(model)
}

fn runnable(model: &LocalModel) -> bool {
    DadeEngine.supports_model(&model.id, Some(&model.path))
}

/// The folders the engine serves as `org/name`: an earlier one, in path order, has the name.
fn later_twins(local: &[LocalModel]) -> HashSet<String> {
    let earlier = |a: &LocalModel, b: &LocalModel| {
        a.id == b.id && Path::new(&a.relative) < Path::new(&b.relative)
    };
    local
        .iter()
        .filter(|m| local.iter().any(|other| earlier(other, m)))
        .map(|m| m.relative.clone())
        .collect()
}

/// No two cards read the same: outside the catalog, twins add their precision, then their size,
/// then the name they are stored or served under.
pub(crate) fn name_apart(items: &mut [ModelCatalogItem]) {
    let details: [fn(&ModelCatalogItem) -> Option<String>; 3] = [
        |m| declared_precision(&m.repo_id),
        |m| (m.size_gb > 0.0).then(|| format!("{:.1} GB", m.size_gb)),
        |m| Some(m.repo_id.clone()),
    ];
    for detail in details {
        let names: Vec<String> = items.iter().map(|m| m.display_name.clone()).collect();
        for item in items.iter_mut() {
            let twins = names.iter().filter(|n| **n == item.display_name).count();
            if twins > 1 && catalog_entry(&item.repo_id).is_none() {
                if let Some(detail) = detail(item) {
                    item.display_name.push_str(&format!(" · {detail}"));
                }
            }
        }
    }
}

/// A downloadable catalog model. Sizes are the published repository sizes (GB).
#[derive(Debug, Clone, Copy)]
pub struct CatalogEntry {
    pub tier: ModelTier,
    pub family: &'static str,
    pub repo_id: &'static str,
    pub display_name: &'static str,
    pub size_gb: f64,
    /// The smallest Mac it runs on without swapping: the weights, a tenth for work buffers and a
    /// gigabyte of context stay within the model's share of memory.
    pub min_ram_gb: u32,
    /// The least memory it runs in with room for the learner's other apps.
    pub comfort_ram_gb: u32,
    pub supports_vision: bool,
    /// How capable it is among these models, 1 to 5.
    pub intelligence: u8,
}

/// The catalog, best first within each tier, and the same tiers, order and memory floors as the
/// recommendations a brand's server gives. Repository ids and sizes were checked against
/// huggingface.co on 2026-12-31. `dade-server` does not load the dense Gemma 4 sizes or
/// Qwen 3.5 35B: those are offered only where a connected server has them.
pub const CATALOG: [CatalogEntry; 22] = [
    CatalogEntry {
        tier: ModelTier::Fast,
        family: INKLING_FAMILY,
        repo_id: INKLING_VQ2_REPO_ID,
        display_name: "Inkling 2 · Mini",
        size_gb: 9.0,
        min_ram_gb: 16,
        comfort_ram_gb: 24,
        supports_vision: true,
        intelligence: 3,
    },
    CatalogEntry {
        tier: ModelTier::Fast,
        family: INKLING_FAMILY,
        repo_id: "lmstudio-community/Inkling-2-Mini-MLX-4bit",
        display_name: "Inkling 2 · Mini Plus",
        size_gb: 17.27,
        min_ram_gb: 32,
        comfort_ram_gb: 32,
        supports_vision: true,
        intelligence: 3,
    },
    CatalogEntry {
        tier: ModelTier::Fast,
        family: GEMMA4_FAMILY,
        repo_id: "mlx-community/gemma-4-e4b-it-4bit",
        display_name: "Gemma 4 · E4B",
        size_gb: 5.15,
        min_ram_gb: 16,
        comfort_ram_gb: 16,
        supports_vision: true,
        intelligence: 2,
    },
    CatalogEntry {
        tier: ModelTier::Fast,
        family: QWEN_FAMILY,
        repo_id: LIGHT_REPO_ID,
        display_name: "Qwen 3.5 · 4B",
        size_gb: 3.06,
        min_ram_gb: 8,
        comfort_ram_gb: 8,
        supports_vision: true,
        intelligence: 2,
    },
    CatalogEntry {
        tier: ModelTier::Fast,
        family: GEMMA3_FAMILY,
        repo_id: "mlx-community/gemma-3-4b-it-4bit",
        display_name: "Gemma 3 · 4B",
        size_gb: 3.44,
        min_ram_gb: 8,
        comfort_ram_gb: 16,
        supports_vision: true,
        intelligence: 1,
    },
    CatalogEntry {
        tier: ModelTier::Fast,
        family: MISTRAL_FAMILY,
        repo_id: "mlx-community/Mistral-7B-Instruct-v0.3-4bit",
        display_name: "Mistral · 7B",
        size_gb: 4.08,
        min_ram_gb: 8,
        comfort_ram_gb: 16,
        supports_vision: false,
        intelligence: 1,
    },
    CatalogEntry {
        tier: ModelTier::Fast,
        family: GEMMA4_FAMILY,
        repo_id: "mlx-community/gemma-4-e2b-it-4bit",
        display_name: "Gemma 4 · E2B",
        size_gb: 3.55,
        min_ram_gb: 8,
        comfort_ram_gb: 16,
        supports_vision: true,
        intelligence: 1,
    },
    CatalogEntry {
        tier: ModelTier::Fast,
        family: QWEN_FAMILY,
        repo_id: "mlx-community/Qwen3.5-2B-MLX-4bit",
        display_name: "Qwen 3.5 · 2B",
        size_gb: 1.75,
        min_ram_gb: 8,
        comfort_ram_gb: 8,
        supports_vision: true,
        intelligence: 1,
    },
    CatalogEntry {
        tier: ModelTier::Fast,
        family: GEMMA3_FAMILY,
        repo_id: "mlx-community/gemma-3-1b-it-4bit",
        display_name: "Gemma 3 · 1B",
        size_gb: 0.77,
        min_ram_gb: 8,
        comfort_ram_gb: 8,
        supports_vision: false,
        intelligence: 1,
    },
    CatalogEntry {
        tier: ModelTier::Fast,
        family: QWEN_FAMILY,
        repo_id: "mlx-community/Qwen3.5-0.8B-MLX-4bit",
        display_name: "Qwen 3.5 · 0.8B",
        size_gb: 0.65,
        min_ram_gb: 8,
        comfort_ram_gb: 8,
        supports_vision: true,
        intelligence: 1,
    },
    CatalogEntry {
        tier: ModelTier::Balanced,
        family: GEMMA4_FAMILY,
        repo_id: "mlx-community/gemma-4-26b-a4b-it-4bit",
        display_name: "Gemma 4 · 26B",
        size_gb: 15.37,
        min_ram_gb: 32,
        comfort_ram_gb: 32,
        supports_vision: true,
        intelligence: 3,
    },
    CatalogEntry {
        tier: ModelTier::Balanced,
        family: QWEN_FAMILY,
        repo_id: "mlx-community/Qwen3.5-27B-4bit",
        display_name: "Qwen 3.5 · 27B",
        size_gb: 16.05,
        min_ram_gb: 32,
        comfort_ram_gb: 36,
        supports_vision: true,
        intelligence: 3,
    },
    CatalogEntry {
        tier: ModelTier::Balanced,
        family: QWEN_FAMILY,
        repo_id: "mlx-community/Qwen3.5-9B-MLX-4bit",
        display_name: "Qwen 3.5 · 9B",
        size_gb: 5.98,
        min_ram_gb: 16,
        comfort_ram_gb: 16,
        supports_vision: true,
        intelligence: 3,
    },
    CatalogEntry {
        tier: ModelTier::Balanced,
        family: GEMMA3_FAMILY,
        repo_id: "mlx-community/gemma-3-12b-it-4bit",
        display_name: "Gemma 3 · 12B",
        size_gb: 8.07,
        min_ram_gb: 16,
        comfort_ram_gb: 24,
        supports_vision: true,
        intelligence: 2,
    },
    CatalogEntry {
        tier: ModelTier::Balanced,
        family: MISTRAL_FAMILY,
        repo_id: "mlx-community/Mistral-Small-24B-Instruct-2501-4bit",
        display_name: "Mistral Small · 24B",
        size_gb: 13.28,
        min_ram_gb: 24,
        comfort_ram_gb: 32,
        supports_vision: false,
        intelligence: 2,
    },
    CatalogEntry {
        tier: ModelTier::Smart,
        family: QWEN4_FAMILY,
        repo_id: "mlx-community/Qwen4-35B-A3B-oQ4e-mtp",
        display_name: "Qwen 4 · 35B",
        size_gb: 35.22,
        min_ram_gb: 48,
        comfort_ram_gb: 48,
        supports_vision: true,
        intelligence: 4,
    },
    CatalogEntry {
        tier: ModelTier::Smart,
        family: MUSE_GLIMMER_FAMILY,
        repo_id: "mlx-community/Muse-Glimmer-1.5-30B-MLX-4bit",
        display_name: "Muse Glimmer 1.5 · 30B",
        size_gb: 19.54,
        min_ram_gb: 36,
        comfort_ram_gb: 36,
        supports_vision: true,
        intelligence: 4,
    },
    CatalogEntry {
        tier: ModelTier::Smart,
        family: QWEN_FAMILY,
        repo_id: "mlx-community/Qwen3.5-35B-A3B-4bit",
        display_name: "Qwen 3.5 · 35B",
        size_gb: 20.39,
        min_ram_gb: 36,
        comfort_ram_gb: 48,
        supports_vision: true,
        intelligence: 4,
    },
    CatalogEntry {
        tier: ModelTier::Smart,
        family: GEMMA4_FAMILY,
        repo_id: "mlx-community/gemma-4-31b-it-4bit",
        display_name: "Gemma 4 · 31B",
        size_gb: 18.41,
        min_ram_gb: 32,
        comfort_ram_gb: 36,
        supports_vision: true,
        intelligence: 4,
    },
    CatalogEntry {
        tier: ModelTier::Genius,
        family: DEEPSEEK_FAMILY,
        repo_id: "deepseek-ai/DeepSeek-V4.1-Flash",
        display_name: "DeepSeek V4.1 · Flash",
        size_gb: 510.3,
        min_ram_gb: 768,
        comfort_ram_gb: 1024,
        supports_vision: false,
        intelligence: 5,
    },
    CatalogEntry {
        tier: ModelTier::Genius,
        family: MISTRAL_FAMILY,
        repo_id: MISTRAL_FITQ_REPO_ID,
        display_name: "Mistral 5 · 95B",
        size_gb: 36.4,
        min_ram_gb: 64,
        comfort_ram_gb: 64,
        supports_vision: true,
        intelligence: 5,
    },
    CatalogEntry {
        tier: ModelTier::Genius,
        family: MISTRAL_FAMILY,
        repo_id: "mistralai/NemoChonk-Nano-95B-A7B-Preview",
        display_name: "Mistral 5 · 95B Preview",
        size_gb: 63.33,
        min_ram_gb: 128,
        comfort_ram_gb: 128,
        supports_vision: true,
        intelligence: 5,
    },
];

pub(crate) fn catalog_entry(repo_id: &str) -> Option<&'static CatalogEntry> {
    CATALOG.iter().find(|e| e.repo_id == repo_id)
}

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
    model_catalog_with_pressure(hw, models_dir, None, None, &Pace::default())
}

/// Catalog entries annotated with live macOS swap / memory-pressure awareness.
///
/// On a 16 GB compact Mac experiencing heavy swap usage (`>= 2 GiB`) or non-normal
/// memory pressure, 6+ GB models routinely fail to load (HTTP 507); warn before download and
/// steer Macs with nothing downloaded toward Qwen 3.5 4B (3.1 GB).
pub fn model_catalog_with_pressure(
    hw: &HardwareProfile,
    models_dir: &Path,
    swap_used_mb: Option<u64>,
    memory_pressure: Option<&str>,
    pace: &Pace,
) -> Vec<ModelCatalogItem> {
    let mut local = scan_models_dir(models_dir);
    let twins = later_twins(&local);
    let served_id = |m: &LocalModel| match twins.contains(&m.relative) {
        true => m.relative.clone(),
        false => m.id.clone(),
    };
    let mut items = Vec::with_capacity(CATALOG.len() + local.len());
    for entry in CATALOG {
        let name = entry.repo_id.rsplit('/').next().unwrap_or(entry.repo_id);
        // The catalog's own folder first, else another copy of the same model. A folder the
        // engine cannot run stands in only when no copy can.
        let own = |m: &LocalModel| m.id == name && (m.relative == name || m.relative == entry.repo_id);
        let found = local
            .iter()
            .position(|m| own(m) && runnable(m))
            .or_else(|| local.iter().position(|m| fills_slot(&entry, m)))
            .or_else(|| local.iter().position(own))
            .map(|index| local.remove(index));
        items.push(ModelCatalogItem {
            id: found.as_ref().map_or_else(|| name.to_string(), served_id),
            local_id: found.as_ref().map(|m| m.relative.clone()),
            display_name: entry.display_name.to_string(),
            repo_id: entry.repo_id.to_string(),
            family: entry.family.to_string(),
            short_name: model_short_name(name),
            family_label: family_label(entry.family).to_string(),
            size_gb: entry.size_gb,
            min_ram_gb: entry.min_ram_gb,
            supports_vision: found.as_ref().map_or(entry.supports_vision, |m| m.supports_vision),
            recommended_for_host: false,
            deepest_for_host: false,
            decode_tok_s: None,
            estimated_decode_tok_s: None,
            speed_measured: false,
            intelligence_grade: entry.intelligence,
            speed_grade: 0,
            is_fast_badge: false,
            tiny_for_host: false,
            short_of_ram: short_of_ram(hw, entry.min_ram_gb),
            fit_label: String::new(),
            fit: ModelFit::Great,
            tier: Some(entry.tier),
            tier_picks: Vec::new(),
            installed: found.is_some(),
            local_path: found.map(|m| m.path.display().to_string()),
        });
    }

    let run: HashSet<String> = local.iter().filter(|m| runnable(m)).map(|m| m.id.clone()).collect();
    for model in local {
        // One card per folder name, for a copy that runs if any does: further folders of it
        // show once that one is removed.
        let outranked = run.contains(&model.id) && !runnable(&model);
        if outranked || items.iter().any(|item| item.id.rsplit('/').next() == Some(model.id.as_str()))
        {
            continue;
        }
        let mut item = local_item(&model);
        item.id = served_id(&model);
        item.short_of_ram = short_of_ram(hw, item.min_ram_gb);
        items.push(item);
    }
    let constrained = is_compact_memory_constrained(hw, swap_used_mb, memory_pressure);
    tiers::assign(hw, pace, constrained, &mut items, |item| {
        DadeEngine.supports_model(&item.repo_id, item.local_path.as_deref().map(Path::new))
    });
    for item in &mut items {
        item.fit = model_fit(hw, item, constrained);
        item.fit_label = fit_label(hw, item, swap_used_mb, constrained);
    }
    items
}

pub(crate) fn is_compact_memory_constrained(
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
        "mlx" => match model.model_type.as_deref().map(model_family) {
            Some(f) if f != "mlx" => f.to_string(),
            _ => model.model_type.clone().unwrap_or_else(|| "mlx".into()),
        },
        family => family.to_string(),
    };
    ModelCatalogItem {
        id: model.id.clone(),
        display_name: clean_model_name(&model.id),
        repo_id: model.relative.clone(),
        short_name: model_short_name(&model.id),
        family_label: family_label(&family).to_string(),
        family,
        size_gb,
        min_ram_gb,
        supports_vision: model.supports_vision,
        recommended_for_host: false,
        deepest_for_host: false,
        decode_tok_s: None,
        estimated_decode_tok_s: None,
        speed_measured: false,
        intelligence_grade: recommend::intelligence_of(tiers::tier_for_size(size_gb)),
        speed_grade: 0,
        is_fast_badge: false,
        tiny_for_host: false,
        short_of_ram: false,
        fit_label: "Local model".to_string(),
        fit: ModelFit::Great,
        tier: tiers::tier_for_size(size_gb),
        tier_picks: Vec::new(),
        installed: true,
        local_path: Some(model.path.display().to_string()),
        local_id: Some(model.relative.clone()),
    }
}

pub(crate) fn short_of_ram(hw: &HardwareProfile, min_ram_gb: u32) -> bool {
    hw.total_ram_gb + 0.5 < f64::from(min_ram_gb)
}

fn model_fit(hw: &HardwareProfile, item: &ModelCatalogItem, constrained: bool) -> ModelFit {
    let too_big_now = !item.installed && constrained && item.size_gb > COMPACT_CONSTRAINED_MAX_GB;
    if item.short_of_ram {
        ModelFit::Needs
    } else if too_big_now || !fits_comfortably(hw, item) {
        ModelFit::Tight
    } else {
        ModelFit::Great
    }
}

/// Whether the model leaves the learner's other apps room to work.
pub(crate) fn fits_comfortably(hw: &HardwareProfile, item: &ModelCatalogItem) -> bool {
    match catalog_entry(&item.repo_id) {
        Some(entry) => !short_of_ram(hw, entry.comfort_ram_gb),
        None => item.size_gb <= hw.recommended_ram_budget_gb * (1u64 << 30) as f64 / 1e9,
    }
}

fn fit_label(
    hw: &HardwareProfile,
    item: &ModelCatalogItem,
    swap_used_mb: Option<u64>,
    constrained: bool,
) -> String {
    if hw.tier == TIER_UNSUPPORTED {
        return "Needs an Apple Silicon Mac on macOS 15 or later".to_string();
    }
    let ModelCatalogItem {
        size_gb,
        min_ram_gb,
        installed,
        ..
    } = *item;
    let mut label = if !installed && constrained && size_gb > COMPACT_CONSTRAINED_MAX_GB {
        let why = match swap_used_mb.filter(|mb| *mb >= COMPACT_HIGH_SWAP_MB) {
            Some(mb) => format!("{:.1} GB swap in use", mb as f64 / 1024.0),
            None => "high memory pressure".to_string(),
        };
        format!("Tight right now ({why}): close other apps or try Qwen 3.5 4B (3.1 GB)")
    } else if item.recommended_for_host {
        "Recommended for your Mac".to_string()
    } else {
        match item.fit {
            ModelFit::Needs => format!("Needs {min_ram_gb} GB RAM"),
            ModelFit::Tight => "Tight fit: close other apps".to_string(),
            ModelFit::Great => "Fits comfortably".to_string(),
        }
    };
    if !installed && hw.free_disk_gb < size_gb {
        label.push_str(&format!(" · free up {size_gb:.0} GB of disk first"));
    }
    label
}

/// Complete model folders, one or two levels deep (`name/` or `org/name/`),
/// matching how the engine discovers them. Hidden folders (partial work) are skipped.
pub fn scan_models_dir(models_dir: &Path) -> Vec<LocalModel> {
    let mut found = Vec::new();
    for entry in visible_dirs(models_dir) {
        let Some(name) = file_name(&entry) else {
            continue;
        };
        if entry.join("config.json").is_file() || native_mistral(&entry).is_some() {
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
    let native = native_mistral(path);
    let config = read_json(&path.join("config.json"));
    Some(LocalModel {
        id,
        relative,
        path: path.to_path_buf(),
        size_bytes,
        model_type: config
            .as_ref()
            .and_then(|c| c.get("model_type")?.as_str().map(str::to_string))
            .or_else(|| native.is_some().then(|| NATIVE_MISTRAL_TYPE.to_string())),
        supports_vision: config
            .as_ref()
            .is_some_and(|c| c.get("vision_config").is_some())
            || native.is_some_and(|p| p.get("vision_encoder").is_some()),
    })
}

/// How many tokens the model in `dir` reads at once, as its own files say.
pub fn model_context_tokens(dir: &Path) -> Option<u32> {
    let config = read_json(&dir.join("config.json"))?;
    [&config["text_config"], &config]
        .iter()
        .find_map(|c| c["max_position_embeddings"].as_u64())
        .and_then(|n| u32::try_from(n).ok())
        .filter(|n| *n > 0)
}

/// The published name of `model` when it is one this app offers, never a person's own folder.
pub fn published_model(model: &str) -> Option<&'static str> {
    let leaf = model.rsplit('/').next()?;
    CATALOG
        .iter()
        .map(|entry| entry.repo_id)
        .find(|repo| repo.rsplit('/').next().is_some_and(|name| name.eq_ignore_ascii_case(leaf)))
}

fn read_json(path: &Path) -> Option<serde_json::Value> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

pub(crate) const NATIVE_MISTRAL_TYPE: &str = "mistral_large5";

/// The `params.json` of a native Mistral 5 release, which ships no `config.json`.
pub(crate) fn native_mistral(dir: &Path) -> Option<serde_json::Value> {
    if dir.join("config.json").exists() {
        return None;
    }
    read_json(&dir.join("params.json"))
        .filter(|p| p.get("hybrid_layer_pattern").is_some() && p.get("gdp").is_some())
}

/// Check that `path` is a complete MLX model folder and return its weight bytes.
/// A half-finished download (missing shards) is rejected.
pub fn validate_model_dir(path: &Path) -> Result<u64> {
    let invalid = |why: String| LocalEngineError::InvalidInput(format!("{}: {why}", path.display()));
    if !path.is_dir() {
        return Err(invalid("not a folder".into()));
    }
    let described = read_json(&path.join("config.json")).is_some_and(|c| c.is_object());
    if !described && native_mistral(path).is_none() {
        return Err(invalid("missing or unreadable config.json".into()));
    }

    let mut shards = Vec::new();
    let mut size_bytes = 0u64;
    for entry in std::fs::read_dir(path).map_err(LocalEngineError::io("read model folder"))? {
        let entry = entry.map_err(LocalEngineError::io("read model folder"))?;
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
        if weights.is_empty() {
            return Err(invalid("model.safetensors.index.json lists no tensors".into()));
        }
        if !weights.values().all(serde_json::Value::is_string) {
            return Err(invalid("model.safetensors.index.json names no file for a tensor".into()));
        }
        let present = |shard: &str| shards.iter().any(|s| s == shard);
        let indexed = || weights.values().filter_map(|v| v.as_str());
        if let Some(missing) = indexed().find(|shard| !present(shard)) {
            // Some repositories are re-sharded and keep the old index. The engine reads such a
            // folder only when none of the indexed files exist.
            let stale = if indexed().any(present) {
                Err("the download is partial".to_string())
            } else {
                covers_index(path, &shards, &weights)
            };
            stale.map_err(|why| invalid(format!("missing weight shard {missing} ({why})")))?;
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

/// Whether the files on disk, whatever their names, hold every tensor the index lists. Reads
/// headers only.
fn covers_index(
    dir: &Path,
    shards: &[String],
    weights: &serde_json::Map<String, serde_json::Value>,
) -> std::result::Result<(), String> {
    if !is_complete_shard_set(shards) {
        return Err("the files on disk are not a complete shard set".into());
    }
    let mut tensors = HashSet::new();
    for shard in shards {
        let held = read_tensor_names(&dir.join(shard)).map_err(|why| format!("{shard}: {why}"))?;
        tensors.extend(held);
    }
    match weights.keys().find(|name| !tensors.contains(*name)) {
        Some(name) => Err(format!("no file on disk holds tensor {name}")),
        None => Ok(()),
    }
}

/// `model.safetensors` alone, or `<name>-00001-of-0000N.safetensors` for every part up to N.
fn is_complete_shard_set(shards: &[String]) -> bool {
    if shards.len() == 1 && shards[0] == "model.safetensors" {
        return true;
    }
    if shards.is_empty() {
        return false;
    }
    let number = |text: &str| {
        let digits = text.bytes().all(|b| b.is_ascii_digit());
        digits.then(|| text.parse::<usize>().ok()).flatten()
    };
    let parts: Option<Vec<(&str, usize, usize)>> = shards
        .iter()
        .map(|name| {
            let (head, total) = name.strip_suffix(".safetensors")?.rsplit_once("-of-")?;
            let (stem, part) = head.rsplit_once('-')?;
            Some((stem, number(part)?, number(total)?))
        })
        .collect();
    let Some(mut parts) = parts else {
        return false;
    };
    parts.sort_unstable_by_key(|&(_, part, _)| part);
    let stem = parts.first().map(|&(stem, _, _)| stem);
    parts.iter().enumerate().all(|(at, &(s, part, total))| {
        Some(s) == stem && part == at + 1 && total == shards.len()
    })
}

/// The largest safetensors header read.
const MAX_HEADER_BYTES: u64 = 64 << 20;

/// The tensors a `.safetensors` file holds, from its header. Every tensor's bytes must lie
/// inside the file.
fn read_tensor_names(path: &Path) -> std::result::Result<Vec<String>, String> {
    let unreadable = |_| "unreadable".to_string();
    let mut file = std::fs::File::open(path).map_err(unreadable)?;
    let file_len = file.metadata().map_err(unreadable)?.len();
    let mut prefix = [0u8; 8];
    file.read_exact(&mut prefix).map_err(|_| "truncated".to_string())?;
    let header_len = u64::from_le_bytes(prefix);
    let payload_len = file_len
        .checked_sub(8)
        .and_then(|n| n.checked_sub(header_len))
        .filter(|_| header_len <= MAX_HEADER_BYTES)
        .ok_or("invalid header length")?;
    let mut header = vec![0u8; header_len as usize];
    file.read_exact(&mut header).map_err(|_| "truncated".to_string())?;
    let header: serde_json::Map<String, serde_json::Value> =
        serde_json::from_slice(&header).map_err(|_| "unreadable header".to_string())?;
    header
        .into_iter()
        .filter(|(name, _)| name != "__metadata__")
        .map(|(name, entry)| {
            let offsets = entry.get("data_offsets").and_then(|v| v.as_array());
            match offsets.map(Vec::as_slice) {
                Some([start, end])
                    if start
                        .as_u64()
                        .zip(end.as_u64())
                        .is_some_and(|(start, end)| start <= end && end <= payload_len) =>
                {
                    Ok(name)
                }
                _ => Err(format!("tensor {name} is truncated or malformed")),
            }
        })
        .collect()
}

/// Validate a model folder the user picked and bring it into `models_dir`.
///
/// Files are copied with `std::fs::copy`, which clones on APFS (instant, no extra
/// space), so the original can be moved or deleted afterwards. The copy appears
/// atomically: a failed import leaves nothing behind that looks like a model.
pub fn import_local_model_dir(source_dir: &Path, models_dir: &Path) -> Result<ModelCatalogItem> {
    let source = source_dir
        .canonicalize()
        .map_err(LocalEngineError::io("open the selected folder"))?;
    let size_bytes = validate_model_dir(&source)?;
    std::fs::create_dir_all(models_dir).map_err(LocalEngineError::io("create models folder"))?;
    let models_dir = models_dir
        .canonicalize()
        .map_err(LocalEngineError::io("open models folder"))?;
    if source.starts_with(&models_dir) || models_dir.starts_with(&source) {
        return Err(LocalEngineError::Conflict(
            "that folder overlaps the models folder already in use".into(),
        ));
    }

    let name = import_name(&source)?;
    if scan_models_dir(&models_dir).iter().any(|m| m.id == name) || models_dir.join(&name).exists()
    {
        return Err(LocalEngineError::Conflict(format!(
            "a model named {name} is already installed"
        )));
    }

    if !same_volume(&source, &models_dir) && free_disk_bytes(&models_dir) < size_bytes {
        return Err(LocalEngineError::Unavailable(format!(
            "not enough free disk space to import {name}"
        )));
    }

    let staging = models_dir.join(format!(".import-{name}-{:08x}", rand::random::<u32>()));
    let destination = models_dir.join(&name);
    let copied = copy_tree(&source, &staging, 0).and_then(|()| {
        std::fs::rename(&staging, &destination).map_err(LocalEngineError::io("finish import"))
    });
    if let Err(error) = copied {
        // Best effort: the hidden staging folder is ignored by every scan anyway.
        let _ = std::fs::remove_dir_all(&staging);
        return Err(error);
    }

    inspect_model(&destination, name.clone(), name)
        .map(|model| local_item(&model))
        .ok_or_else(|| LocalEngineError::Internal("imported model failed validation".into()))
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
        return Err(LocalEngineError::InvalidInput(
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
    std::fs::create_dir_all(destination).map_err(LocalEngineError::io("create model folder"))?;
    for entry in std::fs::read_dir(source).map_err(LocalEngineError::io("read model folder"))? {
        let entry = entry.map_err(LocalEngineError::io("read model folder"))?;
        let name = entry.file_name();
        if name.to_string_lossy().starts_with('.') {
            continue;
        }
        let kind = entry
            .file_type()
            .map_err(LocalEngineError::io("read model file"))?;
        let target = destination.join(&name);
        if kind.is_dir() {
            if depth < 4 {
                copy_tree(&entry.path(), &target, depth + 1)?;
            }
        } else if entry.path().is_file() {
            // Linked files are copied by content; linked folders are not followed.
            std::fs::copy(entry.path(), &target)
                .map_err(LocalEngineError::io(format!("copy {}", name.to_string_lossy())))?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A `.safetensors` file holding `names`, four bytes each.
    fn safetensors(names: &[&str]) -> Vec<u8> {
        let entries: serde_json::Map<String, serde_json::Value> = names
            .iter()
            .enumerate()
            .map(|(at, name)| {
                let offsets = [at * 4, at * 4 + 4];
                let entry = serde_json::json!({"dtype": "F32", "shape": [1], "data_offsets": offsets});
                (name.to_string(), entry)
            })
            .collect();
        let header = serde_json::to_vec(&entries).unwrap();
        let mut file = (header.len() as u64).to_le_bytes().to_vec();
        file.extend(header);
        file.resize(file.len() + names.len() * 4, 0);
        file
    }

    #[test]
    fn a_server_name_that_states_a_precision_needs_the_same_one() {
        let card = "gemma-4-26b-a4b-it-4bit";
        let joins = |server: &str| same_model(card, "Gemma 4 · 26B", server);
        assert!(joins("gemma-4-26b") && joins("gemma-4-26b-4bit"));
        for other in ["gemma-4-26b-8bit", "gemma-4-26b-3.5bit", "gemma-4-26b-4.5bit", "gemma-4-26b-fp8"] {
            assert!(!joins(other), "{other}");
        }
    }

    #[test]
    fn a_stale_index_is_accepted_only_when_the_files_hold_every_tensor() {
        const ONE: &str = "model-00001-of-00002.safetensors";
        const TWO: &str = "model-00002-of-00002.safetensors";
        let judge = |weight_map: serde_json::Value, files: &[(&str, Vec<u8>)]| {
            let dir = tempfile::tempdir().unwrap();
            std::fs::write(dir.path().join("config.json"), "{}").unwrap();
            let index = serde_json::json!({ "weight_map": weight_map }).to_string();
            std::fs::write(dir.path().join("model.safetensors.index.json"), index).unwrap();
            for (name, bytes) in files {
                std::fs::write(dir.path().join(name), bytes).unwrap();
            }
            validate_model_dir(dir.path()).map_err(|e| e.to_string())
        };
        // The index of the five-shard layout these weights were re-sharded from.
        let five_shards = |tensors: &[&str]| -> serde_json::Value {
            let shard = |at: usize| format!("model-{:05}-of-00005.safetensors", at % 5 + 1);
            let entries = tensors.iter().enumerate().map(|(at, name)| (name.to_string(), shard(at).into()));
            serde_json::Value::Object(entries.collect())
        };
        let verdict = |tensors: &[&str], files: &[(&str, Vec<u8>)]| judge(five_shards(tensors), files);
        let (one, two) = (safetensors(&["a", "b"]), safetensors(&["c"]));
        let size = (one.len() + two.len()) as u64;
        let both = [(ONE, one.clone()), (TWO, two.clone())];
        let single = safetensors(&["a", "b", "c"]);

        assert_eq!(verdict(&["a", "b", "c"], &both), Ok(size));
        let whole = single.len() as u64;
        assert_eq!(verdict(&["a", "b", "c"], &[("model.safetensors", single)]), Ok(whole));

        let rejected = |found: std::result::Result<u64, String>, why: &str| {
            let error = found.expect_err(why);
            assert!(error.contains(why), "{error}");
        };
        rejected(verdict(&["a", "b", "c", "d"], &both), "holds tensor d");
        rejected(verdict(&["a", "b"], &[(ONE, one.clone())]), "not a complete shard set");
        let signed = [("model-+0001-of-00002.safetensors", one.clone()), (TWO, two.clone())];
        rejected(verdict(&["a", "c"], &signed), "not a complete shard set");
        assert!(!is_complete_shard_set(&[]));

        // An index that names nothing checks nothing.
        let part = [("model-00001-of-00005.safetensors", one.clone())];
        rejected(judge(serde_json::json!({}), &part), "lists no tensors");
        rejected(judge(serde_json::json!({ "a": ONE, "c": 2 }), &both), "names no file");
        // Some of the indexed files are here: the rest were never downloaded.
        rejected(judge(serde_json::json!({ "a": ONE, "c": "other.safetensors" }), &both), "partial");

        let bad = |second: Vec<u8>, why: &str| {
            rejected(verdict(&["a", "c"], &[(ONE, one.clone()), (TWO, second)]), why);
        };
        bad(two[..two.len() - 1].to_vec(), "tensor c is truncated");
        for offsets in ["[4,0]", "[0]", r#"["0","4"]"#] {
            let header = format!(r#"{{"c":{{"data_offsets":{offsets}}}}}"#);
            let mut file = (header.len() as u64).to_le_bytes().to_vec();
            file.extend(header.into_bytes());
            file.extend([0; 4]);
            bad(file, "tensor c is truncated or malformed");
        }
        // Longer than the file, and longer than is ever read.
        bad(1000u64.to_le_bytes().to_vec(), "invalid header length");
        let mut huge = (MAX_HEADER_BYTES + 1).to_le_bytes().to_vec();
        huge.resize(MAX_HEADER_BYTES as usize + 9, 0);
        bad(huge, "invalid header length");
    }
}
