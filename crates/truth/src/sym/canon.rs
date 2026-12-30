//! Constructors of canonical expressions.
//!
//! Given canonical children each returns a canonical node: sums and products are flat, sorted and
//! collected, numbers are folded, and negation, roots and exponentials are products and powers.
//! A rewrite is applied only when both sides agree wherever both are defined for real variables.

pub(crate) use super::canon_fn::func;
use super::expr::{rat, Expr, Func, Rational};
use super::sign::{is_even, is_nonneg, is_positive};
use super::special::{denested, factor_rational, gcd, i_power, lcm, number_power};
use num_traits::{One, Signed, Zero};
use std::collections::BTreeMap;

/// Split a term into its rational coefficient and the rest.
pub(crate) fn split_coefficient(e: &Expr) -> (Rational, Expr) {
    match e {
        Expr::Num(r) => (r.clone(), Expr::int(1)),
        Expr::Mul(v) => match v.first() {
            Some(Expr::Num(r)) => {
                let rest = &v[1..];
                (r.clone(), if rest.len() == 1 { rest[0].clone() } else { Expr::product(rest.to_vec()) })
            }
            _ => (Rational::one(), e.clone()),
        },
        _ => (Rational::one(), e.clone()),
    }
}

/// `c·e` for a canonical `e`, spread over a sum.
pub(crate) fn scale(c: &Rational, e: &Expr) -> Expr {
    if c.is_zero() {
        return Expr::int(0);
    }
    match e {
        _ if c.is_one() || is_undefined(e) => e.clone(),
        Expr::Num(r) => Expr::Num(r * c),
        Expr::Add(v) => Expr::sum(v.iter().map(|t| scale(c, t)).collect()),
        _ => {
            let (k, rest) = split_coefficient(e);
            let k = k * c;
            if k.is_one() {
                return rest;
            }
            let mut factors = vec![Expr::Num(k)];
            match &rest {
                Expr::Mul(v) => factors.extend(v.iter().cloned()),
                _ => factors.push(rest),
            }
            Expr::product(factors)
        }
    }
}

pub(crate) fn neg(e: &Expr) -> Expr {
    scale(&rat(-1, 1), e)
}

pub(crate) fn sub(a: &Expr, b: &Expr) -> Expr {
    add([a.clone(), neg(b)])
}

pub(crate) fn div(a: &Expr, b: &Expr) -> Expr {
    mul([a.clone(), recip(b)])
}

pub(crate) fn recip(e: &Expr) -> Expr {
    pow(e.clone(), Expr::int(-1))
}

pub(crate) fn powi(e: &Expr, n: i64) -> Expr {
    pow(e.clone(), Expr::int(n))
}

pub(crate) fn sqrt(e: Expr) -> Expr {
    pow(e, Expr::Num(rat(1, 2)))
}

/// `1/0`, which no sum or product brings back.
fn is_undefined(e: &Expr) -> bool {
    matches!(e, Expr::Pow(p) if p[0].is_zero() && p[1].is_negative_num())
}

pub(crate) fn add(terms: impl IntoIterator<Item = Expr>) -> Expr {
    fn collect(e: &Expr, by: &Rational, constant: &mut Rational, out: &mut BTreeMap<Expr, Rational>) {
        match e {
            Expr::Num(r) => *constant += r * by,
            Expr::Add(v) => v.iter().for_each(|t| collect(t, by, constant, out)),
            _ => {
                let (c, rest) = split_coefficient(e);
                match &rest {
                    Expr::Add(_) => collect(&rest, &(c * by), constant, out),
                    _ => *out.entry(rest).or_insert_with(Rational::zero) += c * by,
                }
            }
        }
    }
    let (mut constant, mut out) = (Rational::zero(), BTreeMap::new());
    for t in terms {
        if is_undefined(&t) {
            return t;
        }
        collect(&t, &Rational::one(), &mut constant, &mut out);
    }
    let mut kept = Vec::with_capacity(out.len() + 1);
    if !constant.is_zero() {
        kept.push(Expr::Num(constant));
    }
    kept.extend(out.into_iter().filter(|(_, c)| !c.is_zero()).map(|(rest, c)| scale(&c, &rest)));
    match kept.len() {
        0 => Expr::int(0),
        1 => kept.remove(0),
        _ => Expr::sum(kept),
    }
}

