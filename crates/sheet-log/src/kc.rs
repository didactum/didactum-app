//! Unified open Knowledge-Component (KC) Graph for Living Sheet v1.
//!
//! Unifies:
//! - Misconception lifecycle (`suspected -> active -> challenged -> repaired -> verified`)
//! - Prerequisite & analogy edges plus mastered analogy bridges
//! - Scaffold fading levels (`L0..=L5`)
//! - Retrievability scheduling via FSRS-style power-law forgetting curve
//!   `R(t, S) = (1 + F * t / S)^C`, explicitly preserving cold-start prior provenance and
//!   refusing to claim fitted weights without sufficient real cold-review logs
//! - Learner contestability (`inspect_kc`, `contest_kc(id, note)`)
//! - Deterministic seeded isomorphic [`VariantTemplate`] instantiation (fresh coefficients,
//!   swapped labels/skins, flipped lie position)
//! - Recent-forms anti-rut tracker (`last_forms(n) -> Vec<String>`)

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, VecDeque};

/// Standard FSRS-4.5/5 power-law decay exponent `C = -0.5`.
pub const DEFAULT_FSRS_DECAY_C: f64 = -0.5;
/// Standard FSRS-4.5/5 scaling factor `F = 19 / 81` so `R(S, S) = (1 + 19/81)^(-0.5) = 0.9`.
pub const DEFAULT_FSRS_FACTOR_F: f64 = 19.0 / 81.0;
/// Minimum genuine cold reviews (elapsed >= 1 day) required before claiming fitted parameters.
pub const DEFAULT_MIN_COLD_REVIEWS_FOR_FIT: u32 = 20;
/// Default maximum history retained by the recent-forms anti-rut tracker.
pub const MAX_FORM_HISTORY: usize = 128;

/// Misconception lifecycle stages.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MisconceptionStage {
    Suspected,
    Active,
    Challenged,
    Repaired,
    Verified,
}

impl MisconceptionStage {
    pub fn next(self) -> Self {
        match self {
            Self::Suspected => Self::Active,
            Self::Active => Self::Challenged,
            Self::Challenged => Self::Repaired,
            Self::Repaired => Self::Verified,
            Self::Verified => Self::Verified,
        }
    }

    pub fn is_valid_transition(self, target: Self) -> bool {
        if self == target {
            return true;
        }
        matches!(
            (self, target),
            (Self::Suspected, Self::Active | Self::Challenged | Self::Repaired)
                | (Self::Active, Self::Challenged | Self::Repaired)
                | (Self::Challenged, Self::Repaired | Self::Active)
                | (Self::Repaired, Self::Verified | Self::Active)
                | (Self::Verified, Self::Challenged | Self::Active)
        )
    }
}

/// Tracked misconception attached to a KC node.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MisconceptionRecord {
    pub id: String,
    pub kc_id: String,
    pub description: String,
    pub stage: MisconceptionStage,
    pub evidence_count: u32,
    pub last_updated_ms: u64,
}

/// Scaffold fading progression from full worked example (`L0`) to unassisted mastery (`L5`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum ScaffoldLevel {
    L0 = 0,
    L1 = 1,
    L2 = 2,
    L3 = 3,
    L4 = 4,
    L5 = 5,
}

impl ScaffoldLevel {
    pub fn as_u8(self) -> u8 {
        self as u8
    }

    pub fn from_u8(v: u8) -> Self {
        match v {
            0 => Self::L0,
            1 => Self::L1,
            2 => Self::L2,
            3 => Self::L3,
            4 => Self::L4,
            _ => Self::L5,
        }
    }

    pub fn fade_up(self) -> Self {
        Self::from_u8(self.as_u8().saturating_add(1).min(5))
    }

    pub fn step_back(self) -> Self {
        Self::from_u8(self.as_u8().saturating_sub(1))
    }
}

/// Relationship edge type in the KC graph.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EdgeKind {
    Prerequisite,
    Analogy,
}

/// Directed edge between two KCs (`from` -> `to`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct KcEdge {
    pub from: String,
    pub to: String,
    pub kind: EdgeKind,
    pub weight: f64,
}

/// An explicit analogy bridge linking a familiar source domain to a target KC.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AnalogyBridge {
    pub source_domain: String,
    pub target_kc_id: String,
    pub mapping_summary: String,
    pub mastered: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mastered_at_ms: Option<u64>,
}

/// Honest provenance of retrievability curve parameters.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ParameterProvenance {
    /// Unfitted cold-start prior parameters (default until enough cold reviews accrue).
    ColdStartPrior,
    /// Personalized fit derived from `review_count` genuine cold reviews (`elapsed >= 1 day`).
    FittedFromColdReviews { review_count: u32 },
}

/// FSRS-style power-law forgetting curve parameters `R(t, S) = (1 + F * t / S)^C`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MemoryParams {
    pub factor_f: f64,
    pub decay_c: f64,
    pub default_stability_days: f64,
    pub default_difficulty: f64,
    pub provenance: ParameterProvenance,
    pub min_cold_reviews_for_fit: u32,
}

