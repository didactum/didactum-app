//! How fast each catalog model writes on this Mac, and which one to start with.
//!
//! Writing a token reads the weights that work on it once, so memory bandwidth over those bytes
//! is the speed. The first model offered is the smartest that keeps ahead of a fast reader.

use std::cmp::Ordering;

use protocol::{HardwareProfile, ModelCatalogItem, ModelTier};
use serde_json::Value;

use crate::catalog::catalog_entry;
use crate::hardware::{GpuProfile, BALANCED_RAM_SHARE};
use crate::tiers::recommended_tier;

/// Fast enough that nobody waits for it.
pub const TARGET_DECODE_TOK_S: f64 = 100.0;
/// The next best thing, where nothing that fits reaches the target.
pub const LEAST_DECODE_TOK_S: f64 = 60.0;

/// GB held in memory and GB read for each token, for the models with experts. A dense model holds
/// and reads its whole file. From timed runs on an M5 Pro,
/// drafting counted in; a build we did not time is scaled from one we did.
const EXPERTS: [(&str, f64, f64); 5] = [
    ("mlx-community/gemma-4-26b-a4b-it-4bit", 15.37, 3.24),
    ("lmstudio-community/Inkling-2-Mini-MLX-4bit", 17.27, 4.08),
    // 12.8 GB of the file are word tables, read from disk as they are needed.
    ("mlx-community/Qwen4-35B-A3B-oQ4e-mtp", 22.4, 1.83),
    ("mlx-community/Muse-Glimmer-1.5-30B-MLX-4bit", 19.54, 3.88),
    ("mistralai/NemoChonk-Nano-95B-A7B-Preview", 63.33, 7.6),
];

/// What this Mac's speed is judged by.
#[derive(Debug, Clone, Default)]
pub struct Pace {
    pub gpu: GpuProfile,
    pub advice: Option<Advice>,
}

/// What the maker's server says about Macs like this one, by repository.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Advice {
    pub recommended: Option<String>,
    pub deepest: Option<String>,
    /// Tokens a second measured on such Macs, by their owners or by the maker. A speed the server only worked out is left out.
    pub measured: Vec<(String, f64)>,
}

impl Advice {
    pub fn parse(answer: &Value) -> Option<Self> {
        let models = answer["models"].as_array()?;
        let repo = |slug: &Value| {
            let model = models.iter().find(|m| slug.is_string() && m["model_slug"] == *slug)?;
            model["hf_repo"].as_str().map(str::to_string)
        };
        let measured = models
            .iter()
            .filter(|m| m["basis"] == "measured" && (m["source"] == "fleet" || m["source"] == "lab"))
            .filter_map(|m| Some((m["hf_repo"].as_str()?.to_string(), m["decode_tok_s"].as_f64()?)))
            .filter(|(_, speed)| speed.is_finite() && *speed > 0.0)
            .collect();
        Some(Self {
            recommended: repo(&answer["recommended"]),
            deepest: repo(&answer["deepest"]),
            measured,
        })
    }
}

/// GB of weights in memory, and GB read for each token.
fn weights(item: &ModelCatalogItem) -> (f64, f64) {
    EXPERTS
        .iter()
        .find(|(repo, ..)| *repo == item.repo_id)
        .map_or((item.size_gb, item.size_gb), |(_, held, read)| (*held, *read))
}

impl Pace {
    /// Tokens a second on this Mac; `None` for a model outside the catalog, one another machine
    /// serves, or an unknown chip.
    fn decode_tok_s(&self, item: &ModelCatalogItem) -> Option<f64> {
        let served_elsewhere = item.installed && item.local_path.is_none();
        if served_elsewhere || catalog_entry(&item.repo_id).is_none() {
            return None;
        }
        let measured = self.advice.iter().flat_map(|a| &a.measured);
        let (_, read) = weights(item);
        measured
            .clone()
            .find(|(repo, _)| *repo == item.repo_id)
            .map(|(_, speed)| *speed)
            .or_else(|| self.gpu.dram_bw_gbs().map(|gb_s| gb_s / read))
            .map(|speed| (speed * 10.0).round() / 10.0)
    }
}

/// Whether the model runs within its share of memory, so nothing is written to the SSD.
fn stays_in_memory(hw: &HardwareProfile, item: &ModelCatalogItem) -> bool {
    let needed = weights(item).0 * 1.1 + 1.0;
    let budget = hw.total_ram_gb * (1u64 << 30) as f64 / 1e9 * BALANCED_RAM_SHARE;
    !item.short_of_ram && needed <= budget
}

/// Mark the model to start with and the smartest that fits, given each tier's pick. Never one
/// more than a tier below what this Mac's memory is for: a small model is fast on any Mac.
pub(crate) fn mark(
    hw: &HardwareProfile,
    pace: &Pace,
    picks: &[(ModelTier, usize)],
    items: &mut [ModelCatalogItem],
    runs: impl Fn(&ModelCatalogItem) -> bool,
) {
    for item in items.iter_mut() {
        item.decode_tok_s = pace.decode_tok_s(item);
    }
    let usual = recommended_tier(hw.total_ram_gb);
    let by_memory = picks.iter().find(|(tier, _)| *tier == usual).map(|(_, at)| *at);
    let least = ModelTier::ALL[(usual as usize).saturating_sub(1)] as usize;
    let good = |at: usize| {
        let item = &items[at];
        item.decode_tok_s.is_some() && stays_in_memory(hw, item) && runs(item)
    };
    let advised = |repo: Option<&String>| {
        let at = items.iter().position(|m| Some(&m.repo_id) == repo)?;
        (good(at) && items[at].tier.is_some_and(|tier| tier as usize >= least)).then_some(at)
    };
    let advice = pace.advice.as_ref();
    let best = |speed: f64| {
        let mut smartest = picks.iter().rev().filter(|(tier, _)| *tier as usize >= least);
        smartest
            .find(|(_, at)| good(*at) && items[*at].decode_tok_s.is_some_and(|s| s >= speed))
            .map(|(_, at)| *at)
    };
    let fastest = || {
        let near = picks.iter().filter(|(tier, at)| *tier as usize >= least && good(*at));
        near.max_by(|(_, a), (_, b)| items[*a].decode_tok_s.partial_cmp(&items[*b].decode_tok_s).unwrap_or(Ordering::Equal))
            .map(|(_, at)| *at)
    };
    let recommended = match by_memory {
        // The learner's own build, or one a connected server has: nothing beats it unmeasured.
        Some(at) if items[at].decode_tok_s.is_none() => Some(at),
        _ => advised(advice.and_then(|a| a.recommended.as_ref()))
            .or_else(|| best(TARGET_DECODE_TOK_S))
            .or_else(|| best(LEAST_DECODE_TOK_S))
            .or(by_memory)
            // Nothing in the tier this Mac's memory is for fits it: the fastest near it, else the
            // smartest there is.
            .or_else(fastest)
            .or_else(|| picks.last().map(|(_, at)| *at)),
    };
    let deepest = advised(advice.and_then(|a| a.deepest.as_ref())).or_else(|| best(0.0));
    if let Some(at) = recommended {
        items[at].recommended_for_host = true;
    }
    if let Some(at) = deepest {
        items[at].deepest_for_host = true;
    }
}