/// Write a sum as `content · primitive`, the primitive part having coprime integer coefficients
/// and a positive leading coefficient. Anything else has content 1.
pub(crate) fn primitive(e: &Expr) -> (Rational, Expr) {
    let Expr::Add(terms) = e else {
        return (Rational::one(), e.clone());
    };
    let coefficients: Vec<Rational> = terms.iter().map(|t| split_coefficient(t).0).collect();
    let content = coefficients
        .iter()
        .fold(Rational::zero(), |g, c| Rational::new(gcd(g.numer(), c.numer()), lcm(g.denom(), c.denom())));
    let content = if leads_negative(e) { -content } else { content };
    (content.clone(), scale(&content.recip(), e))
}

/// The power of the variables in a term; zero for anything that is not a monomial.
pub(crate) fn degree(e: &Expr) -> Rational {
    match e {
        Expr::Var(_) => Rational::one(),
        Expr::Mul(v) => v.iter().map(degree).sum(),
        Expr::Pow(p) => p[1].as_num().map_or_else(Rational::zero, |n| degree(&p[0]) * n),
        Expr::Neg(x) => degree(x),
        _ => Rational::zero(),
    }
}

/// Whether the leading coefficient is negative: that of the first term of the highest degree.
pub(crate) fn leads_negative(e: &Expr) -> bool {
    let Expr::Add(v) = e else { return split_coefficient(e).0.is_negative() };
    let mut lead: Option<(Rational, &Expr)> = None;
    for t in v.iter().filter(|t| t.as_num().is_none()) {
        let d = degree(t);
        if lead.as_ref().is_none_or(|(best, _)| d > *best) {
            lead = Some((d, t));
        }
    }
    lead.is_some_and(|(_, t)| split_coefficient(t).0.is_negative())
}

pub(crate) fn mul(factors: impl IntoIterator<Item = Expr>) -> Expr {
    let mut coefficient = Rational::one();
    let mut pending: Vec<Expr> = factors.into_iter().collect();
    let mut powers: BTreeMap<Expr, Expr> = BTreeMap::new();
    // Joining exponents can expose new numbers or products (√2·√2, |x|·|x|), so repeat until quiet.
    for _ in 0..16 {
        while let Some(f) = pending.pop() {
            match f {
                _ if is_undefined(&f) => return f,
                Expr::Num(r) => coefficient *= r,
                Expr::Mul(v) => pending.extend(v.iter().cloned()),
                Expr::Pow(p) => join(&mut powers, p[0].clone(), p[1].clone()),
                Expr::Add(_) => {
                    let (c, base) = primitive(&f);
                    coefficient *= c;
                    join(&mut powers, base, Expr::int(1));
                }
                _ => join(&mut powers, f, Expr::int(1)),
            }
        }
        for (base, exponent) in std::mem::take(&mut powers) {
            let settled = pow(base.clone(), exponent.clone());
            let same = match &settled {
                Expr::Pow(p) => p[0] == base && p[1] == exponent,
                Expr::Num(_) => false,
                _ => settled == base && exponent.is_one(),
            };
            if same {
                powers.insert(base, exponent);
            } else {
                pending.push(settled);
            }
        }
        if pending.is_empty() {
            break;
        }
    }
    if coefficient.is_zero() {
        return Expr::int(0);
    }
    let mut out: Vec<Expr> =
        powers.into_iter().map(|(b, e)| if e.is_one() { b } else { Expr::power(b, e) }).chain(pending).collect();
    out.sort();
    match out.len() {
        0 => Expr::Num(coefficient),
        1 => scale(&coefficient, &out[0]),
        _ if coefficient.is_one() => Expr::product(out),
        _ => {
            out.insert(0, Expr::Num(coefficient));
            Expr::product(out)
        }
    }
}

fn join(powers: &mut BTreeMap<Expr, Expr>, base: Expr, exponent: Expr) {
    let total = match powers.remove(&base) {
        Some(old) => add([old, exponent]),
        None => exponent,
    };
    powers.insert(base, total);
}