impl Default for MemoryParams {
    fn default() -> Self {
        Self {
            factor_f: DEFAULT_FSRS_FACTOR_F,
            decay_c: DEFAULT_FSRS_DECAY_C,
            default_stability_days: 1.0,
            default_difficulty: 5.0,
            provenance: ParameterProvenance::ColdStartPrior,
            min_cold_reviews_for_fit: DEFAULT_MIN_COLD_REVIEWS_FOR_FIT,
        }
    }
}

impl MemoryParams {
    /// Compute power-law retrievability `R(t, S) = (1 + F * t / S)^C` clamped to `[0.0, 1.0]`.
    pub fn retrievability(&self, elapsed_days: f64, stability_days: f64) -> f64 {
        let t = elapsed_days.max(0.0);
        let s = stability_days.max(1e-6);
        let base = 1.0 + self.factor_f * (t / s);
        base.powf(self.decay_c).clamp(0.0, 1.0)
    }

    /// Inverse interval (in days) until retrievability decays to `target_retention` in `(0, 1)`.
    pub fn interval_for_retention(&self, stability_days: f64, target_retention: f64) -> f64 {
        let r = target_retention.clamp(0.01, 0.9999);
        let s = stability_days.max(1e-6);
        let inv_c = 1.0 / self.decay_c;
        ((s / self.factor_f) * (r.powf(inv_c) - 1.0)).max(0.0)
    }

    /// Upgrade provenance to fitted ONLY when genuine cold-review logs meet the threshold.
    pub fn apply_fitted(
        &mut self,
        factor_f: f64,
        decay_c: f64,
        cold_review_count: u32,
    ) -> Result<(), KcError> {
        if cold_review_count < self.min_cold_reviews_for_fit {
            return Err(KcError::InsufficientColdReviews {
                have: cold_review_count,
                required: self.min_cold_reviews_for_fit,
            });
        }
        if !factor_f.is_finite() || factor_f <= 0.0 || !decay_c.is_finite() || decay_c >= 0.0 {
            return Err(KcError::InvalidMemoryParams);
        }
        self.factor_f = factor_f;
        self.decay_c = decay_c;
        self.provenance = ParameterProvenance::FittedFromColdReviews {
            review_count: cold_review_count,
        };
        Ok(())
    }
}

/// Learner review outcome rating.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewRating {
    Again,
    Hard,
    Good,
    Easy,
}

/// Optional directional intent when a learner contests a KC estimate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContestDirection {
    /// Recalibrate conservatively toward neutral and mark for fresh check.
    Recalibrate,
    /// Learner believes they understand this better than estimated.
    Underestimated,
    /// Learner believes the system overestimates their comfort and wants more support.
    Overestimated,
}

/// Audit log entry for a learner contestation of a KC estimate.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ContestRecord {
    pub note: String,
    pub direction: ContestDirection,
    pub previous_mastery: f64,
    pub new_mastery: f64,
    pub previous_scaffold: ScaffoldLevel,
    pub new_scaffold: ScaffoldLevel,
}

/// Receipt returned by [`KcGraph::contest_kc`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct KcContestReceipt {
    pub kc_id: String,
    pub record: ContestRecord,
    pub needs_recalibration: bool,
}

/// One knowledge-component node in the open learner model.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct KcNode {
    pub id: String,
    pub label: String,
    /// Open learner-inspectable mastery estimate in `[0.0, 1.0]`.
    pub mastery_estimate: f64,
    pub scaffold: ScaffoldLevel,
    /// Memory stability `S` in days.
    pub stability_days: f64,
    /// Difficulty `D` in `[1.0, 10.0]`.
    pub difficulty: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_review_ms: Option<u64>,
    pub review_count: u32,
    /// Count of genuine delayed cold reviews (`elapsed >= 1 day`).
    pub cold_review_count: u32,
    pub needs_recalibration: bool,
    pub contestations: Vec<ContestRecord>,
}

/// Transparent learner-facing inspection view of a KC node.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct KcInspection {
    pub kc_id: String,
    pub label: String,
    pub mastery_estimate: f64,
    pub scaffold: ScaffoldLevel,
    pub stability_days: f64,
    pub retrievability: f64,
    pub parameter_provenance: ParameterProvenance,
    pub cold_review_count: u32,
    pub needs_recalibration: bool,
    pub active_misconceptions: Vec<MisconceptionRecord>,
    pub mastered_bridges: Vec<AnalogyBridge>,
    pub contestations: Vec<ContestRecord>,
}

/// Specification for a single substitutable parameter in a [`VariantTemplate`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ParamSpec {
    IntRange {
        min: i64,
        max: i64,
        #[serde(default)]
        exclude: Vec<i64>,
    },
    FloatRange {
        min: f64,
        max: f64,
        step: f64,
    },
    Choice {
        options: Vec<String>,
    },
}

/// A group of variable/entity slots whose labels are deterministically swapped/permuted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LabelSwapGroup {
    pub slots: Vec<String>,
    pub label_sets: Vec<Vec<String>>,
}

