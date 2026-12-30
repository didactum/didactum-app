//! Integration by parts and the families it closes: polynomials against exponentials, waves,
//! logarithms and inverse functions, and polynomials over the root of a quadratic.

use super::calculus::derivative;
use super::canon::{add, div, func, mul, neg, powi, scale, sqrt, sub};
use super::expr::{rat, Expr, Func, Rational};
use super::integrate::Search;
use super::normal::reduced;
use super::sign::{constant_sign, is_nonneg, is_positive};
use super::simplify::{linear_in, simplify, split_constant};
use super::upoly::UPoly;
use num_traits::{One, ToPrimitive, Zero};
use std::cmp::Ordering;

/// Polynomials past this degree are not integrated by parts.
const MAX_POLYNOMIAL: usize = 24;
/// Waves multiplied together at most.
const MAX_WAVES: i64 = 16;

fn factors(e: &Expr) -> &[Expr] {
    if let Expr::Mul(v) = e {
        v
    } else {
        std::slice::from_ref(e)
    }
}

/// Coefficients of `e` as a polynomial in `var`, constant term first; they may hold other variables.
pub(crate) fn polynomial_in(e: &Expr, var: &str) -> Option<Vec<Expr>> {
    let flat = reduced(e).ok()?;
    let terms: &[Expr] = if let Expr::Add(v) = &flat { v } else { std::slice::from_ref(&flat) };
    let mut out: Vec<Vec<Expr>> = vec![Vec::new()];
    for t in terms {
        let (c, bound) = split_constant(t, var);
        let power = match &bound {
            Expr::Num(_) => 0,
            Expr::Var(_) => 1,
            Expr::Pow(p) if matches!(p[0], Expr::Var(_)) => p[1].as_integer()?.to_usize()?,
            _ => return None,
        };
        if power > MAX_POLYNOMIAL {
            return None;
        }
        if out.len() <= power {
            out.resize(power + 1, Vec::new());
        }
        out[power].push(c);
    }
    let mut out: Vec<Expr> = out.into_iter().map(add).collect();
    while out.last().is_some_and(Expr::is_zero) {
        out.pop();
    }
    Some(out)
}

/// `P(x)·c^(ax+b)·sin(px+q)`, with either of the last two missing.
pub(crate) fn exponential_wave(g: &Expr, var: &str) -> Option<Expr> {
    let (mut growth, mut decay) = (None, Expr::int(1));
    let mut wave = None;
    let mut polynomial = Vec::new();
    for f in factors(g) {
        match f {
            Expr::Pow(p) if !p[0].contains_var(var) && growth.is_none() => {
                let (a, _) = linear_in(&p[1], var)?;
                growth = Some(mul([a, func(Func::Ln, &p[0])]));
                decay = f.clone();
            }
            Expr::Func(k @ (Func::Sin | Func::Cos), u) if wave.is_none() => {
                wave = Some((*k, (**u).clone(), linear_in(u, var)?.0));
            }
            _ => polynomial.push(f.clone()),
        }
    }
    if growth.is_none() && wave.is_none() {
        return None;
    }
    let a = growth.unwrap_or_else(|| Expr::int(0));
    let mut p = mul(polynomial);
    polynomial_in(&p, var)?;
    // The current factor is decay·(s·sin + c·cos); each integration rotates and shrinks (s, c).
    let (angle, b, mut s, mut c) = match &wave {
        Some((Func::Sin, u, b)) => (u.clone(), b.clone(), Expr::int(1), Expr::int(0)),
        Some((_, u, b)) => (u.clone(), b.clone(), Expr::int(0), Expr::int(1)),
        None => (Expr::int(0), Expr::int(0), Expr::int(0), Expr::int(1)),
    };
    let size = add([powi(&a, 2), powi(&b, 2)]);
    let (sin, cos) = (func(Func::Sin, &angle), func(Func::Cos, &angle));
    let mut out = Vec::new();
    for k in 0..=MAX_POLYNOMIAL {
        if p.is_zero() {
            break;
        }
        (s, c) = (
            div(&add([mul([s.clone(), a.clone()]), mul([c.clone(), b.clone()])]), &size),
            div(&sub(&mul([c, a.clone()]), &mul([s, b.clone()])), &size),
        );
        let term = mul([p.clone(), decay.clone(), add([mul([s.clone(), sin.clone()]), mul([c.clone(), cos.clone()])])]);
        out.push(if k % 2 == 0 { term } else { neg(&term) });
        p = simplify(&derivative(&p, var));
    }
    p.is_zero().then(|| add(out))
}

