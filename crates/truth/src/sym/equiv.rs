//! Deciding whether two expressions are equal.

use super::ball::Ball;
use super::canon::sub;
use super::eval::{eval_complex, Complex};
use super::expr::{Expr, SymError};
use super::normal::{zero_test, ZeroTest};
use super::simplify::canonical;
use std::sync::Arc;

/// Points tried before giving up on finding enough where both sides are defined.
const MAX_PROBES: usize = 96;
/// Agreeing points that count as support.
const ENOUGH: usize = 16;

/// The outcome of comparing two expressions.
#[derive(Debug, Clone, PartialEq)]
pub enum Equivalence {
    /// Exact algebra shows the difference is zero, and the two enclosures meet at a shared point.
    Proved,
    /// No proof was found, but tight enclosures of the two sides meet at every one of this many points.
    Supported { points: usize },
    /// The two sides certainly differ. `at` is a point where their enclosures are disjoint; it is
    /// empty when exact algebra alone settled the question.
    Refuted { at: Vec<(String, f64)> },
    /// Neither side of the question could be settled.
    Undecided,
}

impl Equivalence {
    pub fn is_proved(&self) -> bool {
        *self == Self::Proved
    }

    pub fn is_refuted(&self) -> bool {
        matches!(self, Self::Refuted { .. })
    }

    /// Proved, or supported at every point tried.
    pub fn holds(&self) -> bool {
        matches!(self, Self::Proved | Self::Supported { .. })
    }
}

/// Decide whether `a` and `b` are equal wherever both are defined.
///
/// A refutation is always certain and so is a proof. Only identities the normal form cannot express
/// (such as `atan x + atan 1/x = π/2` for positive `x`) are left to [`Equivalence::Supported`].
pub fn equivalent(a: &Expr, b: &Expr) -> Equivalence {
    let names: Vec<Arc<str>> = a.variables().union(&b.variables()).cloned().collect();
    let mut agreeing = 0;
    let mut shared = 0;
    for k in 0..MAX_PROBES {
        let values: Vec<f64> = (0..names.len()).map(|j| probe_point(k, j)).collect();
        match compare_at(a, b, &names, &values) {
            Some(Meeting::Apart) => {
                return Equivalence::Refuted { at: names.iter().map(|n| n.to_string()).zip(values).collect() };
            }
            Some(Meeting::Tight) => {
                agreeing += 1;
                shared += 1;
            }
            Some(Meeting::Wide) => shared += 1,
            None => {}
        }
        if agreeing == ENOUGH || names.is_empty() {
            break;
        }
    }
    // Without one point where both sides exist, algebra on them proves nothing.
    if shared == 0 {
        return Equivalence::Undecided;
    }
    match zero_test(&sub(&canonical(a), &canonical(b))) {
        Ok(ZeroTest::Zero) => Equivalence::Proved,
        Ok(ZeroTest::NonZero) => Equivalence::Refuted { at: Vec::new() },
        _ if agreeing == ENOUGH || (names.is_empty() && agreeing == 1) => Equivalence::Supported { points: agreeing },
        _ => Equivalence::Undecided,
    }
}

/// How two enclosures relate at one point.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Meeting {
    Apart,
    Tight,
    Wide,
}

/// Compare enclosures at a point; `None` where either side is undefined.
pub(crate) fn compare_at(a: &Expr, b: &Expr, names: &[Arc<str>], values: &[f64]) -> Option<Meeting> {
    let env: Option<Vec<(&str, Ball)>> =
        names.iter().zip(values).map(|(n, x)| Some((&**n, Ball::point(*x)?))).collect();
    let env = env?;
    let at = |e: &Expr| -> Result<Complex, SymError> { eval_complex(e, &env) };
    let (x, y) = (at(a).ok()?, at(b).ok()?);
    if !x.overlaps(y) {
        return Some(Meeting::Apart);
    }
    let tight = |z: Complex| z.re.width().max(z.im.width()) <= 1e-7 * (1.0 + z.re.magnitude().max(z.im.magnitude()));
    Some(if tight(x) && tight(y) { Meeting::Tight } else { Meeting::Wide })
}

/// A repeatable, irregular point: near and far, on both sides of zero.
pub(crate) fn probe_point(k: usize, j: usize) -> f64 {
    const RANGES: [(f64, f64); 6] = [(0.1, 2.0), (-2.0, -0.1), (0.05, 0.95), (2.0, 9.0), (-0.95, -0.05), (-9.0, -2.0)];
    // SplitMix64.
    let mut z = ((k * 31 + j + 1) as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    let unit = ((z ^ (z >> 31)) >> 11) as f64 / (1u64 << 53) as f64;
    // Variables move through the ranges at different speeds, so every combination of signs comes up.
    let (lo, hi) = RANGES[(k / RANGES.len().pow(j.min(2) as u32) + k * j) % RANGES.len()];
    lo + (hi - lo) * unit
}