/// Lie-hunt position selector that flips away from the previous position on delayed review.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LieSlot {
    pub placeholder: String,
    pub candidates: Vec<String>,
}

/// Isomorphic variant template generating fresh deterministic concept tests (never scene memorization).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VariantTemplate {
    pub template_id: String,
    pub kc_id: String,
    pub body_template: String,
    #[serde(default)]
    pub params: BTreeMap<String, ParamSpec>,
    #[serde(default)]
    pub skins: Vec<String>,
    #[serde(default)]
    pub label_swaps: Vec<LabelSwapGroup>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lie_slot: Option<LieSlot>,
}

/// Concrete deterministically instantiated variant ready for review rendering.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RenderedVariant {
    pub template_id: String,
    pub kc_id: String,
    pub seed: u64,
    pub rendered_body: String,
    pub chosen_params: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chosen_skin: Option<String>,
    pub label_map: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lie_position: Option<String>,
}

impl VariantTemplate {
    /// Deterministically substitute parameters, skin, swapped labels, and flipped lie position.
    ///
    /// Passing `avoid_lie_pos = Some(prev)` guarantees the new lie position differs from `prev`
    /// whenever at least two candidate positions exist.
    pub fn instantiate(&self, seed: u64, avoid_lie_pos: Option<&str>) -> RenderedVariant {
        let mut rng = SplitMix64::new(seed ^ fnv1a_64(self.template_id.as_bytes()));
        let mut chosen_params = BTreeMap::new();
        let mut rendered = self.body_template.clone();

        for (name, spec) in &self.params {
            let val = match spec {
                ParamSpec::IntRange { min, max, exclude } => {
                    let lo = (*min).min(*max);
                    let hi = (*min).max(*max);
                    let allowed: Vec<i64> =
                        (lo..=hi).filter(|v| !exclude.contains(v)).collect();
                    if allowed.is_empty() {
                        lo.to_string()
                    } else {
                        let pick = allowed[rng.next_usize(allowed.len())];
                        pick.to_string()
                    }
                }
                ParamSpec::FloatRange { min, max, step } => {
                    let lo = min.min(*max);
                    let hi = min.max(*max);
                    let st = if step.is_finite() && *step > 0.0 { *step } else { 1.0 };
                    let count = (((hi - lo) / st).floor() as usize).saturating_add(1).max(1);
                    let idx = rng.next_usize(count);
                    let v = (lo + (idx as f64) * st).min(hi);
                    fmt_variant_float(v)
                }
                ParamSpec::Choice { options } => {
                    if options.is_empty() {
                        String::new()
                    } else {
                        options[rng.next_usize(options.len())].clone()
                    }
                }
            };
            rendered = rendered.replace(&format!("{{{{{name}}}}}"), &val);
            chosen_params.insert(name.clone(), val);
        }

        let chosen_skin = if self.skins.is_empty() {
            None
        } else {
            let skin = self.skins[rng.next_usize(self.skins.len())].clone();
            rendered = rendered.replace("{{skin}}", &skin);
            Some(skin)
        };

        let mut label_map = BTreeMap::new();
        for group in &self.label_swaps {
            if group.slots.is_empty() || group.label_sets.is_empty() {
                continue;
            }
            let mut chosen_set =
                group.label_sets[rng.next_usize(group.label_sets.len())].clone();
            // Deterministically Fisher-Yates shuffle the chosen label set for swapped labels.
            if chosen_set.len() > 1 {
                for i in (1..chosen_set.len()).rev() {
                    let j = rng.next_usize(i + 1);
                    chosen_set.swap(i, j);
                }
            }
            for (slot, label) in group.slots.iter().zip(chosen_set.iter()) {
                rendered = rendered.replace(&format!("{{{{{slot}}}}}"), label);
                label_map.insert(slot.clone(), label.clone());
            }
        }

        let lie_position = self.lie_slot.as_ref().and_then(|slot| {
            if slot.candidates.is_empty() {
                return None;
            }
            let filtered: Vec<&String> = match avoid_lie_pos {
                Some(prev) if slot.candidates.len() >= 2 => {
                    let f: Vec<&String> =
                        slot.candidates.iter().filter(|c| c.as_str() != prev).collect();
                    if f.is_empty() {
                        slot.candidates.iter().collect()
                    } else {
                        f
                    }
                }
                _ => slot.candidates.iter().collect(),
            };
            let picked = filtered[rng.next_usize(filtered.len())].clone();
            rendered = rendered.replace(&format!("{{{{{}}}}}", slot.placeholder), &picked);
            Some(picked)
        });

        RenderedVariant {
            template_id: self.template_id.clone(),
            kc_id: self.kc_id.clone(),
            seed,
            rendered_body: rendered,
            chosen_params,
            chosen_skin,
            label_map,
            lie_position,
        }
    }
}

/// Recent-forms anti-rut tracker preventing repetitive presentation forms.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct FormHistory {
    entries: VecDeque<String>,
}

impl FormHistory {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn record(&mut self, form_id: impl Into<String>) {
        let form = form_id.into();
        if form.trim().is_empty() {
            return;
        }
        if self.entries.len() >= MAX_FORM_HISTORY {
            self.entries.pop_front();
        }
        self.entries.push_back(form);
    }

