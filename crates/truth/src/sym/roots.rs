//! Exact roots of polynomials: factors, the quadratic formula and roots of unity.

use super::canon::{add, div, func, mul, neg, pow, powi, scale, sqrt, sub};
use super::expr::{rat, Expr, Func, Rational};
use super::sign::{constant_sign, is_positive};
use super::simplify::{canonical, simplify};
use super::solve::{simple, Root};
use super::upoly::UPoly;
use std::cmp::Ordering;

/// Roots of unity listed for one power.
const MAX_ROOTS: i64 = 24;

/// Roots of `Σ cₖ·xᵏ`, exactly.
pub(crate) fn polynomial_roots(coefficients: &[Expr]) -> Option<Vec<Root>> {
    let numbers: Option<Vec<Rational>> = coefficients.iter().map(|c| c.as_num().cloned()).collect();
    if let Some(numbers) = numbers {
        let mut out = Vec::new();
        for (p, multiplicity) in UPoly::new(numbers).factor().1 {
            out.extend(factor_roots(&p)?.into_iter().map(|value| Root { value, multiplicity, period: None }));
        }
        return Some(out);
    }
    match coefficients {
        [c, b] => Some(vec![simple(neg(&div(c, b)))]),
        [c, b, a] => Some(quadratic_roots(c, b, a)),
        [c, middle @ .., a] if middle.iter().all(Expr::is_zero) => {
            Some(nth_roots(&neg(&div(c, a)), coefficients.len() as i64 - 1)?.into_iter().map(simple).collect())
        }
        _ => None,
    }
}

fn factor_roots(p: &UPoly) -> Option<Vec<Expr>> {
    let c = |k: usize| Expr::Num(p.coefficient(k));
    match p.degree() {
        1 => return Some(vec![neg(&div(&c(0), &c(1)))]),
        2 => return Some(quadratic_roots(&c(0), &c(1), &c(2)).into_iter().map(|r| r.value).collect()),
        _ => {}
    }
    let step = p.step();
    if step == 1 {
        return None;
    }
    let mut out = Vec::new();
    for t in factor_roots(&p.compressed(step))? {
        out.extend(nth_roots(&t, step as i64)?);
    }
    Some(out)
}

/// `√d`, writing `i·√-d` for a `d` that is always negative.
fn root_of(d: &Expr) -> Expr {
    if constant_sign(d) == Some(Ordering::Less) || is_positive(&neg(d)) {
        mul([Expr::I, sqrt(neg(d))])
    } else {
        sqrt(d.clone())
    }
}

fn quadratic_roots(c: &Expr, b: &Expr, a: &Expr) -> Vec<Root> {
    let d = simplify(&sub(&powi(b, 2), &mul([Expr::int(4), a.clone(), c.clone()])));
    let twice = scale(&rat(2, 1), a);
    if d.is_zero() {
        return vec![Root { value: neg(&div(b, &twice)), multiplicity: 2, period: None }];
    }
    let root = root_of(&d);
    [neg(&root), root].into_iter().map(|r| simple(div(&sub(&r, b), &twice))).collect()
}

/// Every complex `n`-th root of `c`.
fn nth_roots(c: &Expr, n: i64) -> Option<Vec<Expr>> {
    if c.is_zero() {
        return Some(vec![Expr::int(0)]);
    }
    if n == 2 && !c.has_i() {
        let root = root_of(c);
        return Some(vec![neg(&root), root]);
    }
    if n > MAX_ROOTS {
        return None;
    }
    if c.has_i() {
        // √(a + bi) = √((|c| + a)/2) ± i·√((|c| - a)/2), the sign being that of b.
        let b = canonical(&imaginary_part(c)?);
        let a = canonical(&sub(c, &mul([Expr::I, b.clone()])));
        if n != 2 || a.has_i() {
            return None;
        }
        let size = sqrt(simplify(&add([powi(&a, 2), powi(&b, 2)])));
        let half = |e: Expr| sqrt(scale(&rat(1, 2), &e));
        let im = half(sub(&size, &a));
        let im = if constant_sign(&b)? == Ordering::Less { neg(&im) } else { im };
        let root = add([half(add([size, a])), mul([Expr::I, im])]);
        return Some(vec![neg(&root), root]);
    }
    let negative = constant_sign(c)? == Ordering::Less;
    let size = pow(if negative { neg(c) } else { c.clone() }, Expr::Num(rat(1, n)));
    let roots = (0..n).map(|k| {
        let angle = scale(&rat(2 * k + i64::from(negative), n), &Expr::PI);
        mul([size.clone(), add([func(Func::Cos, &angle), mul([Expr::I, func(Func::Sin, &angle)])])])
    });
    Some(roots.collect())
}

fn imaginary_part(c: &Expr) -> Option<Expr> {
    let terms: &[Expr] = if let Expr::Add(v) = c { v } else { std::slice::from_ref(c) };
    let part = add(terms.iter().filter(|t| t.has_i()).map(|t| mul([t.clone(), neg(&Expr::I)])));
    (!part.has_i()).then_some(part)
}
