//! Conservation and physics state-transition checks (energy, momentum, charge, mass).
//!
//! Validates both SI dimensional homogeneity of every term and quantitative
//! conservation across `before -> after` transitions within configurable tolerance.

use crate::types::{TruthVerdict, Value};
use crate::units::{parse_quantity, Dim, Quantity};
use serde::{Deserialize, Serialize};

/// Supported physical conservation laws.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "law", rename_all = "snake_case")]
pub enum ConservationLaw {
    Energy,
    Momentum,
    Charge,
    Mass,
    Custom { name: String, expected_dim: Dim },
}

impl ConservationLaw {
    pub fn name(&self) -> &str {
        match self {
            Self::Energy => "energy",
            Self::Momentum => "momentum",
            Self::Charge => "charge",
            Self::Mass => "mass",
            Self::Custom { name, .. } => name.as_str(),
        }
    }

    pub fn expected_dim(&self) -> Dim {
        match self {
            Self::Energy => Dim::ENERGY,
            Self::Momentum => Dim::MOMENTUM,
            Self::Charge => Dim::CHARGE,
            Self::Mass => Dim::MASS,
            Self::Custom { expected_dim, .. } => *expected_dim,
        }
    }
}

/// A labeled physical term participating in a state transition.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StateTerm {
    pub label: String,
    pub quantity: Quantity,
}

/// Verify scalar conservation of `law` across `before` and `after` SI quantity strings
/// (e.g. `before = &["100 J", "50 J"]`, `after = &["120 J", "30 J"]`).
///
/// Checks:
/// 1. Every `before` and `after` term parses cleanly and matches `law.expected_dim()`.
/// 2. `|sum(before) - sum(after)| <= abs_tol.max(rel_tol * max(|sum_before|, |sum_after|))`.
pub fn verify_conservation(
    law: ConservationLaw,
    before: &[&str],
    after: &[&str],
    rel_tol: f64,
    abs_tol: f64,
    line: usize,
) -> TruthVerdict {
    if before.is_empty() || after.is_empty() {
        return TruthVerdict::Refuted {
            line,
            reason: format!(
                "{} conservation check requires at least one before and one after term",
                law.name()
            ),
            expected: "non-empty before and after states".into(),
            got: format!("before={}, after={}", before.len(), after.len()),
            fix_hint: "Provide all initial (before) and final (after) quantities with SI units."
                .into(),
        };
    }

    let expected_dim = law.expected_dim();
    let mut sum_before = 0.0_f64;
    let mut sum_after = 0.0_f64;

    for (idx, raw) in before.iter().enumerate() {
        match parse_quantity(raw) {
            Ok(q) => {
                if q.dim != expected_dim {
                    return TruthVerdict::Refuted {
                        line,
                        reason: format!(
                            "{} conservation dimension mismatch in before[{}] (`{raw}`): got {}, expected {}",
                            law.name(),
                            idx,
                            q.dim.format_si(),
                            expected_dim.format_si()
                        ),
                        expected: expected_dim.format_si(),
                        got: q.dim.format_si(),
                        fix_hint: format!(
                            "Express all {} terms in units of `{}`.",
                            law.name(),
                            expected_dim.format_si()
                        ),
                    };
                }
                sum_before += q.si_value;
            }
            Err(e) => {
                return TruthVerdict::Refuted {
                    line,
                    reason: format!("invalid quantity `{raw}` in before[{idx}]: {e}"),
                    expected: format!("quantity with dimension `{}`", expected_dim.format_si()),
                    got: (*raw).into(),
                    fix_hint: "Provide a numeric value followed by a valid SI unit.".into(),
                };
            }
        }
    }

    for (idx, raw) in after.iter().enumerate() {
        match parse_quantity(raw) {
            Ok(q) => {
                if q.dim != expected_dim {
                    return TruthVerdict::Refuted {
                        line,
                        reason: format!(
                            "{} conservation dimension mismatch in after[{}] (`{raw}`): got {}, expected {}",
                            law.name(),
                            idx,
                            q.dim.format_si(),
                            expected_dim.format_si()
                        ),
                        expected: expected_dim.format_si(),
                        got: q.dim.format_si(),
                        fix_hint: format!(
                            "Express all {} terms in units of `{}`.",
                            law.name(),
                            expected_dim.format_si()
                        ),
                    };
                }
                sum_after += q.si_value;
            }
            Err(e) => {
                return TruthVerdict::Refuted {
                    line,
                    reason: format!("invalid quantity `{raw}` in after[{idx}]: {e}"),
                    expected: format!("quantity with dimension `{}`", expected_dim.format_si()),
                    got: (*raw).into(),
                    fix_hint: "Provide a numeric value followed by a valid SI unit.".into(),
                };
            }
        }
    }

    let delta = sum_after - sum_before;
    let scale = sum_before.abs().max(sum_after.abs());
    let tol = abs_tol.abs().max(rel_tol.abs() * scale).max(1e-12);
    let unit_label = expected_dim.format_si();

    if delta.abs() <= tol {
        TruthVerdict::Verified {
            computed: Value::Json(serde_json::json!({
                "law": law.name(),
                "unit": unit_label,
                "before_si": sum_before,
                "after_si": sum_after,
                "delta_si": delta,
                "tolerance_si": tol,
            })),
            latex: None,
            summary: format!(
                "{} conserved: before = {:.6} {unit_label}, after = {:.6} {unit_label} (delta = {:.3e})",
                law.name(),
                sum_before,
                sum_after,
                delta
            ),
        }
    } else {
        TruthVerdict::Refuted {
            line,
            reason: format!(
                "{} NOT conserved: before = {:.6} {unit_label}, after = {:.6} {unit_label} (delta = {:+.6} {unit_label})",
                law.name(),
                sum_before,
                sum_after,
                delta
            ),
            expected: format!("{sum_before:.6} {unit_label}"),
            got: format!("{sum_after:.6} {unit_label}"),
            fix_hint: if delta < 0.0 {
                format!(
                    "Account for {:.6} {unit_label} of missing {} (e.g., thermal dissipation, work, or a missing carrier).",
                    -delta,
                    law.name()
                )
            } else {
                format!(
                    "Remove {:.6} {unit_label} of spurious excess {} or check signs/units.",
                    delta,
                    law.name()
                )
            },
        }
    }
}