    /// Return up to the `n` most recently used form IDs in chronological order (oldest -> newest).
    pub fn last_forms(&self, n: usize) -> Vec<String> {
        if n == 0 || self.entries.is_empty() {
            return Vec::new();
        }
        let start = self.entries.len().saturating_sub(n);
        self.entries.iter().skip(start).cloned().collect()
    }

    /// Returns `true` if `form_id` appears in the last `window` turns.
    pub fn is_recent(&self, form_id: &str, window: usize) -> bool {
        self.last_forms(window).iter().any(|f| f == form_id)
    }

    /// Pick the first candidate form not used in the last `window` turns (falls back to first candidate).
    pub fn suggest_fresh<'a>(&self, candidates: &'a [&'a str], window: usize) -> Option<&'a str> {
        let recent = self.last_forms(window);
        candidates
            .iter()
            .copied()
            .find(|c| !recent.iter().any(|r| r == c))
            .or_else(|| candidates.first().copied())
    }
}

/// Errors produced by [`KcGraph`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KcError {
    NotFound(String),
    MisconceptionNotFound(String),
    InvalidMisconceptionTransition { from: MisconceptionStage, to: MisconceptionStage },
    InsufficientColdReviews { have: u32, required: u32 },
    InvalidMemoryParams,
}

impl std::fmt::Display for KcError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFound(id) => write!(f, "unknown KC {id:?}"),
            Self::MisconceptionNotFound(id) => write!(f, "unknown misconception {id:?}"),
            Self::InvalidMisconceptionTransition { from, to } => {
                write!(f, "invalid misconception transition {from:?} -> {to:?}")
            }
            Self::InsufficientColdReviews { have, required } => write!(
                f,
                "refusing to claim fitted weights with only {have} cold reviews (need {required})"
            ),
            Self::InvalidMemoryParams => write!(f, "invalid FSRS memory parameters"),
        }
    }
}

impl std::error::Error for KcError {}

/// Unified open Knowledge-Component graph.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct KcGraph {
    params: MemoryParams,
    nodes: BTreeMap<String, KcNode>,
    edges: Vec<KcEdge>,
    misconceptions: BTreeMap<String, MisconceptionRecord>,
    bridges: Vec<AnalogyBridge>,
    variants: BTreeMap<String, VariantTemplate>,
    forms: FormHistory,
}

impl KcGraph {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn memory_params(&self) -> &MemoryParams {
        &self.params
    }

    pub fn memory_params_mut(&mut self) -> &mut MemoryParams {
        &mut self.params
    }

    pub fn upsert_kc(&mut self, id: impl Into<String>, label: impl Into<String>) -> &mut KcNode {
        let id = id.into();
        let label = label.into();
        let default_s = self.params.default_stability_days;
        let default_d = self.params.default_difficulty;
        self.nodes.entry(id.clone()).or_insert_with(|| KcNode {
            id,
            label,
            mastery_estimate: 0.25,
            scaffold: ScaffoldLevel::L0,
            stability_days: default_s,
            difficulty: default_d,
            last_review_ms: None,
            review_count: 0,
            cold_review_count: 0,
            needs_recalibration: false,
            contestations: Vec::new(),
        })
    }

    pub fn get_kc(&self, id: &str) -> Option<&KcNode> {
        self.nodes.get(id)
    }

    pub fn add_edge(
        &mut self,
        from: impl Into<String>,
        to: impl Into<String>,
        kind: EdgeKind,
        weight: f64,
    ) {
        self.edges.push(KcEdge {
            from: from.into(),
            to: to.into(),
            kind,
            weight: weight.clamp(0.0, 1.0),
        });
    }

    pub fn prerequisites_of(&self, kc_id: &str) -> Vec<&str> {
        self.edges
            .iter()
            .filter(|e| e.kind == EdgeKind::Prerequisite && e.to == kc_id)
            .map(|e| e.from.as_str())
            .collect()
    }

    pub fn analogies_for(&self, kc_id: &str) -> Vec<&str> {
        self.edges
            .iter()
            .filter(|e| e.kind == EdgeKind::Analogy && (e.to == kc_id || e.from == kc_id))
            .map(|e| if e.to == kc_id { e.from.as_str() } else { e.to.as_str() })
            .collect()
    }

    pub fn record_misconception(
        &mut self,
        id: impl Into<String>,
        kc_id: impl Into<String>,
        description: impl Into<String>,
        now_ms: u64,
    ) -> Result<&MisconceptionRecord, KcError> {
        let kc_id = kc_id.into();
        if !self.nodes.contains_key(&kc_id) {
            return Err(KcError::NotFound(kc_id));
        }
        let id = id.into();
        let entry = self.misconceptions.entry(id.clone()).or_insert_with(|| MisconceptionRecord {
            id: id.clone(),
            kc_id,
            description: description.into(),
            stage: MisconceptionStage::Suspected,
            evidence_count: 0,
            last_updated_ms: now_ms,
        });
        entry.evidence_count += 1;
        entry.last_updated_ms = now_ms;
        Ok(entry)
    }

