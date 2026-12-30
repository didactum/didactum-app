//! Intervals that are guaranteed to contain the exact value.
//!
//! IEEE 754 rounds `+ - * / sqrt` to the nearest float, so the exact result lies strictly between
//! the two neighbours of the rounded one. Every operation here steps each end one float outward,
//! unless an error-free transformation shows that the rounding error was exactly zero.
//! Ends are always finite: a result that overflows is an error, never an infinite interval.

use super::expr::Rational;
use num_traits::{Signed, ToPrimitive};
use std::cmp::Ordering;
use std::fmt;
use thiserror::Error;

#[derive(Debug, Error, Clone, Copy, PartialEq, Eq)]
pub enum BallError {
    #[error("division by an interval that contains zero")]
    DivisionByZero,
    #[error("{0} is undefined on part of the interval")]
    Domain(&'static str),
    #[error("the value is too large for a float")]
    Overflow,
}

/// A closed interval `[lo, hi]` of finite floats.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Ball {
    lo: f64,
    hi: f64,
}

/// Round an interval outward by one float at each end.
pub(crate) fn outward(lo: f64, hi: f64) -> Result<Ball, BallError> {
    let (lo, hi) = (lo.next_down(), hi.next_up());
    if lo.is_finite() && hi.is_finite() && lo <= hi {
        Ok(Ball { lo, hi })
    } else {
        Err(BallError::Overflow)
    }
}

/// A rounded result, and whether it is the exact one.
type Rounded = (f64, bool);

/// Knuth's two-sum recovers the rounding error of an addition exactly.
fn sum(a: f64, b: f64) -> Rounded {
    let s = a + b;
    let part = s - a;
    (s, (a - (s - part)) + (b - part) == 0.0)
}

/// A fused multiply-add recovers the rounding error of a product, unless the error underflows.
fn product(a: f64, b: f64) -> Rounded {
    let p = a * b;
    (p, a == 0.0 || b == 0.0 || (p.abs() > 1e-280 && a.mul_add(b, -p) == 0.0))
}

fn quotient(a: f64, b: f64) -> Rounded {
    let q = a / b;
    (q, a == 0.0 || (a.abs() > 1e-280 && q.abs() > 1e-280 && q.mul_add(b, -a) == 0.0))
}

/// The interval between two rounded ends.
fn between(lo: Rounded, hi: Rounded) -> Result<Ball, BallError> {
    let lo = if lo.1 { lo.0 } else { lo.0.next_down() };
    let hi = if hi.1 { hi.0 } else { hi.0.next_up() };
    Ball::new(lo, hi).ok_or(BallError::Overflow)
}

/// The interval spanned by the values at four corners.
fn corners(ends: [Rounded; 4]) -> Result<Ball, BallError> {
    let lo = ends.iter().fold(f64::INFINITY, |m, e| m.min(e.0));
    let hi = ends.iter().fold(f64::NEG_INFINITY, |m, e| m.max(e.0));
    let exact = |x: f64| ends.iter().all(|e| e.0 != x || e.1);
    between((lo, exact(lo)), (hi, exact(hi)))
}

// The operators cannot be the standard traits: each of them can fail.
#[allow(clippy::should_implement_trait)]
impl Ball {
    pub const ZERO: Self = Self { lo: 0.0, hi: 0.0 };
    pub const ONE: Self = Self { lo: 1.0, hi: 1.0 };
    /// `f64::consts::PI` lies just below π and the next float just above it.
    pub const PI: Self = Self { lo: std::f64::consts::PI, hi: std::f64::consts::PI.next_up() };
    /// `f64::consts::E` lies just below e and the next float just above it.
    pub const E: Self = Self { lo: std::f64::consts::E, hi: std::f64::consts::E.next_up() };

    /// The interval from `lo` to `hi`; `None` unless both are finite and in order.
    pub fn new(lo: f64, hi: f64) -> Option<Self> {
        (lo.is_finite() && hi.is_finite() && lo <= hi).then_some(Self { lo, hi })
    }

    /// A single float, exactly.
    pub fn point(x: f64) -> Option<Self> {
        Self::new(x, x)
    }