/// Convenience wrapper for total energy conservation (`J`, `kJ`, `eV`, `cal`, `kWh`, `N*m`, ...).
pub fn verify_energy_conservation(
    before: &[&str],
    after: &[&str],
    rel_tol: f64,
    line: usize,
) -> TruthVerdict {
    verify_conservation(ConservationLaw::Energy, before, after, rel_tol, 1e-9, line)
}

/// Convenience wrapper for 1D linear momentum conservation (`kg*m/s`, `N*s`, ...).
pub fn verify_momentum_conservation(
    before: &[&str],
    after: &[&str],
    rel_tol: f64,
    line: usize,
) -> TruthVerdict {
    verify_conservation(ConservationLaw::Momentum, before, after, rel_tol, 1e-9, line)
}

/// Convenience wrapper for electric charge conservation (`C`, `mC`, `uC`, ...).
pub fn verify_charge_conservation(
    before: &[&str],
    after: &[&str],
    rel_tol: f64,
    line: usize,
) -> TruthVerdict {
    verify_conservation(ConservationLaw::Charge, before, after, rel_tol, 1e-12, line)
}

/// Verify 3D vector momentum conservation across `before` and `after` `(px, py, pz)` tuples.
pub fn verify_vector_momentum_conservation(
    before: &[(&str, &str, &str)],
    after: &[(&str, &str, &str)],
    rel_tol: f64,
    line: usize,
) -> TruthVerdict {
    if before.is_empty() || after.is_empty() {
        return TruthVerdict::Refuted {
            line,
            reason: "vector momentum conservation requires non-empty before and after states"
                .into(),
            expected: "at least one vector momentum term on each side".into(),
            got: format!("before={}, after={}", before.len(), after.len()),
            fix_hint: "Provide `(px, py, pz)` momentum vectors with SI units (e.g., `kg*m/s`)."
                .into(),
        };
    }

    let axis_names = ["x", "y", "z"];
    let mut before_axes: [Vec<&str>; 3] = [Vec::new(), Vec::new(), Vec::new()];
    let mut after_axes: [Vec<&str>; 3] = [Vec::new(), Vec::new(), Vec::new()];
    for &(x, y, z) in before {
        before_axes[0].push(x);
        before_axes[1].push(y);
        before_axes[2].push(z);
    }
    for &(x, y, z) in after {
        after_axes[0].push(x);
        after_axes[1].push(y);
        after_axes[2].push(z);
    }

    let mut totals_before = [0.0; 3];
    let mut totals_after = [0.0; 3];
    for axis in 0..3 {
        let v = verify_momentum_conservation(&before_axes[axis], &after_axes[axis], rel_tol, line);
        match v {
            TruthVerdict::Verified {
                computed: Value::Json(obj),
                ..
            } => {
                totals_before[axis] = obj["before_si"].as_f64().unwrap_or(0.0);
                totals_after[axis] = obj["after_si"].as_f64().unwrap_or(0.0);
            }
            TruthVerdict::Refuted {
                line,
                reason,
                expected,
                got,
                fix_hint,
            } => {
                return TruthVerdict::Refuted {
                    line,
                    reason: format!("{}-component {reason}", axis_names[axis]),
                    expected,
                    got,
                    fix_hint,
                };
            }
            other => return other,
        }
    }

    TruthVerdict::Verified {
        computed: Value::Json(serde_json::json!({
            "law": "vector_momentum",
            "unit": Dim::MOMENTUM.format_si(),
            "before_si": totals_before,
            "after_si": totals_after,
        })),
        latex: None,
        summary: format!(
            "3D momentum conserved: before = ({:.4}, {:.4}, {:.4}) kg*m/s, after = ({:.4}, {:.4}, {:.4}) kg*m/s",
            totals_before[0],
            totals_before[1],
            totals_before[2],
            totals_after[0],
            totals_after[1],
            totals_after[2]
        ),
    }
}