    pub fn transition_misconception(
        &mut self,
        misconception_id: &str,
        next_stage: MisconceptionStage,
        now_ms: u64,
    ) -> Result<&MisconceptionRecord, KcError> {
        let Some(rec) = self.misconceptions.get_mut(misconception_id) else {
            return Err(KcError::MisconceptionNotFound(misconception_id.to_string()));
        };
        if !rec.stage.is_valid_transition(next_stage) {
            return Err(KcError::InvalidMisconceptionTransition {
                from: rec.stage,
                to: next_stage,
            });
        }
        rec.stage = next_stage;
        rec.last_updated_ms = now_ms;
        Ok(rec)
    }

    pub fn add_analogy_bridge(
        &mut self,
        source_domain: impl Into<String>,
        target_kc_id: impl Into<String>,
        mapping_summary: impl Into<String>,
    ) -> Result<(), KcError> {
        let target_kc_id = target_kc_id.into();
        if !self.nodes.contains_key(&target_kc_id) {
            return Err(KcError::NotFound(target_kc_id));
        }
        self.bridges.push(AnalogyBridge {
            source_domain: source_domain.into(),
            target_kc_id,
            mapping_summary: mapping_summary.into(),
            mastered: false,
            mastered_at_ms: None,
        });
        Ok(())
    }

    pub fn mark_bridge_mastered(
        &mut self,
        source_domain: &str,
        target_kc_id: &str,
        now_ms: u64,
    ) -> bool {
        if let Some(b) = self
            .bridges
            .iter_mut()
            .find(|b| b.source_domain == source_domain && b.target_kc_id == target_kc_id)
        {
            b.mastered = true;
            b.mastered_at_ms = Some(now_ms);
            true
        } else {
            false
        }
    }

    pub fn mastered_bridges_for(&self, kc_id: &str) -> Vec<&AnalogyBridge> {
        self.bridges
            .iter()
            .filter(|b| b.target_kc_id == kc_id && b.mastered)
            .collect()
    }

    /// Compute current retrievability `R(t, S) = (1 + F * t / S)^C` for `kc_id` at `now_ms`.
    pub fn retrievability_at(&self, kc_id: &str, now_ms: u64) -> Result<f64, KcError> {
        let Some(node) = self.nodes.get(kc_id) else {
            return Err(KcError::NotFound(kc_id.to_string()));
        };
        let elapsed_days = match node.last_review_ms {
            Some(prev) => now_ms.saturating_sub(prev) as f64 / 86_400_000.0,
            None => 0.0,
        };
        Ok(self.params.retrievability(elapsed_days, node.stability_days))
    }

    /// Record a review, updating stability `S`, difficulty `D`, scaffold fading level (`L0..=L5`),
    /// mastery estimate, and cold-review counter (only incremented when `elapsed_days >= 1.0`).
    pub fn record_review(
        &mut self,
        kc_id: &str,
        rating: ReviewRating,
        now_ms: u64,
    ) -> Result<&KcNode, KcError> {
        let elapsed_days = {
            let Some(node) = self.nodes.get(kc_id) else {
                return Err(KcError::NotFound(kc_id.to_string()));
            };
            match node.last_review_ms {
                Some(prev) => now_ms.saturating_sub(prev) as f64 / 86_400_000.0,
                None => 0.0,
            }
        };

        let r = self.params.retrievability(elapsed_days, self.nodes[kc_id].stability_days);
        let node = self.nodes.get_mut(kc_id).expect("checked above");
        node.review_count += 1;
        if node.last_review_ms.is_some() && elapsed_days >= 1.0 {
            node.cold_review_count += 1;
        }
        node.last_review_ms = Some(now_ms);
        node.needs_recalibration = false;

        match rating {
            ReviewRating::Again => {
                node.stability_days = (node.stability_days * 0.45).max(0.25);
                node.difficulty = (node.difficulty + 0.8).min(10.0);
                node.mastery_estimate = (node.mastery_estimate - 0.15).max(0.05);
                node.scaffold = node.scaffold.step_back();
            }
            ReviewRating::Hard => {
                node.stability_days = (node.stability_days * 1.15).max(0.5);
                node.difficulty = (node.difficulty + 0.25).min(10.0);
                node.mastery_estimate = (node.mastery_estimate + 0.04).min(0.95);
            }
            ReviewRating::Good => {
                // Desirable difficulty bonus: recalling at lower R boosts stability more.
                let gain = 1.6 + (1.0 - r) * 1.4;
                node.stability_days = (node.stability_days * gain).min(3650.0);
                node.difficulty = (node.difficulty - 0.15).max(1.0);
                node.mastery_estimate = (node.mastery_estimate + 0.12).min(0.98);
                node.scaffold = node.scaffold.fade_up();
            }
            ReviewRating::Easy => {
                let gain = 2.2 + (1.0 - r) * 1.8;
                node.stability_days = (node.stability_days * gain).min(3650.0);
                node.difficulty = (node.difficulty - 0.45).max(1.0);
                node.mastery_estimate = (node.mastery_estimate + 0.2).min(0.99);
                node.scaffold = node.scaffold.fade_up();
            }
        }

        Ok(node)
    }

