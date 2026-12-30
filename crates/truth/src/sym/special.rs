//! Exact values: powers of rationals, and the angles whose sine is a surd.

use super::canon::{add, mul, neg, pow, scale};
use super::expr::{rat, Expr, Rational};
use super::sign::is_even;
use num_bigint::BigInt;
use num_traits::{Euclid, One, Signed, ToPrimitive, Zero};

/// Trial division stops here; what is left of a larger number is kept whole.
const TRIAL_LIMIT: u32 = 5_000;
/// Powers with more bits than this stay unevaluated.
const MAX_BITS: u64 = 8_192;

/// Greatest common divisor, never negative. Reducing the fraction `a/b` finds it.
pub(crate) fn gcd(a: &BigInt, b: &BigInt) -> BigInt {
    if b.is_zero() {
        return a.abs();
    }
    (b / Rational::new(a.clone(), b.clone()).denom()).abs()
}

pub(crate) fn lcm(a: &BigInt, b: &BigInt) -> BigInt {
    if a.is_zero() || b.is_zero() {
        return BigInt::zero();
    }
    (a / gcd(a, b) * b).abs()
}

/// Prime factors with multiplicities. The last one may be a large unfactored rest.
pub(crate) fn factor_integer(n: &BigInt) -> Vec<(BigInt, i64)> {
    let mut rest = n.abs();
    let mut out = Vec::new();
    let mut p = 2u32;
    while p <= TRIAL_LIMIT && BigInt::from(p) * p <= rest {
        let mut k = 0;
        while (&rest % p).is_zero() {
            rest /= p;
            k += 1;
        }
        if k > 0 {
            out.push((BigInt::from(p), k));
        }
        p += if p == 2 { 1 } else { 2 };
    }
    if rest > BigInt::one() {
        let root = rest.sqrt();
        out.push(if &root * &root == rest { (root, 2) } else { (rest, 1) });
    }
    out
}

/// Prime factors of a positive fraction, those of the denominator with negative multiplicity.
pub(crate) fn factor_rational(r: &Rational) -> Vec<(BigInt, i64)> {
    let mut out = factor_integer(r.numer());
    out.extend(factor_integer(r.denom()).into_iter().map(|(p, k)| (p, -k)));
    out
}

/// `b^e` for rationals, in lowest surd form: `8^(1/2)` is `2·2^(1/2)` and `(-4)^(1/2)` is `2i`.
/// `None` when the power has no simpler form.
pub(crate) fn number_power(b: &Rational, e: &Rational) -> Option<Expr> {
    if e.is_integer() {
        let n = e.to_i64()?;
        if b.is_zero() {
            return (n > 0).then(|| Expr::int(0));
        }
        let size = b.numer().bits().max(b.denom().bits());
        let trivial = b.abs().is_one();
        let n = if trivial { n % 2 } else { n };
        return (trivial || size.checked_mul(n.unsigned_abs())? <= MAX_BITS)
            .then(|| i32::try_from(n).ok().map(|n| Expr::Num(b.pow(n))))
            .flatten();
    }
    if b.is_zero() {
        return e.is_positive().then(|| Expr::int(0));
    }
    if b.is_negative() {
        let half = *e.denom() == BigInt::from(2);
        return half.then(|| {
            let turns = Expr::Num(Rational::from_integer(e.numer().clone()));
            mul([pow(Expr::I, turns), pow(Expr::Num(-b), Expr::Num(e.clone()))])
        });
    }
    let primes = factor_rational(b);
    let mut whole = Rational::one();
    let mut surds = Vec::new();
    for (p, k) in primes {
        let exponent = e * Rational::from_integer(k.into());
        let floor = exponent.floor();
        let part = &exponent - &floor;
        let base = Rational::from_integer(p);
        whole *= number_power(&base, &floor)?.as_num()?;
        if !part.is_zero() {
            surds.push(Expr::power(Expr::Num(base), Expr::Num(part)));
        }
    }
    if whole.is_one() && surds.len() == 1 {
        return Some(surds.remove(0));
    }
    surds.push(Expr::Num(whole));
    Some(mul(surds))
}

/// `√(a + t)` for a surd `t`, as `√x ± √y`, when `a² - t²` is the square of a fraction.
pub(crate) fn denested(e: &Expr) -> Option<Expr> {
    let Expr::Add(v) = e else { return None };
    let [Expr::Num(a), t] = v.as_slice() else { return None };
    let square = pow(t.clone(), Expr::int(2));
    let gap = a * a - square.as_num()?;
    let Some(Expr::Num(d)) = (!a.is_negative() && !gap.is_negative()).then(|| number_power(&gap, &rat(1, 2)))? else {
        return None;
    };
    let part = |x: Rational| pow(Expr::Num(x / rat(2, 1)), Expr::Num(rat(1, 2)));
    let (x, y) = (part(a + &d), part(a - &d));
    let negative = super::canon::split_coefficient(t).0.is_negative();
    Some(add([x, if negative { neg(&y) } else { y }]))
}

fn surd(n: i64) -> Expr {
    pow(Expr::int(n), Expr::Num(rat(1, 2)))
}

/// `sin(r·π)` for multiples of 15 degrees.
pub(crate) fn sin_pi(r: &Rational) -> Option<Expr> {
    let two = rat(2, 1);
    let mut r = r - (r / &two).floor() * &two;
    let mut sign = 1;
    if r >= rat(1, 1) {
        r -= rat(1, 1);
        sign = -1;
    }
    if r > rat(1, 2) {
        r = rat(1, 1) - r;
    }
    let quarter = |a: Expr, b: Expr| scale(&rat(1, 4), &add([a, b]));
    let value = match (&r * rat(12, 1)).to_integer().to_i32()? {
        _ if !(&r * rat(12, 1)).is_integer() => return None,
        0 => Expr::int(0),
        1 => quarter(surd(6), neg(&surd(2))),
        2 => Expr::Num(rat(1, 2)),
        3 => scale(&rat(1, 2), &surd(2)),
        4 => scale(&rat(1, 2), &surd(3)),
        5 => quarter(surd(6), surd(2)),
        _ => Expr::int(1),
    };
    Some(if sign < 0 { neg(&value) } else { value })
}

pub(crate) fn cos_pi(r: &Rational) -> Option<Expr> {
    sin_pi(&(r + rat(1, 2)))
}

/// The angle in `[0, 1/2]`, in units of π, whose sine is `x`.
pub(crate) fn asin_turns(x: &Expr) -> Option<Rational> {
    (0..=6).map(|k| rat(k, 12)).find(|r| sin_pi(r).as_ref() == Some(x))
}

/// The angle in `[0, 1/2)`, in units of π, whose tangent is `x`.
pub(crate) fn atan_turns(x: &Expr) -> Option<Rational> {
    let third = scale(&rat(1, 3), &surd(3));
    [(Expr::int(0), rat(0, 1)), (third, rat(1, 6)), (Expr::int(1), rat(1, 4)), (surd(3), rat(1, 3))]
        .into_iter()
        .find_map(|(value, turns)| (value == *x).then_some(turns))
}

/// `i^n`.
pub(crate) fn i_power(n: &BigInt) -> Expr {
    let unit = if is_even(n) { Expr::int(1) } else { Expr::I };
    let negative = n.rem_euclid(&BigInt::from(4)) >= BigInt::from(2);
    if negative {
        neg(&unit)
    } else {
        unit
    }
}
