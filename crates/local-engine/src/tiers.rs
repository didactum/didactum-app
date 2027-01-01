//! Fast, Balanced, Smart, Genius: which model each tier means on this Mac.
//!
//! A tier resolves to a model already on disk before it asks for a download, and to one that
//! leaves the learner's other apps room before one that only just fits.

use protocol::{HardwareProfile, ModelCatalogItem, ModelTier};

use crate::catalog::{
    catalog_entry, fits_comfortably, BRACKET_16, BRACKET_36, BRACKET_64, CATALOG, LIGHT_REPO_ID,
};
use crate::hardware::TIER_UNSUPPORTED;
use crate::recommend::{self, Pace};

/// The tier a Mac with this much memory (GiB) is offered first, aligned with loadable tier floors.
pub(crate) fn recommended_tier(total_ram_gb: f64) -> ModelTier {
    match total_ram_gb {
        ram if ram < BRACKET_16 => ModelTier::Fast,
        ram if ram < BRACKET_36 => ModelTier::Balanced,
        ram if ram < BRACKET_64 => ModelTier::Smart,
        _ => ModelTier::Genius,
    }
}

/// The tier of a model outside the catalog, by its weight on disk (GB). The edges sit between
/// the catalog's own tiers.
pub(crate) fn tier_for_size(size_gb: f64) -> Option<ModelTier> {
    match size_gb {
        gb if gb <= 0.0 => None,
        gb if gb < 5.5 => Some(ModelTier::Fast),
        gb if gb < 17.0 => Some(ModelTier::Balanced),
        gb if gb < 50.0 => Some(ModelTier::Smart),
        _ => Some(ModelTier::Genius),
    }
}

/// Mark each tier's pick in `items`, and the ones this Mac is recommended. `constrained` is a
/// 16 GB Mac short of memory right now; `runs` says whether anything here can run a model.
pub(crate) fn assign(
    hw: &HardwareProfile,
    pace: &Pace,
    constrained: bool,
    items: &mut [ModelCatalogItem],
    runs: impl Fn(&ModelCatalogItem) -> bool,
) {
    for item in items.iter_mut() {
        item.tier_picks.clear();
        item.recommended_for_host = false;
        item.deepest_for_host = false;
    }
    if hw.tier == TIER_UNSUPPORTED {
        return;
    }
    let mut picks = Vec::new();
    for tier in ModelTier::ALL {
        if let Some(at) = pick(hw, constrained, tier, items, &runs) {
            items[at].tier_picks.push(tier);
            picks.push((tier, at));
        }
    }
    // Speed is no guide while the Mac is swapping: its memory decides.
    let pace = if constrained { &Pace::default() } else { pace };
    recommend::mark(hw, pace, &picks, items, runs);
}

fn pick(
    hw: &HardwareProfile,
    constrained: bool,
    tier: ModelTier,
    items: &[ModelCatalogItem],
    runs: &impl Fn(&ModelCatalogItem) -> bool,
) -> Option<usize> {
    let rank = |item: &ModelCatalogItem| CATALOG.iter().position(|e| e.repo_id == item.repo_id);
    let best = items
        .iter()
        .enumerate()
        .filter(|(_, m)| m.tier == Some(tier) && !m.short_of_ram && runs(m))
        // A model of no known family is the learner's own: only they choose it.
        .filter(|(_, m)| catalog_entry(&m.repo_id).is_some() || !m.family_label.is_empty())
        .min_by_key(|(_, m)| {
            (
                // Only when there is nothing else, even when it is already here.
                recommend::tiny_for(hw.total_ram_gb, m),
                !m.installed,
                !fits_comfortably(hw, m),
                rank(m).unwrap_or(usize::MAX),
            )
        })
        .map(|(at, _)| at);
    // A 6+ GB download that then fails to load helps nobody: Fast and Balanced start lighter.
    let lighter = constrained
        && matches!(tier, ModelTier::Fast | ModelTier::Balanced)
        && best.is_some_and(|at| !items[at].installed);
    if lighter {
        let light = items
            .iter()
            .position(|m| m.repo_id == LIGHT_REPO_ID && runs(m));
        return light.or(best);
    }
    best
}