    /// Return KCs whose retrievability at `now_ms` has fallen to or below `target_retention`,
    /// ordered most urgent (lowest retrievability) first.
    pub fn due_kcs(&self, now_ms: u64, target_retention: f64) -> Vec<(String, f64)> {
        let mut due = Vec::new();
        for (id, node) in &self.nodes {
            if node.last_review_ms.is_none() {
                continue;
            }
            if let Ok(r) = self.retrievability_at(id, now_ms) {
                if r <= target_retention {
                    due.push((id.clone(), r));
                }
            }
        }
        due.sort_by(|a, b| a.1.total_cmp(&b.1).then_with(|| a.0.cmp(&b.0)));
        due
    }

    /// Total genuine cold reviews accumulated across all KCs in this graph.
    pub fn total_cold_reviews(&self) -> u32 {
        self.nodes.values().map(|n| n.cold_review_count).sum()
    }

    /// Attempt to upgrade memory parameters to fitted weights — fails unless enough real cold
    /// reviews exist in this graph.
    pub fn try_fit_memory_params(&mut self, factor_f: f64, decay_c: f64) -> Result<(), KcError> {
        let cold = self.total_cold_reviews();
        self.params.apply_fitted(factor_f, decay_c, cold)
    }

    /// Transparent learner inspection of any KC node.
    pub fn inspect_kc(&self, kc_id: &str, now_ms: u64) -> Result<KcInspection, KcError> {
        let Some(node) = self.nodes.get(kc_id) else {
            return Err(KcError::NotFound(kc_id.to_string()));
        };
        let retrievability = self.retrievability_at(kc_id, now_ms)?;
        let active_misconceptions = self
            .misconceptions
            .values()
            .filter(|m| m.kc_id == kc_id && m.stage != MisconceptionStage::Verified)
            .cloned()
            .collect();
        let mastered_bridges = self.mastered_bridges_for(kc_id).into_iter().cloned().collect();
        Ok(KcInspection {
            kc_id: node.id.clone(),
            label: node.label.clone(),
            mastery_estimate: node.mastery_estimate,
            scaffold: node.scaffold,
            stability_days: node.stability_days,
            retrievability,
            parameter_provenance: self.params.provenance,
            cold_review_count: node.cold_review_count,
            needs_recalibration: node.needs_recalibration,
            active_misconceptions,
            mastered_bridges,
            contestations: node.contestations.clone(),
        })
    }

    /// Contest a KC estimate with a learner note (`contest_kc(id, note)`).
    ///
    /// Infers direction from clear phrasing if present ("too easy"/"already know" vs
    /// "too hard"/"don't get"), otherwise recalibrates conservatively toward neutral,
    /// demotes assumed `Active` misconceptions to `Challenged`, and logs an auditable receipt.
    pub fn contest_kc(
        &mut self,
        kc_id: &str,
        note: impl Into<String>,
    ) -> Result<KcContestReceipt, KcError> {
        let note = note.into();
        let lower = note.to_ascii_lowercase();
        let direction = if lower.contains("too easy")
            || lower.contains("already know")
            || lower.contains("mastered")
            || lower.contains("underestimat")
        {
            ContestDirection::Underestimated
        } else if lower.contains("too hard")
            || lower.contains("confused")
            || lower.contains("don't get")
            || lower.contains("overestimat")
        {
            ContestDirection::Overestimated
        } else {
            ContestDirection::Recalibrate
        };
        self.contest_kc_with_direction(kc_id, note, direction)
    }

    /// Contest a KC estimate with an explicit [`ContestDirection`].
    pub fn contest_kc_with_direction(
        &mut self,
        kc_id: &str,
        note: impl Into<String>,
        direction: ContestDirection,
    ) -> Result<KcContestReceipt, KcError> {
        let Some(node) = self.nodes.get_mut(kc_id) else {
            return Err(KcError::NotFound(kc_id.to_string()));
        };
        let previous_mastery = node.mastery_estimate;
        let previous_scaffold = node.scaffold;

        match direction {
            ContestDirection::Underestimated => {
                node.mastery_estimate = (node.mastery_estimate + 0.2).min(0.85);
                node.scaffold = node.scaffold.fade_up();
            }
            ContestDirection::Overestimated => {
                node.mastery_estimate = (node.mastery_estimate - 0.2).max(0.15);
                node.scaffold = node.scaffold.step_back();
            }
            ContestDirection::Recalibrate => {
                // Move gently toward 0.50 neutral calibration point.
                node.mastery_estimate = (node.mastery_estimate * 0.5 + 0.25).clamp(0.15, 0.85);
            }
        }
        node.needs_recalibration = true;

        let record = ContestRecord {
            note: note.into(),
            direction,
            previous_mastery,
            new_mastery: node.mastery_estimate,
            previous_scaffold,
            new_scaffold: node.scaffold,
        };
        node.contestations.push(record.clone());

        // Never keep an unverified "Active" misconception assumption once the learner contests it;
        // shift to `Challenged` so the tutor verifies with a fresh probe instead.
        for m in self.misconceptions.values_mut() {
            if m.kc_id == kc_id && m.stage == MisconceptionStage::Active {
                m.stage = MisconceptionStage::Challenged;
            }
        }

        Ok(KcContestReceipt { kc_id: kc_id.to_string(), record, needs_recalibration: true })
    }

