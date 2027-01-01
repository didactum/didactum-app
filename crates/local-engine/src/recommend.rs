//! How fast each catalog model writes on this Mac, and which one to start with.
//!
//! Writing a token reads the weights that work on it once, so memory bandwidth over those bytes
//! is the speed. The first model offered is the smartest that keeps ahead of a fast reader.

use std::cmp::Ordering;

use protocol::{HardwareProfile, ModelCatalogItem, ModelTier};
use serde_json::Value;

use crate::catalog::{catalog_entry, INKLING_VQ2_REPO_ID, MISTRAL_FITQ_REPO_ID};
use crate::hardware::{GpuProfile, BALANCED_RAM_SHARE};
use crate::tiers::recommended_tier;

/// Fast enough that nobody waits for it.
pub const TARGET_DECODE_TOK_S: f64 = 100.0;
/// The next best thing, where nothing that fits reaches the target.
pub const LEAST_DECODE_TOK_S: f64 = 60.0;

/// From this much memory (GiB) up, a model under [`TINY_PARAMS_B`] is a fallback, not a choice.
const TINY_BELOW_RAM_GB: f64 = 12.0;
const TINY_PARAMS_B: f64 = 2.0;

/// GB held in memory and GB read per text-decode token, for MoE models and VLMs whose
/// vision-tower weights are not read during text decode. A text-only dense model holds
/// and reads its whole file. From timed runs on an M5 Pro and safetensors weight splits.
const EXPERTS: [(&str, f64, f64); 19] = [
    (INKLING_VQ2_REPO_ID, 8.99, 1.89),
    (MISTRAL_FITQ_REPO_ID, 36.41, 3.23),
    // 8 of 128 experts, the dense layers and the tied head are 2.16 GB. An M5 Pro wrote 108 tok/s
    // alone, which is 2.27 GB for each token.
    ("mlx-community/gemma-4-26b-a4b-it-4bit", 15.37, 2.27),
    ("lmstudio-community/Inkling-2-Mini-MLX-4bit", 17.27, 4.08),
    // 12.8 GB of the file are word tables, read from disk as they are needed.
    // The rest that works on a token is 2.93 GB; without a drafter an M5 Pro wrote 86.9 tok/s.
    ("mlx-community/Qwen4-35B-A3B-oQ4e-mtp", 22.4, 2.83),
    // 8 of 256 experts, the dense layers and the head are 1.66 GB. Untimed, so taken as slower.
    ("mlx-community/Qwen3.5-35B-A3B-4bit", 20.39, 1.9),
    ("mlx-community/Muse-Glimmer-1.5-30B-MLX-4bit", 19.54, 3.88),
    ("mistralai/NemoChonk-Nano-95B-A7B-Preview", 63.33, 7.6),
    // VLMs & compact models: text decode excludes ViT/SigLIP vision-tower weights.
    ("mlx-community/Qwen3.5-0.8B-MLX-4bit", 0.65, 0.48),
    ("mlx-community/gemma-3-1b-it-4bit", 0.77, 0.73),
    ("mlx-community/Qwen3.5-2B-MLX-4bit", 1.75, 1.12),
    ("mlx-community/Qwen3.5-4B-MLX-4bit", 3.06, 2.30),
    ("mlx-community/gemma-3-4b-it-4bit", 3.44, 2.45),
    ("mlx-community/Qwen3.5-9B-MLX-4bit", 5.98, 5.20),
    ("mlx-community/Qwen3.5-27B-4bit", 16.05, 14.42),
    ("mlx-community/gemma-4-31b-it-4bit", 18.41, 17.27),
    // The per-layer word tables are looked up, not read whole.
    ("mlx-community/gemma-4-e2b-it-4bit", 3.55, 1.28),
    ("mlx-community/gemma-4-e4b-it-4bit", 5.15, 2.61),
    ("mlx-community/gemma-3-12b-it-4bit", 8.07, 6.95),
];

/// How the engine drafts tokens ahead of a model.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SpecMode {
    DFlash2,
}

/// What drafting multiplies a model's own speed by, where both were timed on one Mac. A model
/// that is not here is taken to gain nothing.
const SPEC_MULTIPLIERS: [(&str, SpecMode, f64); 1] = [
    // 100.2 against 86.5 tok/s, writing code on an M5 Pro.
    ("mlx-community/Qwen4-35B-A3B-oQ4e-mtp", SpecMode::DFlash2, 1.16),
];

fn spec_multiplier(repo_id: &str) -> f64 {
    SPEC_MULTIPLIERS
        .iter()
        .filter(|(repo, ..)| *repo == repo_id)
        .map(|(_, _, gain)| *gain)
        .fold(1.0, f64::max)
}

