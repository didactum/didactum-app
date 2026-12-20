//! Stable public types and trait boundaries for the Didactum Truth Kernel.
//!
//! External `0.1.x` crates (such as `symcas`) are wrapped behind these types so
//! upstream API churn never leaks into the rest of the workspace.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Computed truth value returned inside [`TruthVerdict::Verified`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum Value {
    /// Boolean result (e.g., equivalence or conservation confirmed).
    Bool(bool),
    /// Finite floating-point scalar.
    Number(f64),
    /// Exact rational value `num / den` (`den > 0`).
    ExactRational { num: i128, den: i128 },
    /// Canonical symbolic expression string.
    Expression(String),
    /// Physical quantity with SI dimension exponents `[L, M, T, I, Theta, N, J]`.
    Quantity {
        value: f64,
        si_value: f64,
        unit: String,
        dim: [i8; 7],
    },
    /// Chemical formula element counts plus optional metadata (e.g., depiction note).
    Formula {
        canonical: String,
        atoms: BTreeMap<String, i32>,
        charge: i32,
        depiction_note: String,
    },
    /// Balanced chemical equation with atom conservation counts.
    ChemicalEquation {
        formatted: String,
        atoms: BTreeMap<String, u64>,
        net_charge: i64,
    },
    /// Sampled 2D points or computed critical points `(x, y)`.
    Points(Vec<(f64, f64)>),
    /// Structured JSON payload for rich domain readouts.
    Json(serde_json::Value),
}

/// Verification outcome produced by every Truth Kernel check.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum TruthVerdict {
    /// Claim was mathematically/scientifically computed and verified.
    Verified {
        computed: Value,
        latex: Option<String>,
        summary: String,
    },
    /// Claim is demonstrably false; includes exact line number and fix hint.
    Refuted {
        line: usize,
        reason: String,
        expected: String,
        got: String,
        fix_hint: String,
    },
    /// Claim could not be decided (e.g., undecidable domain or insufficient context).
    Unverified { reason: String },
}

impl TruthVerdict {
    pub fn is_verified(&self) -> bool {
        matches!(self, Self::Verified { .. })
    }

    pub fn is_refuted(&self) -> bool {
        matches!(self, Self::Refuted { .. })
    }

    pub fn is_unverified(&self) -> bool {
        matches!(self, Self::Unverified { .. })
    }

    /// Attach or override the 1-indexed line number if this verdict is [`TruthVerdict::Refuted`].
    pub fn with_line(self, line: usize) -> Self {
        match self {
            Self::Refuted {
                reason,
                expected,
                got,
                fix_hint,
                ..
            } => Self::Refuted {
                line,
                reason,
                expected,
                got,
                fix_hint,
            },
            other => other,
        }
    }
}

/// Hold-back streaming classification for Living Sheet DSL lines.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TruthClass {
    /// Non-truth-bearing (layout, camera, sketch, voice, rhythm) — safe for provisional streaming.
    ClassA,
    /// Truth-bearing (mark lie, derivation step, molecular formula/valence, chemical equation,
    /// unit conversion, computed number/plot/bound readout) — MUST be held back until verified.
    ClassB,
}

/// Per-line result inside a [`BatchReport`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LineCheck {
    /// 1-indexed line number in the submitted batch.
    pub line: usize,
    /// Original source line text.
    pub raw: String,
    /// Hold-back classification (`ClassA` or `ClassB`).
    pub class: TruthClass,
    /// Verification verdict for Class B lines (`None` for Class A lines).
    pub verdict: Option<TruthVerdict>,
}

/// Aggregate result of [`crate::verify_batch`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BatchReport {
    /// Per-line classification and verdict results in source order.
    pub lines: Vec<LineCheck>,
    /// True iff no Class B line was refuted.
    pub all_verified: bool,
    /// 1-indexed line numbers that must be held back until verified (all Class B lines).
    pub held_back_lines: Vec<usize>,
    /// All [`TruthVerdict::Refuted`] verdicts collected across the batch.
    pub refutations: Vec<TruthVerdict>,
}

/// Canonical symbolic computation result (decoupled from any third-party CAS AST).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CasResult {
    /// Canonical plain-text expression string.
    pub plain: String,
    /// LaTeX rendering of the canonical expression.
    pub latex: String,
    /// Exact rational value when the expression folds to a rational constant.
    pub exact_rational: Option<(i128, i128)>,
}

/// Trait isolating symbolic CAS backends (e.g., `symcas 0.1.x`) from callers.
pub trait SymbolicEngine: Send + Sync {
    fn eval_simplify(&self, expr: &str) -> Result<CasResult, String>;
    fn expand(&self, expr: &str) -> Result<CasResult, String>;
    fn factor(&self, expr: &str) -> Result<CasResult, String>;
    fn diff(&self, expr: &str, var: &str) -> Result<CasResult, String>;
    fn taylor(&self, expr: &str, var: &str, point: i64, order: u32) -> Result<CasResult, String>;
    fn to_latex(&self, expr: &str) -> Result<String, String>;
    fn verify_equivalence(&self, lhs: &str, rhs: &str) -> TruthVerdict;
    fn verify_derivation_step(&self, prev_eq: &str, next_eq: &str) -> TruthVerdict;
    fn verify_math_lie(&self, steps: &[&str], lie_index: usize) -> TruthVerdict;
}

/// Trait isolating reactive numeric expression evaluators (e.g., `exmex 0.22.x`).
pub trait NumericEngine: Send + Sync {
    fn vars(&self, expr: &str) -> Result<Vec<String>, String>;
    fn eval(&self, expr: &str, bindings: &[(&str, f64)]) -> Result<f64, String>;
}