pub(crate) fn pow(b: Expr, e: Expr) -> Expr {
    if e.is_zero() || b.is_one() {
        return Expr::int(1);
    }
    if e.is_one() {
        return b;
    }
    if b.is_zero() && e.is_negative_num() {
        return Expr::power(b, Expr::int(-1));
    }
    let whole = e.as_integer();
    match &b {
        Expr::Num(r) => match &e {
            Expr::Num(n) => number_power(r, n).unwrap_or_else(|| Expr::power(b, e)),
            _ if r.is_positive() => positive_number_power(r, &e),
            _ => Expr::power(b, e),
        },
        Expr::Const(_) if b == Expr::I => whole.map_or_else(|| Expr::power(b.clone(), e.clone()), i_power),
        Expr::Const(_) if b == Expr::E => exponential(&e),
        Expr::Pow(p) => {
            let (inner, first) = (&p[0], &p[1]);
            let real = !b.has_i();
            let first_whole = first.as_integer();
            if whole.is_some() || (real && is_positive(inner)) {
                pow(inner.clone(), mul([first.clone(), e]))
            } else if real && first_whole.is_some_and(is_even) {
                pow(func(Func::Abs, inner), mul([first.clone(), e]))
            } else if real && !inner.is_negative_num() && first.as_num().is_some() {
                // An odd or fractional power is nonnegative only where its base is.
                pow(inner.clone(), mul([first.clone(), e]))
            } else {
                Expr::power(b, e)
            }
        }
        Expr::Mul(v) => {
            if whole.is_some() {
                return mul(v.iter().map(|f| pow(f.clone(), e.clone())));
            }
            let (mut out, mut rest) = (Vec::new(), Vec::new());
            for f in v.iter() {
                match f {
                    Expr::Num(r) if r.is_negative() && !(-r).is_one() => {
                        out.push(pow(Expr::Num(-r), e.clone()));
                        rest.push(Expr::int(-1));
                    }
                    _ if is_nonneg(f) => out.push(pow(f.clone(), e.clone())),
                    _ => rest.push(f.clone()),
                }
            }
            if out.is_empty() {
                return Expr::power(b, e);
            }
            out.push(pow(mul(rest), e));
            mul(out)
        }
        Expr::Add(_) => {
            let (mut c, mut base) = primitive(&b);
            if whole.is_none() && c.is_negative() {
                (c, base) = (-c, neg(&base));
            }
            if whole.is_none() && e.as_num().is_some_and(|n| *n.denom() == 2.into()) {
                if let Some(root) = denested(&base) {
                    return mul([pow(Expr::Num(c), e.clone()), pow(root, scale(&rat(2, 1), &e))]);
                }
            }
            if c.is_one() {
                Expr::power(base, e)
            } else {
                mul([pow(Expr::Num(c), e.clone()), Expr::power(base, e)])
            }
        }
        Expr::Func(Func::Abs, x) if whole.is_some_and(is_even) => pow((**x).clone(), e),
        _ => Expr::power(b, e),
    }
}

/// `r^e` for a positive number and a symbolic exponent, over prime bases: `4^x` is `2^(2x)` and
/// `2^(x + 3/2)` is `2·2^(x + 1/2)`.
fn positive_number_power(r: &Rational, e: &Expr) -> Expr {
    let mut whole = Rational::one();
    let mut parts = Vec::new();
    for (p, k) in factor_rational(r) {
        let (p, exponent) = (Rational::from_integer(p), scale(&rat(k, 1), e));
        let constant = match &exponent {
            Expr::Add(v) => v[0].as_num().map_or_else(Rational::zero, Rational::floor),
            _ => Rational::zero(),
        };
        // An exponent too large to evaluate stays where it is.
        let (exponent, power) = match number_power(&p, &constant) {
            Some(Expr::Num(n)) => (sub(&exponent, &Expr::Num(constant)), n),
            _ => (exponent, Rational::one()),
        };
        whole *= power;
        parts.push(Expr::power(Expr::Num(p), exponent));
    }
    if parts.len() == 1 && whole.is_one() {
        return parts.remove(0);
    }
    parts.push(Expr::Num(whole));
    mul(parts)
}

/// `e^u`, with every logarithm in `u` turned back into a power.
fn exponential(u: &Expr) -> Expr {
    let terms: &[Expr] = if let Expr::Add(v) = u { v } else { std::slice::from_ref(u) };
    let (mut powers, mut rest) = (Vec::new(), Vec::new());
    for t in terms {
        let log = match t {
            Expr::Func(Func::Ln, _) => Some(0),
            Expr::Mul(v) => v.iter().position(|f| matches!(f, Expr::Func(Func::Ln, _))),
            _ => None,
        };
        match (log, t) {
            (Some(_), Expr::Func(_, x)) => powers.push((**x).clone()),
            (Some(k), Expr::Mul(v)) if !t.has_i() => {
                let others = v.iter().enumerate().filter(|(j, _)| *j != k).map(|(_, f)| f.clone());
                powers.push(pow(v[k].children()[0].clone(), mul(others)));
            }
            _ => rest.push(t.clone()),
        }
    }
    if powers.is_empty() {
        return Expr::power(Expr::E, u.clone());
    }
    let rest = add(rest);
    powers.push(if rest.is_zero() { Expr::int(1) } else { pow(Expr::E, rest) });
    mul(powers)
}
