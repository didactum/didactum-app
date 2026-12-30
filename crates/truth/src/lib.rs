//! # `truth` — The Didactum Truth Kernel (*Computed, Never Typed*)
//!
//! Pure-Rust, strictly MIT/Apache-2.0 verification kernel for Didactum Living Sheet v1:
//! - **Hold-back classification:** [`classify_line`] & [`verify_batch`] separate provisional-safe
//!   [`TruthClass::ClassA`] lines (layout, camera, sketch, voice, rhythm) from truth-bearing
//!   [`TruthClass::ClassB`] lines (mark lie, derivation steps, molecular formulas, chemical equations,
//!   SI units, physics conservation, computed numbers/plots/bets).
//! - **Symbolic CAS ([`cas`]):** Trait-isolated wrapper around `symcas 0.1.1` + multi-point numeric
//!   fallback (`exmex 0.22.0`), derivation step checker, and [`cas::verify_math_lie`] (*kills the
//!   `hunt_sqrt_lie` bug*).
//! - **Numeric Reactive Evaluator ([`numeric`]):** `exmex 0.22.0` auto-variable discovery, bounded
//!   1D/2D sampling, root finder, local extrema, and steepest-slope computation.
//! - **Runtime SI Units ([`units`]):** Pure-Rust `[L, M, T, I, Theta, N, J]` (`[i8; 7]`) dimensional
//!   analysis, conversion, and line-numbered equation verification.
//! - **Chemistry Stoichiometry & SMILES Verifier ([`chem`]):** Exact rational RREF equation balancer,
//!   formula parser, and OpenSMILES formula/valence matcher (*kills the caffeine missing-methyl bug*
//!   while explicitly annotating `2D depiction != 3D conformer`).
//! - **Physics Conservation ([`physics`]):** Energy, 1D/3D momentum, charge, and mass conservation
//!   across state transitions with SI dimensional checking and tolerances.
//! - **Math Labs ([`linalg`], [`calc_lab`]):** step-traced small-matrix factorisations, Riemann
//!   sums, root finding and gradient descent, each with its residual.
//! - **Exact algebra ([`sym`]):** simplification, equivalence, differentiation, integration and
//!   equation solving over exact rationals, cross-checked by outward-rounded interval arithmetic.

#![forbid(unsafe_code)]

pub mod calc_lab;
pub mod cas;
pub mod chem;
pub mod classify;
pub mod linalg;
pub mod numeric;
pub mod physics;
pub mod sym;
pub mod types;
pub mod units;

pub use calc_lab::{
    check_antiderivative, check_step, exact_derivative, exact_integral, fundamental_theorem,
    gradient_descent, newton, riemann, secant, CalcError, Descent, DescentPoint, DescentStatus,
    ExactForm, ExactIntegral, Riemann, RootIteration, RootStatus, RootTrace, Rule, Strip,
};
pub use cas::{
    diff, eval_simplify, expand, factor, taylor, to_latex, verify_derivation_step,
    verify_equivalence, verify_math_lie, CasError, SymcasEngine,
};
pub use chem::{
    balance_equation, canonical_hill_formula, is_valid_element, parse_formula,
    parse_smiles_formula, verify_equation_balance, verify_formula_match, BalancedEquation,
    ChemError, ChemicalFormula, SmilesAnalysis, DEPICTION_2D_NOTE,
};
pub use classify::{classify_line, verify_batch};
pub use linalg::{
    cholesky, format_number, lu, qr, svd, symmetric_eigen, transform_geometry, Cholesky, Eigen,
    Eigen2, Geometry2, LinalgError, Lu, Matrix, NamedMatrix, Qr, StepTrace, Svd,
};
pub use numeric::{
    eval, eval_map, find_extrema, find_roots, find_steepest_points, sample_2d_field, sample_curve,
    vars, CurvePoint, ExmexNumericEngine, Extremum, ExtremumKind, Field2D, NumericError,
    NumericExpr, SteepestPoint,
};
pub use physics::{
    verify_charge_conservation, verify_conservation, verify_energy_conservation,
    verify_momentum_conservation, verify_vector_momentum_conservation, ConservationLaw, StateTerm,
};
pub use types::{
    BatchReport, CasResult, LineCheck, NumericEngine, SymbolicEngine, TruthClass, TruthVerdict,
    Value,
};
pub use units::{
    check_dimension_match, convert_quantity, parse_quantity, parse_unit, verify_equation_units,
    Dim, ParsedUnit, Quantity, TempScale, UnitError,
};

/// Composite Truth Kernel facade isolating all concrete engine backends behind stable traits.
#[derive(Debug, Default, Clone, Copy)]
pub struct DefaultTruthKernel {
    pub cas: SymcasEngine,
    pub numeric: ExmexNumericEngine,
}

impl DefaultTruthKernel {
    pub const fn new() -> Self {
        Self {
            cas: SymcasEngine,
            numeric: ExmexNumericEngine,
        }
    }

    pub fn classify_line(&self, line: &str) -> TruthClass {
        classify_line(line)
    }

    pub fn verify_batch(&self, lines: &[&str]) -> BatchReport {
        verify_batch(lines)
    }
}
