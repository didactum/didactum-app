//! Canonical sines, inverse functions, logarithms and absolute values.

use super::canon::{add, div, leads_negative, mul, neg, pow, powi, primitive, scale, split_coefficient, sqrt, sub};
use super::expr::{rat, Expr, Func, Rational};
use super::sign::{constant_sign, is_even, is_nonneg, is_positive};
use super::special::{asin_turns, atan_turns, cos_pi, sin_pi};
use num_traits::{One, Signed, ToPrimitive, Zero};
use std::cmp::Ordering;

/// Split `u` into `r·π + rest`.
fn split_turns(u: &Expr) -> (Rational, Expr) {
    let terms: &[Expr] = if let Expr::Add(v) = u { v } else { std::slice::from_ref(u) };
    let turns = terms.iter().map(split_coefficient).find(|(_, rest)| *rest == Expr::PI).map(|(r, _)| r);
    match turns {
        Some(r) => (r.clone(), sub(u, &scale(&r, &Expr::PI))),
        None => (Rational::zero(), u.clone()),
    }
}

/// A reduced angle may turn out to be an inverse function, which its wave undoes.
fn wave(f: Func, angle: Expr) -> Expr {
    if matches!(angle, Expr::Func(Func::Asin | Func::Acos | Func::Atan, _)) {
        func(f, &angle)
    } else {
        Expr::apply(f, angle)
    }
}

/// Sine and cosine share one reduction: the angle is `rest + turns·π` with a positive leading
/// coefficient and `0 ≤ turns < 1/2`.
fn sine_like(cosine: bool, u: &Expr) -> Expr {
    let (mut turns, mut rest) = split_turns(u);
    let mut negative = false;
    if rest.is_zero() {
        let exact = if cosine { cos_pi(&turns) } else { sin_pi(&turns) };
        if let Some(value) = exact {
            return value;
        }
    } else if leads_negative(&rest) {
        (turns, rest) = (-turns, neg(&rest));
        negative = !cosine;
    }
    let quarters = (&turns * rat(2, 1)).floor();
    turns -= &quarters / rat(2, 1);
    let step = i64::from(cosine) + (&quarters - (&quarters / rat(4, 1)).floor() * rat(4, 1)).to_i64().unwrap_or(0);
    let angle = add([rest, scale(&turns, &Expr::PI)]);
    // Steps of a quarter turn walk through sin, cos, -sin, -cos.
    let f = if step % 2 == 0 { Func::Sin } else { Func::Cos };
    negative ^= (step / 2) % 2 == 1;
    let value = if angle.is_zero() { Expr::int(i64::from(f == Func::Cos)) } else { wave(f, angle) };
    if negative {
        neg(&value)
    } else {
        value
    }
}

fn tangent(u: &Expr) -> Expr {
    let (turns, rest) = split_turns(u);
    if rest.is_zero() {
        if let (Some(s), Some(c)) = (sin_pi(&turns), cos_pi(&turns)) {
            if !c.is_zero() {
                return super::normal::reduced(&div(&s, &c)).unwrap_or_else(|_| div(&s, &c));
            }
        }
        return Expr::apply(Func::Tan, u.clone());
    }
    let negative = leads_negative(&rest);
    let (turns, rest) = if negative { (-turns, neg(&rest)) } else { (turns, rest) };
    let value = wave(Func::Tan, add([rest, scale(&(&turns - turns.floor()), &Expr::PI)]));
    if negative {
        neg(&value)
    } else {
        value
    }
}

/// `sqrt(1 - x²)`.
fn leg(x: &Expr) -> Expr {
    sqrt(sub(&Expr::int(1), &powi(x, 2)))
}

pub(crate) fn func(f: Func, x: &Expr) -> Expr {
    let odd = |g: Func| neg(&func(g, &neg(x)));
    let inner = match x {
        Expr::Func(g, y) => Some((*g, &**y)),
        _ => None,
    };
    match (f, inner) {
        (Func::Exp, _) => pow(Expr::E, x.clone()),
        (Func::Sqrt, _) => sqrt(x.clone()),
        (Func::Sin, Some((Func::Asin, y))) | (Func::Cos, Some((Func::Acos, y))) => y.clone(),
        (Func::Tan, Some((Func::Atan, y))) => y.clone(),
        (Func::Sin, Some((Func::Acos, y))) | (Func::Cos, Some((Func::Asin, y))) => leg(y),
        (Func::Cos, Some((Func::Atan, y))) => pow(add([Expr::int(1), powi(y, 2)]), Expr::Num(rat(-1, 2))),
        (Func::Sin, Some((Func::Atan, y))) => mul([y.clone(), func(Func::Cos, x)]),
        (Func::Tan, Some((Func::Asin, y))) => div(y, &leg(y)),
        (Func::Tan, Some((Func::Acos, y))) => div(&leg(y), y),
        (Func::Sin, _) => sine_like(false, x),
        (Func::Cos, _) => sine_like(true, x),
        (Func::Tan, _) => tangent(x),
        (Func::Asin | Func::Atan, _) if leads_negative(x) => odd(f),
        (Func::Asin, _) => asin_turns(x).map_or_else(|| Expr::apply(f, x.clone()), |r| scale(&r, &Expr::PI)),
        (Func::Atan, _) => atan_turns(x).map_or_else(|| Expr::apply(f, x.clone()), |r| scale(&r, &Expr::PI)),
        (Func::Acos, _) if leads_negative(x) => sub(&Expr::PI, &func(f, &neg(x))),
        (Func::Acos, _) => match asin_turns(x) {
            Some(r) => scale(&(rat(1, 2) - r), &Expr::PI),
            None => Expr::apply(f, x.clone()),
        },
        (Func::Ln, _) => logarithm(x),
        (Func::Abs, _) => absolute(x),
    }
}

fn logarithm(x: &Expr) -> Expr {
    match x {
        Expr::Num(r) if r.is_one() => Expr::int(0),
        Expr::Num(r) if r.is_positive() && *r < Rational::one() => neg(&func(Func::Ln, &Expr::Num(r.recip()))),
        Expr::Const(_) if *x == Expr::E => Expr::int(1),
        Expr::Pow(p) if p[0] == Expr::E && !p[1].has_i() => p[1].clone(),
        Expr::Pow(p) if !x.has_i() && !p[0].is_negative_num() => match &p[1] {
            n if n.as_integer().is_some_and(is_even) => mul([n.clone(), func(Func::Ln, &func(Func::Abs, &p[0]))]),
            n if n.as_num().is_some() || is_positive(&p[0]) => mul([n.clone(), func(Func::Ln, &p[0])]),
            _ => Expr::apply(Func::Ln, x.clone()),
        },
        _ => Expr::apply(Func::Ln, x.clone()),
    }
}

fn absolute(x: &Expr) -> Expr {
    match x {
        _ if x.has_i() => Expr::apply(Func::Abs, x.clone()),
        _ if is_nonneg(x) => x.clone(),
        Expr::Num(r) => Expr::Num(r.abs()),
        Expr::Mul(v) => mul(v.iter().map(|f| func(Func::Abs, f))),
        Expr::Pow(p) if p[1].as_integer().is_some() => pow(func(Func::Abs, &p[0]), p[1].clone()),
        _ if constant_sign(x) == Some(Ordering::Less) => neg(x),
        Expr::Add(_) => {
            let (c, base) = primitive(x);
            scale(&c.abs(), &if is_nonneg(&base) { base } else { Expr::apply(Func::Abs, base) })
        }
        _ => Expr::apply(Func::Abs, x.clone()),
    }
}