/// Rewrite a product of sines and cosines of linear angles as a sum of single waves.
pub(crate) fn wave_products(g: &Expr, var: &str) -> Option<Expr> {
    let mut rest = Vec::new();
    let mut waves: Vec<(bool, Expr)> = Vec::new();
    for f in factors(g) {
        let (base, n) = match f {
            Expr::Pow(p) => (&p[0], p[1].as_integer().and_then(ToPrimitive::to_i64).unwrap_or(0)),
            _ => (f, 1),
        };
        match base {
            Expr::Func(k @ (Func::Sin | Func::Cos), u) if (1..=MAX_WAVES).contains(&n) && linear_in(u, var).is_some() => {
                waves.extend((0..n).map(|_| (*k == Func::Cos, (**u).clone())));
            }
            _ => rest.push(f.clone()),
        }
    }
    let rest = mul(rest);
    if waves.len() < 2 || waves.len() as i64 > MAX_WAVES {
        return None;
    }
    // Dividing by a wave is a job for substitution.
    if rest.any(&|e| matches!(e, Expr::Func(Func::Sin | Func::Cos | Func::Tan, _))) {
        return None;
    }
    let half = rat(1, 2);
    let mut sum: Vec<(Rational, bool, Expr)> = vec![(Rational::one(), true, Expr::int(0))];
    for (cosine, u) in waves {
        let mut next = Vec::with_capacity(sum.len() * 2);
        for (c, was_cosine, v) in sum {
            let c = c * &half;
            let (minus, plus) = (sub(&v, &u), add([v, u.clone()]));
            match (was_cosine, cosine) {
                (true, true) => next.extend([(c.clone(), true, minus), (c, true, plus)]),
                (false, false) => next.extend([(c.clone(), true, minus), (-c, true, plus)]),
                (false, true) => next.extend([(c.clone(), false, minus), (c, false, plus)]),
                (true, false) => next.extend([(-c.clone(), false, minus), (c, false, plus)]),
            }
        }
        sum = next;
        // Collect equal waves so the sum grows with the power and not with its exponential.
        let mut kept: std::collections::BTreeMap<(bool, Expr), Rational> = std::collections::BTreeMap::new();
        for (c, cosine, v) in sum {
            *kept.entry((cosine, v)).or_insert_with(Rational::zero) += c;
        }
        sum = kept.into_iter().filter(|(_, c)| !c.is_zero()).map(|((cosine, v), c)| (c, cosine, v)).collect();
    }
    Some(add(sum.into_iter().map(|(c, cosine, v)| {
        mul([Expr::Num(c), rest.clone(), func(if cosine { Func::Cos } else { Func::Sin }, &v)])
    })))
}

/// `∫ p·L = P·L - ∫ P·L'` for a logarithm or an inverse function `L`.
pub(crate) fn logarithmic_parts(search: &mut Search, g: &Expr, var: &str, depth: usize) -> Option<Expr> {
    let factors = factors(g);
    let at = factors.iter().position(|f| {
        let base = match f {
            Expr::Pow(p) if p[1].as_integer().is_some_and(|n| *n > 0.into()) => &p[0],
            _ => f,
        };
        matches!(base, Expr::Func(Func::Ln | Func::Asin | Func::Acos | Func::Atan, _)) && base.contains_var(var)
    })?;
    let rest = mul(factors.iter().enumerate().filter(|(k, _)| *k != at).map(|(_, f)| f.clone()));
    let whole = search.antiderivative(&rest, var, depth + 1)?;
    let left = simplify(&mul([whole.clone(), derivative(&factors[at], var)]));
    let tail = search.antiderivative(&left, var, depth + 1)?;
    Some(sub(&mul([whole, factors[at].clone()]), &tail))
}