    pub fn register_variant(&mut self, template: VariantTemplate) {
        self.variants.insert(template.template_id.clone(), template);
    }

    pub fn instantiate_variant(
        &self,
        template_id: &str,
        seed: u64,
        avoid_lie_pos: Option<&str>,
    ) -> Option<RenderedVariant> {
        self.variants
            .get(template_id)
            .map(|tpl| tpl.instantiate(seed, avoid_lie_pos))
    }

    /// Record a form used on a turn for anti-rut tracking.
    pub fn record_form_use(&mut self, form_id: impl Into<String>) {
        self.forms.record(form_id);
    }

    /// Return up to the `n` most recently used presentation forms (`last_forms(n) -> Vec<String>`).
    pub fn last_forms(&self, n: usize) -> Vec<String> {
        self.forms.last_forms(n)
    }

    pub fn form_history(&self) -> &FormHistory {
        &self.forms
    }
}

/// Deterministic 64-bit SplitMix64 PRNG (zero external RNG dependencies).
struct SplitMix64 {
    state: u64,
}

impl SplitMix64 {
    fn new(seed: u64) -> Self {
        Self { state: seed }
    }

    fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn next_usize(&mut self, bound: usize) -> usize {
        if bound <= 1 {
            0
        } else {
            (self.next_u64() as usize) % bound
        }
    }
}

fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash = 0xCBF2_9CE4_8422_2325u64;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0000_0100_0000_01B3);
    }
    hash
}