    /// The interval of everything within `radius` of `mid`.
    pub fn around(mid: f64, radius: f64) -> Option<Self> {
        if radius == 0.0 {
            return Self::point(mid);
        }
        (radius > 0.0).then(|| outward(mid - radius, mid + radius).ok()).flatten()
    }

    pub(crate) fn int(n: i32) -> Self {
        let x = f64::from(n);
        Self { lo: x, hi: x }
    }

    /// The narrowest pair of floats around an exact fraction.
    pub fn from_rational(r: &Rational) -> Result<Self, BallError> {
        let near = r.to_f64().filter(|x| x.is_finite()).ok_or(BallError::Overflow)?;
        let exact = |x: f64| Rational::from_float(x).ok_or(BallError::Overflow);
        let (mut lo, mut hi) = (near, near);
        // The conversion is close but not promised to be correctly rounded, so compare exactly.
        while exact(lo)? > *r {
            lo = lo.next_down();
        }
        while exact(hi)? < *r {
            hi = hi.next_up();
        }
        Ok(Self { lo, hi })
    }

    pub fn lo(self) -> f64 {
        self.lo
    }

    pub fn hi(self) -> f64 {
        self.hi
    }

    pub fn midpoint(self) -> f64 {
        self.lo.midpoint(self.hi)
    }

    /// A radius around [`Self::midpoint`] that covers the interval.
    pub fn radius(self) -> f64 {
        let mid = self.midpoint();
        if self.is_point() {
            0.0
        } else {
            (self.hi - mid).max(mid - self.lo).next_up()
        }
    }

    pub fn width(self) -> f64 {
        self.hi - self.lo
    }

    /// The largest distance from zero.
    pub fn magnitude(self) -> f64 {
        self.lo.abs().max(self.hi.abs())
    }

    pub fn is_point(self) -> bool {
        self.lo == self.hi
    }

    pub fn contains(self, x: f64) -> bool {
        self.lo <= x && x <= self.hi
    }

    pub fn contains_ball(self, other: Self) -> bool {
        self.lo <= other.lo && other.hi <= self.hi
    }

    pub fn contains_rational(self, r: &Rational) -> bool {
        let below = Rational::from_float(self.lo).is_some_and(|lo| lo <= *r);
        below && Rational::from_float(self.hi).is_some_and(|hi| *r <= hi)
    }

    /// False only when the two exact values are certainly different.
    pub fn overlaps(self, other: Self) -> bool {
        self.lo <= other.hi && other.lo <= self.hi
    }

    pub fn hull(self, other: Self) -> Self {
        Self { lo: self.lo.min(other.lo), hi: self.hi.max(other.hi) }
    }

    /// The common part, or `None` when the intervals are disjoint.
    pub fn intersection(self, other: Self) -> Option<Self> {
        Self::new(self.lo.max(other.lo), self.hi.min(other.hi))
    }

    /// Certainly positive, certainly negative, exactly zero, or `None` when the interval cannot tell.
    pub fn sign(self) -> Option<Ordering> {
        if self.lo > 0.0 {
            Some(Ordering::Greater)
        } else if self.hi < 0.0 {
            Some(Ordering::Less)
        } else {
            (self.lo == 0.0 && self.hi == 0.0).then_some(Ordering::Equal)
        }
    }

    /// Cut the interval down to values the exact result is known to respect.
    pub(crate) fn clamp(self, lo: f64, hi: f64) -> Self {
        Self { lo: self.lo.clamp(lo, hi), hi: self.hi.clamp(lo, hi) }
    }

    #[must_use]
    pub fn neg(self) -> Self {
        Self { lo: -self.hi, hi: -self.lo }
    }

    pub fn add(self, o: Self) -> Result<Self, BallError> {
        between(sum(self.lo, o.lo), sum(self.hi, o.hi))
    }

    pub fn sub(self, o: Self) -> Result<Self, BallError> {
        self.add(o.neg())
    }