/// `∫ P·h = P·H - ∫ P'·H` for a polynomial `P` against a function that integrates to `H`.
pub(crate) fn polynomial_parts(search: &mut Search, g: &Expr, var: &str, depth: usize) -> Option<Expr> {
    let (polynomial, rest): (Vec<&Expr>, Vec<&Expr>) = factors(g).iter().partition(|f| UPoly::from_expr(f, var).is_some());
    if polynomial.is_empty() || rest.is_empty() {
        return None;
    }
    let p = mul(polynomial.into_iter().cloned());
    let whole = search.antiderivative(&mul(rest.into_iter().cloned()), var, depth + 1)?;
    let left = simplify(&mul([derivative(&p, var), whole.clone()]));
    let tail = search.antiderivative(&left, var, depth + 1)?;
    Some(sub(&mul([p, whole]), &tail))
}

/// `P(x)·Q(x)^(k/2)` for a quadratic `Q` and odd `k ≥ -1`, as `R·√Q + λ·∫ 1/√Q`.
pub(crate) fn radical(g: &Expr, var: &str) -> Option<Expr> {
    let mut polynomial = Vec::new();
    let mut root = None;
    for f in factors(g) {
        match f {
            Expr::Pow(p) if p[1].as_num().is_some_and(|n| *n.denom() == 2.into()) && root.is_none() => {
                root = Some((p[0].clone(), p[1].as_num()?.clone()));
            }
            _ => polynomial.push(f.clone()),
        }
    }
    let (q, k) = root?;
    let q_coefficients = polynomial_in(&q, var)?;
    let [c, b, a] = q_coefficients.as_slice() else { return None };
    let extra = (k + rat(1, 2)).to_integer().to_i64()?;
    // ∫ Q^(-3/2) has no 1/√Q part at all.
    let bend = simplify(&sub(c, &div(&powi(b, 2), &scale(&rat(4, 1), a))));
    let opens_down = constant_sign(a) == Some(Ordering::Less);
    if opens_down && is_nonneg(&neg(&bend)) {
        // Q = a·centre² + bend is never positive, so its root is nowhere real.
        return None;
    }
    let centre = add([Expr::var(var), div(b, &scale(&rat(2, 1), a))]);
    if extra == -1 && polynomial.is_empty() && !bend.is_zero() {
        return Some(div(&centre, &mul([bend, sqrt(q)])));
    }
    if !(0..=6).contains(&extra) {
        return None;
    }
    polynomial.push(powi(&q, extra));
    let mut p = polynomial_in(&mul(polynomial), var)?;
    let mut r = Vec::new();
    while p.len() > 1 {
        // (r·xᵐ·√Q)' = r·[(m+1)a·xᵐ⁺¹ + (m+½)b·xᵐ + m·c·xᵐ⁻¹]/√Q cancels the top coefficient.
        let m = p.len() as i64 - 2;
        let top = p.pop()?;
        let step = div(&top, &scale(&rat(m + 1, 1), a));
        let lower = |by: Rational, e: &Expr| scale(&by, &mul([step.clone(), e.clone()]));
        let at = m as usize;
        p[at] = sub(&p[at], &lower(rat(2 * m + 1, 2), b));
        if m > 0 {
            p[at - 1] = sub(&p[at - 1], &lower(rat(m, 1), c));
        }
        r.push(mul([step, powi(&Expr::var(var), m)]));
    }
    let head = mul([add(r), sqrt(q.clone())]);
    let lambda = p.pop().unwrap_or_else(|| Expr::int(0));
    if lambda.is_zero() {
        return Some(head);
    }
    let tail = if bend.is_zero() {
        return None;
    } else if is_positive(a) {
        let root = sqrt(a.clone());
        let inside = add([mul([root.clone(), centre]), sqrt(q)]);
        div(&func(Func::Ln, &func(Func::Abs, &inside)), &root)
    } else if opens_down {
        let down = neg(a);
        div(&func(Func::Asin, &mul([centre, sqrt(div(&down, &bend))])), &sqrt(down))
    } else {
        return None;
    };
    Some(add([head, mul([lambda, tail])]))
}