fn fmt_variant_float(v: f64) -> String {
    let rounded = (v * 1000.0).round() / 1000.0;
    let normalized = if rounded == 0.0 { 0.0 } else { rounded };
    let mut s = format!("{normalized:.3}");
    while s.contains('.') && s.ends_with('0') {
        s.pop();
    }
    if s.ends_with('.') {
        s.pop();
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn misconception_lifecycle_edges_bridges_and_scaffold_fading() {
        let mut g = KcGraph::new();
        g.upsert_kc("trig.unit_circle", "Unit Circle");
        g.upsert_kc("waves.phase", "Wave Phase");
        g.add_edge("trig.unit_circle", "waves.phase", EdgeKind::Prerequisite, 1.0);
        g.add_edge("clock.hands", "waves.phase", EdgeKind::Analogy, 0.8);
        assert_eq!(g.prerequisites_of("waves.phase"), vec!["trig.unit_circle"]);
        assert_eq!(g.analogies_for("waves.phase"), vec!["clock.hands"]);

        g.add_analogy_bridge("clock", "waves.phase", "Clock angle maps to phase offset")
            .unwrap();
        assert!(g.mark_bridge_mastered("clock", "waves.phase", 10_000));
        assert_eq!(g.mastered_bridges_for("waves.phase").len(), 1);

        // Full misconception lifecycle: suspected -> active -> challenged -> repaired -> verified
        g.record_misconception("m1", "waves.phase", "Shifts left vs right swapped", 1_000)
            .unwrap();
        for stage in [
            MisconceptionStage::Active,
            MisconceptionStage::Challenged,
            MisconceptionStage::Repaired,
            MisconceptionStage::Verified,
        ] {
            let rec = g.transition_misconception("m1", stage, 2_000).unwrap();
            assert_eq!(rec.stage, stage);
        }

        // Scaffold fades L0 -> L5 on Good reviews and steps back on Again.
        let mut t = 0u64;
        for expected in 1..=5u8 {
            t += 86_400_000 * 2;
            let node = g.record_review("waves.phase", ReviewRating::Good, t).unwrap();
            assert_eq!(node.scaffold, ScaffoldLevel::from_u8(expected));
        }
        t += 86_400_000 * 2;
        let stepped = g.record_review("waves.phase", ReviewRating::Again, t).unwrap();
        assert_eq!(stepped.scaffold, ScaffoldLevel::L4);
    }

    #[test]
    fn fsrs_forgetting_curve_and_honest_cold_start_provenance() {
        let mut g = KcGraph::new();
        g.upsert_kc("calc.chain_rule", "Chain Rule");
        assert_eq!(g.memory_params().provenance, ParameterProvenance::ColdStartPrior);

        // Power-law identity: R(0, S) == 1.0 and R(S, S) == 0.9 with default F=19/81, C=-0.5.
        let r0 = g.memory_params().retrievability(0.0, 5.0);
        let rs = g.memory_params().retrievability(5.0, 5.0);
        let r_later = g.memory_params().retrievability(20.0, 5.0);
        assert!((r0 - 1.0).abs() < 1e-9);
        assert!((rs - 0.9).abs() < 1e-9);
        assert!(r_later < rs);

        let inv = g.memory_params().interval_for_retention(5.0, 0.9);
        assert!((inv - 5.0).abs() < 1e-6);

        // Must refuse to claim fitted weights without enough genuine cold reviews!
        let err = g.try_fit_memory_params(0.25, -0.45).unwrap_err();
        assert!(matches!(err, KcError::InsufficientColdReviews { have: 0, required: 20 }));
        assert_eq!(g.memory_params().provenance, ParameterProvenance::ColdStartPrior);

        // Same-session reviews (< 1 day) must NOT count as cold reviews.
        let mut t = 1_000_000u64;
        for _ in 0..25 {
            g.record_review("calc.chain_rule", ReviewRating::Good, t).unwrap();
            t += 60_000; // 1 minute later
        }
        assert_eq!(g.total_cold_reviews(), 0);
        assert!(g.try_fit_memory_params(0.25, -0.45).is_err());

        // 20 genuine delayed cold reviews (>= 1 day apart) unlock fitting honestly.
        for _ in 0..20 {
            t += 86_400_000 * 2;
            g.record_review("calc.chain_rule", ReviewRating::Good, t).unwrap();
        }
        assert_eq!(g.total_cold_reviews(), 20);
        g.try_fit_memory_params(0.25, -0.45).unwrap();
        assert_eq!(
            g.memory_params().provenance,
            ParameterProvenance::FittedFromColdReviews { review_count: 20 }
        );
    }

    #[test]
    fn learner_can_inspect_and_contest_kc_cleanly() {
        let mut g = KcGraph::new();
        g.upsert_kc("prob.bayes", "Bayes Theorem");
        g.record_misconception("m_base", "prob.bayes", "Ignores base rate", 100)
            .unwrap();
        g.transition_misconception("m_base", MisconceptionStage::Active, 200)
            .unwrap();

        let before = g.inspect_kc("prob.bayes", 300).unwrap();
        assert_eq!(before.active_misconceptions[0].stage, MisconceptionStage::Active);

        let receipt = g
            .contest_kc("prob.bayes", "Too easy — I already know Bayes updates")
            .unwrap();
        assert!(receipt.needs_recalibration);
        assert!(receipt.record.new_mastery > receipt.record.previous_mastery);
        assert_eq!(receipt.record.new_scaffold, ScaffoldLevel::L1);

        let after = g.inspect_kc("prob.bayes", 400).unwrap();
        assert_eq!(after.contestations.len(), 1);
        // Active misconception demoted to Challenged for fresh verification.
        assert_eq!(after.active_misconceptions[0].stage, MisconceptionStage::Challenged);
    }

    #[test]
    fn variant_template_is_deterministic_and_flips_lie_position() {
        let mut params = BTreeMap::new();
        params.insert(
            "a".into(),
            ParamSpec::IntRange { min: -4, max: 4, exclude: vec![0] },
        );
        params.insert(
            "k".into(),
            ParamSpec::FloatRange { min: 0.5, max: 3.0, step: 0.5 },
        );
        let tpl = VariantTemplate {
            template_id: "deriv-lie".into(),
            kc_id: "calc.power_rule".into(),
            body_template: "skin={{skin}} fn={{var1}}({{var2}})={{a}}*{{var2}}^{{k}} lie={{lie_pos}}"
                .into(),
            params,
            skins: vec!["pendulum".into(), "spring".into(), "guitar".into()],
            label_swaps: vec![LabelSwapGroup {
                slots: vec!["var1".into(), "var2".into()],
                label_sets: vec![
                    vec!["f".into(), "x".into()],
                    vec!["g".into(), "t".into()],
                    vec!["h".into(), "u".into()],
                ],
            }],
            lie_slot: Some(LieSlot {
                placeholder: "lie_pos".into(),
                candidates: vec!["s1".into(), "s2".into(), "s3".into(), "s4".into()],
            }),
        };

        let v1 = tpl.instantiate(42, None);
        let v1_repeat = tpl.instantiate(42, None);
        assert_eq!(v1, v1_repeat, "same seed must be 100% deterministic");
        assert_ne!(v1.chosen_params["a"], "0", "excluded coefficient must never appear");
        assert!(!v1.rendered_body.contains("{{"));

        // Delayed review passing previous lie position MUST flip the lie position!
        let prev_lie = v1.lie_position.as_deref().unwrap();
        for seed in 1u64..=30 {
            let v_next = tpl.instantiate(seed, Some(prev_lie));
            assert_ne!(
                v_next.lie_position.as_deref(),
                Some(prev_lie),
                "delayed review must flip lie position away from {prev_lie}"
            );
        }
    }

    #[test]
    fn recent_forms_anti_rut_tracker_works() {
        let mut g = KcGraph::new();
        for f in ["board", "plot", "music", "circuit", "board"] {
            g.record_form_use(f);
        }
        assert_eq!(g.last_forms(3), vec!["music", "circuit", "board"]);
        assert_eq!(g.last_forms(0), Vec::<String>::new());
        assert_eq!(
            g.form_history()
                .suggest_fresh(&["board", "circuit", "molecule"], 3),
            Some("molecule")
        );
    }
}