    pub fn mul(self, o: Self) -> Result<Self, BallError> {
        let out = corners([
            product(self.lo, o.lo),
            product(self.lo, o.hi),
            product(self.hi, o.lo),
            product(self.hi, o.hi),
        ])?;
        // The sign of a product is exact even when its size underflows.
        let same = (self.lo >= 0.0 && o.lo >= 0.0) || (self.hi <= 0.0 && o.hi <= 0.0);
        let opposite = (self.lo >= 0.0 && o.hi <= 0.0) || (self.hi <= 0.0 && o.lo >= 0.0);
        Ok(match (same, opposite) {
            (true, _) => out.clamp(0.0, f64::MAX),
            (_, true) => out.clamp(f64::MIN, 0.0),
            _ => out,
        })
    }

    pub fn recip(self) -> Result<Self, BallError> {
        Self::ONE.div(self)
    }

    pub fn div(self, o: Self) -> Result<Self, BallError> {
        if o.contains(0.0) {
            return Err(BallError::DivisionByZero);
        }
        corners([
            quotient(self.lo, o.lo),
            quotient(self.lo, o.hi),
            quotient(self.hi, o.lo),
            quotient(self.hi, o.hi),
        ])
    }

    #[must_use]
    pub fn abs(self) -> Self {
        if self.lo >= 0.0 {
            self
        } else if self.hi <= 0.0 {
            self.neg()
        } else {
            Self { lo: 0.0, hi: self.magnitude() }
        }
    }

    /// Integer power, tight across zero: `[-1, 2]^2` is `[0, 4]`, not `[-2, 4]`.
    pub fn powi(self, n: i64) -> Result<Self, BallError> {
        if n < 0 {
            return self.powi(n.checked_neg().ok_or(BallError::Overflow)?)?.recip();
        }
        let ladder = |x: f64| {
            let (mut base, mut acc, mut k) = (Self { lo: x, hi: x }, Self::ONE, n);
            while k > 0 {
                if k & 1 == 1 {
                    acc = acc.mul(base)?;
                }
                k >>= 1;
                if k > 0 {
                    base = base.mul(base)?;
                }
            }
            Ok(acc)
        };
        if n % 2 == 0 {
            let size = self.abs();
            Ok(Self { lo: ladder(size.lo)?.lo, hi: ladder(size.hi)?.hi })
        } else {
            Ok(Self { lo: ladder(self.lo)?.lo, hi: ladder(self.hi)?.hi })
        }
    }

    pub fn sqrt(self) -> Result<Self, BallError> {
        if self.lo < 0.0 {
            return Err(BallError::Domain("the square root"));
        }
        let root = |x: f64| {
            let r = x.sqrt();
            (r, x == 0.0 || (x > 1e-280 && r.mul_add(r, -x) == 0.0))
        };
        between(root(self.lo), root(self.hi))
    }

    /// Fractional power of a nonnegative interval.
    pub fn pow_rational(self, e: &Rational) -> Result<Self, BallError> {
        if let Some(n) = e.is_integer().then(|| e.to_i64()).flatten() {
            return self.powi(n);
        }
        if e.is_negative() {
            return self.pow_rational(&-e)?.recip();
        }
        if *e.denom() == 2.into() {
            return self.sqrt()?.powi(e.numer().to_i64().ok_or(BallError::Overflow)?);
        }
        if self.lo < 0.0 {
            return Err(BallError::Domain("a fractional power"));
        }
        let exponent = Self::from_rational(e)?;
        let end = |x: f64| if x == 0.0 { Ok(Self::ZERO) } else { Self { lo: x, hi: x }.ln()?.mul(exponent)?.exp() };
        Ok(Self { lo: end(self.lo)?.lo, hi: end(self.hi)?.hi })
    }

    /// Real power of a positive interval.
    pub fn pow(self, e: Self) -> Result<Self, BallError> {
        if self.lo <= 0.0 {
            return Err(BallError::Domain("a real power"));
        }
        self.ln()?.mul(e)?.exp()
    }
}

/// Midpoint and radius.
impl fmt::Display for Ball {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.is_point() {
            write!(f, "{}", self.lo)
        } else {
            write!(f, "{} ± {:.1e}", self.midpoint(), self.radius())
        }
    }
}