/// What this Mac's speed is judged by.
#[derive(Debug, Clone, Default)]
pub struct Pace {
    pub gpu: GpuProfile,
    pub advice: Option<Advice>,
    /// Tokens a second of real replies on this very Mac, by repository. Outranks the advice.
    pub own: Vec<(String, f64)>,
    /// The same of connected servers, as `(address, model, speed)`: theirs, never this Mac's.
    pub served: Vec<(String, String, f64)>,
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

/// Billions of parameters a name claims: `Qwen3.5-0.8B-MLX-4bit`, `gemma-3-270m`.
fn params_b(name: &str) -> Option<f64> {
    name.rsplit('/').next()?.split(['-', '_', ' ']).find_map(|word| {
        let word = word.to_ascii_lowercase();
        let (figure, scale) = match word.strip_suffix('b') {
            Some(figure) => (figure, 1.0),
            None => (word.strip_suffix('m')?, 1e-3),
        };
        Some(figure.parse::<f64>().ok()? * scale)
    })
}

/// Too small to put forward on a Mac with this much memory: fast anywhere, and no help.
pub(crate) fn tiny_for(total_ram_gb: f64, item: &ModelCatalogItem) -> bool {
    total_ram_gb >= TINY_BELOW_RAM_GB && params_b(&item.repo_id).is_some_and(|b| b < TINY_PARAMS_B)
}

/// The most tokens a second `gb_s` of memory bandwidth allows a model that reads `read_gb` for
/// each one.
pub fn roofline(gb_s: f64, read_gb: f64) -> f64 {
    gb_s / read_gb
}

/// How capable a model outside the catalog is taken to be: what its tier is for.
pub(crate) fn intelligence_of(tier: Option<ModelTier>) -> u8 {
    match tier {
        None => 0,
        Some(ModelTier::Fast) => 2,
        Some(ModelTier::Balanced) => 3,
        Some(ModelTier::Smart) => 4,
        Some(ModelTier::Genius) => 5,
    }
}

/// 1 to 5: slower than reading, reading pace, ahead of a reader, no wait to speak of, and
/// `TARGET_DECODE_TOK_S`.
fn speed_grade(decode_tok_s: Option<f64>) -> u8 {
    match decode_tok_s {
        None => 0,
        Some(speed) if speed < 15.0 => 1,
        Some(speed) if speed < 30.0 => 2,
        Some(speed) if speed < LEAST_DECODE_TOK_S => 3,
        Some(speed) if speed < TARGET_DECODE_TOK_S => 4,
        Some(_) => 5,
    }
}

impl Pace {
    /// Fill in how fast `item` writes on this Mac. Nothing is said of a model outside the
    /// catalog, one another machine serves, or an unknown chip.
    fn judge(&self, total_ram_gb: f64, item: &mut ModelCatalogItem) {
        let served_elsewhere = item.installed && item.local_path.is_none();
        let known = !served_elsewhere && catalog_entry(&item.repo_id).is_some();
        let round = |speed: f64| (speed * 10.0).round() / 10.0;
        let named = |model: &str| *model == item.repo_id || *model == item.id;
        let own_measured = match served_elsewhere {
            true => self.served.iter().find(|(_, model, _)| named(model)).map(|(.., speed)| round(*speed)),
            false => self.own.iter().find(|(repo, _)| named(repo)).map(|(_, speed)| round(*speed)),
        };
        let advised_measured = self
            .advice
            .iter()
            .flat_map(|a| &a.measured)
            .find(|(repo, _)| known && *repo == item.repo_id)
            .map(|(_, speed)| round(*speed));
        let measured = own_measured.or(advised_measured);
        let gb_s = self.gpu.dram_bw_gbs().filter(|_| known);
        item.estimated_decode_tok_s = gb_s
            .map(|gb_s| round(roofline(gb_s, weights(item).1) * spec_multiplier(&item.repo_id)));
        item.speed_measured = measured.is_some();
        item.decode_tok_s = measured.or(item.estimated_decode_tok_s);
        item.speed_grade = speed_grade(item.decode_tok_s);
        item.tiny_for_host = tiny_for(total_ram_gb, item);
        item.is_fast_badge = !item.tiny_for_host
            && item.decode_tok_s.is_some_and(|speed| speed >= f64::from(protocol::product::FAST_BADGE_TOK_S));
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
        pace.judge(hw.total_ram_gb, item);
    }
    let floor = recommended_tier(hw.total_ram_gb);
    let usual = picks
        .iter()
        .map(|(tier, _)| *tier)
        .filter(|tier| (*tier as usize) <= (floor as usize))
        .max_by_key(|tier| *tier as usize)
        .unwrap_or(floor);
    let by_memory = picks.iter().find(|(tier, _)| *tier == usual).map(|(_, at)| *at);
    let least = ModelTier::ALL[(usual as usize).saturating_sub(1)] as usize;
    let good = |at: usize| {
        let item = &items[at];
        item.decode_tok_s.is_some() && !item.tiny_for_host && stays_in_memory(hw, item) && runs(item)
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
