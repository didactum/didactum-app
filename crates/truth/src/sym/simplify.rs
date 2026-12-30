//! Canonical simplification.

use super::canon::{add, func, mul, neg, pow, split_coefficient};
use super::expr::{Expr, Func, Rational, MAX_NODES};
use super::normal::reduced;
use num_traits::ToPrimitive;

/// The canonical form of `e`, cancelled where that makes it shorter.
///
/// The result equals `e` wherever `e` is defined; it may be defined at more points, as `x²/x` is.
#[must_use]
pub fn simplify(e: &Expr) -> Expr {
    let mut best = canonical(e);
    for _ in 0..4 {
        if best.node_count() > MAX_NODES {
            break;
        }
        match reduced(&best) {
            Ok(other) if cost(&other) < cost(&best) => best = canonical(&other),
            _ => break,
        }
    }
    best
}

/// Bottom-up canonical form, with squares of sine and cosine joined.
pub(crate) fn canonical(e: &Expr) -> Expr {
    match e {
        Expr::Num(_) | Expr::Const(_) | Expr::Var(_) => e.clone(),
        Expr::Neg(x) => neg(&canonical(x)),
        Expr::Add(v) => join_squares(add(v.iter().map(canonical))),
        Expr::Mul(v) => mul(v.iter().map(canonical)),
        Expr::Pow(p) => pow(canonical(&p[0]), canonical(&p[1])),
        Expr::Func(f, x) => func(*f, &canonical(x)),
    }
}

/// Fewer nodes first, then shorter numbers.
fn cost(e: &Expr) -> usize {
    fn digits(e: &Expr) -> usize {
        let own = e.as_num().map_or(0, |r| (r.numer().bits() + r.denom().bits() - 1) as usize / 8);
        own + e.children().iter().map(digits).sum::<usize>()
    }
    e.node_count() + digits(e)
}

/// The rest of a term after taking `f(u)²` out of it, for each such factor.
fn square_factors(term: &Expr) -> Vec<(Func, Expr, Expr)> {
    let factors: &[Expr] = if let Expr::Mul(v) = term { v } else { std::slice::from_ref(term) };
    let squares = factors.iter().filter_map(|f| match f {
        Expr::Pow(p) if p[1].as_integer().and_then(ToPrimitive::to_i64).is_some_and(|n| n >= 2) => match &p[0] {
            Expr::Func(g @ (Func::Sin | Func::Cos), u) => Some((*g, p[0].clone(), (**u).clone())),
            _ => None,
        },
        _ => None,
    });
    squares.map(|(g, base, u)| (g, u, mul([term.clone(), pow(base, Expr::int(-2))]))).collect()
}

/// `r·sin²u + r·cos²u → r` and `r - r·sin²u → r·cos²u`.
fn join_squares(mut e: Expr) -> Expr {
    'again: loop {
        let Expr::Add(terms) = &e else { return e };
        for (i, term) in terms.iter().enumerate() {
            for (f, u, rest) in square_factors(term) {
                let other = if f == Func::Sin { Func::Cos } else { Func::Sin };
                let partner = mul([rest.clone(), pow(func(other, &u), Expr::int(2))]);
                let without = |j: usize| terms.iter().enumerate().filter(move |(k, _)| *k != i && *k != j);
                if let Some(j) = terms.iter().position(|t| *t == partner) {
                    e = add(without(j).map(|(_, t)| t.clone()).chain([rest]));
                    continue 'again;
                }
                let opposite = neg(&rest);
                if let Some(j) = terms.iter().position(|t| *t == opposite) {
                    e = add(without(j).map(|(_, t)| t.clone()).chain([neg(&partner)]));
                    continue 'again;
                }
            }
        }
        return e;
    }
}

/// The part of a term that is free of `var`, and the part that is not.
pub(crate) fn split_constant(e: &Expr, var: &str) -> (Expr, Expr) {
    match e {
        _ if !e.contains_var(var) => (e.clone(), Expr::int(1)),
        Expr::Mul(v) => {
            let (free, bound): (Vec<&Expr>, Vec<&Expr>) = v.iter().partition(|f| !f.contains_var(var));
            (mul(free.into_iter().cloned()), mul(bound.into_iter().cloned()))
        }
        _ => (Expr::int(1), e.clone()),
    }
}

/// `e = a·var + b` with `a` and `b` free of `var` and `a` not zero.
pub(crate) fn linear_in(e: &Expr, var: &str) -> Option<(Expr, Expr)> {
    let terms: &[Expr] = if let Expr::Add(v) = e { v } else { std::slice::from_ref(e) };
    let (mut slope, mut offset) = (Vec::new(), Vec::new());
    for t in terms {
        let (c, bound) = split_constant(t, var);
        match bound {
            Expr::Var(_) => slope.push(c),
            _ if bound.is_one() => offset.push(c),
            _ => return None,
        }
    }
    let slope = add(slope);
    (!slope.is_zero()).then(|| (slope, add(offset)))
}

/// The coefficient of a term equal to a rational multiple of `unit`.
pub(crate) fn multiple_of(e: &Expr, unit: &Expr) -> Option<Rational> {
    let ((c, rest), (d, unit)) = (split_coefficient(e), split_coefficient(unit));
    (rest == unit).then(|| c / d)
}
