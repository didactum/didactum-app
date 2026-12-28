//! Fast, Balanced, Smart, Genius: which model each tier means on this Mac.
//!
//! A tier resolves to a model already on disk before it asks for a download, and to one that
//! leaves the learner's other apps room before one that only just fits.

use protocol::{HardwareProfile, ModelCatalogItem, ModelTier};

use crate::catalog::{
    catalog_entry, fits_comfortably, BRACKET_16, BRACKET_24, BRACKET_48, CATALOG, LIGHT_REPO_ID,
};
use crate::hardware::TIER_UNSUPPORTED;

/// The tier a Mac with this much memory (GiB) is offered first.
pub(crate) fn recommended_tier(total_ram_gb: f64) -> ModelTier {
    match total_ram_gb {
        ram if ram < BRACKET_16 => ModelTier::Fast,
        ram if ram < BRACKET_24 => ModelTier::Balanced,
        ram if ram < BRACKET_48 => ModelTier::Smart,
        _ => ModelTier::Genius,
    }
}

/// The tier of a model outside the catalog, by its weight on disk (GB). The edges sit between
/// the catalog's own tiers.
pub(crate) fn tier_for_size(size_gb: f64) -> Option<ModelTier> {
    match size_gb {
        gb if gb <= 0.0 => None,
        gb if gb < 3.8 => Some(ModelTier::Fast),
        gb if gb < 7.5 => Some(ModelTier::Balanced),
        gb if gb < 18.0 => Some(ModelTier::Smart),
        _ => Some(ModelTier::Genius),
    }
}

/// Mark each tier's pick in `items`, and the pick this Mac is recommended. `constrained` is a
/// 16 GB Mac short of memory right now; `runs` says whether anything here can run a model.
pub(crate) fn assign(
    hw: &HardwareProfile,
    constrained: bool,
    items: &mut [ModelCatalogItem],
    runs: impl Fn(&ModelCatalogItem) -> bool,
) {
    for item in items.iter_mut() {
        item.tier_picks.clear();
        item.recommended_for_host = false;
    }
    if hw.tier == TIER_UNSUPPORTED {
        return;
    }
    let recommended = recommended_tier(hw.total_ram_gb);
    for tier in ModelTier::ALL {
        if let Some(at) = pick(hw, constrained, tier, items, &runs) {
            items[at].tier_picks.push(tier);
            items[at].recommended_for_host |= tier == recommended;
        }
    }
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
                !m.installed,
                !fits_comfortably(hw, m),
                rank(m).unwrap_or(usize::MAX),
            )
        })
        .map(|(at, _)| at);
    // A 6 GB download that then fails to load helps nobody: Balanced starts lighter.
    let lighter =
        constrained && tier == ModelTier::Balanced && best.is_some_and(|at| !items[at].installed);
    if lighter {
        let light = items
            .iter()
            .position(|m| m.repo_id == LIGHT_REPO_ID && runs(m));
        return light.or(best);
    }
    best
}
