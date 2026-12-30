//! Indefinite integration.
//!
//! The search only proposes candidates; [`integrate`] returns one when its derivative is proved to
//! be the integrand, so a wrong rule can cost an answer but cannot produce one.

use super::calculus::{confirms, derivative};
use super::canon::{add, div, func, mul, neg, pow, powi, primitive, recip, scale, sqrt, sub};
use super::expr::{check_var, rat, Expr, Func, Rational, SymError};
use super::integrate_parts::{exponential_wave, logarithmic_parts, polynomial_parts, radical, wave_products};
use super::integrate_rational::{rational, symbolic_quadratic};
use super::normal::reduced;
use super::simplify::{canonical, linear_in, multiple_of, simplify, split_constant};
use num_traits::{Signed, ToPrimitive};
use std::collections::BTreeSet;

/// Nested substitutions and integrations by parts.
const MAX_DEPTH: usize = 5;
/// Integrals looked at in one search, a long one counting as several.
const MAX_STEPS: usize = 100;
/// Integrands larger than this are left alone, so a search that fails does so quickly.
const MAX_SIZE: usize = 160;
/// Substitutions tried on one integral.
const MAX_CANDIDATES: usize = 24;

/// An antiderivative of `e` with respect to `var`, without the constant of integration.
pub fn integrate(e: &Expr, var: &str) -> Result<Expr, SymError> {
    check_var(var)?;
    let missing = || SymError::NoClosedForm(e.to_string());
    let f = simplify(e);
    let found = Search { steps: 0 }.antiderivative(&f, var, 0).ok_or_else(missing)?;
    let plain = without_constant(&canonical(&found), var);
    let short = without_constant(&simplify(&plain), var);
    first_proved(&f, [short, plain], var).ok_or_else(missing)
}

/// The first candidate whose derivative is proved to be `f`.
fn first_proved(f: &Expr, candidates: impl IntoIterator<Item = Expr>, var: &str) -> Option<Expr> {
    candidates.into_iter().find(|g| confirms(f, g, var))
}

fn without_constant(e: &Expr, var: &str) -> Expr {
    match e {
        Expr::Add(v) if e.contains_var(var) => add(v.iter().filter(|t| t.contains_var(var)).cloned()),
        _ => e.clone(),
    }
}

pub(crate) struct Search {
    steps: usize,
}

impl Search {
    /// A candidate antiderivative of a canonical expression.
    pub(crate) fn antiderivative(&mut self, f: &Expr, var: &str, depth: usize) -> Option<Expr> {
        self.steps += 1 + f.node_count() / 12;
        if depth > MAX_DEPTH || self.steps > MAX_STEPS || f.node_count() > MAX_SIZE {
            return None;
        }
        let x = Expr::var(var);
        if !f.contains_var(var) {
            return Some(mul([f.clone(), x]));
        }
        let (c, g) = split_constant(f, var);
        if !c.is_one() {
            return Some(mul([c, self.antiderivative(&g, var, depth)?]));
        }
        if let Expr::Add(terms) = &g {
            let parts: Option<Vec<Expr>> = terms.iter().map(|t| self.antiderivative(t, var, depth + 1)).collect();
            if let Some(parts) = parts {
                return Some(add(parts));
            }
        }
        let direct = table(&g, var)
            .or_else(|| rational(&g, var))
            .or_else(|| symbolic_quadratic(&g, var))
            .or_else(|| exponential_wave(&g, var))
            .or_else(|| radical(&g, var));
        if direct.is_some() {
            return direct;
        }
        if let Some(flat) = wave_products(&g, var) {
            return self.antiderivative(&flat, var, depth + 1);
        }
        self.powers_of_secant(&g, var, depth)
            .or_else(|| self.substitution(&g, var, depth))
            .or_else(|| logarithmic_parts(self, &g, var, depth))
            .or_else(|| polynomial_parts(self, &g, var, depth))
            .or_else(|| {
                let flat = reduced(&g).ok().filter(|h| *h != g && matches!(h, Expr::Add(_)))?;
                self.antiderivative(&flat, var, depth + 1)
            })
            .or_else(|| self.half_angle(&g, var, depth))
    }

    /// `secⁿ`, `cscⁿ` and `tanⁿ` of a linear angle, two powers at a time.
    fn powers_of_secant(&mut self, g: &Expr, var: &str, depth: usize) -> Option<Expr> {
        let Expr::Pow(p) = g else { return None };
        let Expr::Func(f, u) = &p[0] else { return None };
        let n = p[1].as_integer()?.to_i64()?;
        let (a, _) = linear_in(u, var)?;
        let (sin, cos) = (func(Func::Sin, u), func(Func::Cos, u));
        let (head, factor) = match f {
            Func::Cos if n < -2 => (mul([sin, powi(&cos, n + 1)]), rat(n + 2, n + 1)),
            Func::Sin if n < -2 => (neg(&mul([cos, powi(&sin, n + 1)])), rat(n + 2, n + 1)),
            Func::Tan if n >= 2 => {
                let rest = self.antiderivative(&powi(&p[0], n - 2), var, depth + 1)?;
                let head = scale(&rat(1, n - 1), &div(&powi(&p[0], n - 1), &a));
                return Some(sub(&head, &rest));
            }
            _ => return None,
        };
        let rest = self.antiderivative(&powi(&p[0], n + 2), var, depth + 1)?;
        let head = scale(&rat(-1, n + 1), &div(&head, &a));
        Some(add([head, scale(&factor, &rest)]))
    }

    /// Look for `u` with `f = h(u)·u'` among the pieces of `f`.
    fn substitution(&mut self, f: &Expr, var: &str, depth: usize) -> Option<Expr> {
        let name = format!("_t{depth}");
        let t = Expr::var(&name);
        for u in candidates(f, var).into_iter().take(MAX_CANDIDATES) {
            let slope = derivative(&u, var);
            if slope.is_zero() {
                continue;
            }
            let quotient = div(f, &slope);
            if quotient.node_count() > MAX_SIZE {
                continue;
            }
            let quotient = simplify(&quotient);
            let mut inner = replace(&quotient, &u, &t);
            if inner.contains_var(var) {
                // A linear expression, a root of one or its logarithm can be solved for x.
                let (base, value) = match &u {
                    Expr::Pow(p) => {
                        let index = p[1].as_num().map(|r| r.recip()).filter(Rational::is_integer);
                        (&p[0], index.map(|n| pow(t.clone(), Expr::Num(n))))
                    }
                    Expr::Func(Func::Ln, v) => (&**v, Some(pow(Expr::E, t.clone()))),
                    _ => (&u, Some(t.clone())),
                };
                let (Some((a, b)), Some(value)) = (linear_in(base, var), value) else { continue };
                let x = div(&sub(&value, &b), &a);
                inner = simplify(&canonical(&inner.substitute(var, &x)));
            }
            if inner.contains_var(var) || inner == *f {
                continue;
            }
            if let Some(g) = self.antiderivative(&inner, &name, depth + 1) {
                return Some(canonical(&g.substitute(&name, &u)));
            }
        }
        None
    }

    /// `t = tan(u/2)` turns a rational function of `sin u` and `cos u` into one of `t`.
    fn half_angle(&mut self, f: &Expr, var: &str, depth: usize) -> Option<Expr> {
        fn angles(e: &Expr, out: &mut BTreeSet<Expr>) {
            match e {
                Expr::Func(Func::Sin | Func::Cos | Func::Tan, u) => {
                    out.insert((**u).clone());
                }
                _ => e.children().iter().for_each(|c| angles(c, out)),
            }
        }
        let mut seen = BTreeSet::new();
        angles(f, &mut seen);
        let u = seen.first().filter(|_| seen.len() == 1)?;
        let (a, _) = linear_in(u, var)?;
        let name = format!("_t{depth}");
        let t = Expr::var(&name);
        let one = Expr::int(1);
        let norm = add([one.clone(), powi(&t, 2)]);
        let sin = div(&mul([Expr::int(2), t.clone()]), &norm);
        let cos = div(&sub(&one, &powi(&t, 2)), &norm);
        let swap = |e: &Expr| {
            let e = swap_node(e, &func(Func::Tan, u), &div(&sin, &cos));
            swap_node(&swap_node(&e, &func(Func::Sin, u), &sin), &func(Func::Cos, u), &cos)
        };
        let inner = reduced(&mul([canonical(&swap(f)), Expr::int(2), recip(&mul([a, norm.clone()]))])).ok()?;
        if inner.contains_var(var) {
            return None;
        }
        let g = rational(&inner, &name)?;
        Some(canonical(&g.substitute(&name, &func(Func::Tan, &scale(&rat(1, 2), u)))))
    }
}

fn swap_node(e: &Expr, from: &Expr, to: &Expr) -> Expr {
    if e == from {
        to.clone()
    } else {
        e.map(&mut |c| swap_node(c, from, to))
    }
}

/// Integrals of one function, or one power, of a linear argument.
fn table(g: &Expr, var: &str) -> Option<Expr> {
    let one = Expr::int(1);
    let half = |e: Expr| scale(&rat(1, 2), &e);
    let log = |e: &Expr| func(Func::Ln, &func(Func::Abs, e));
    match g {
        Expr::Var(_) => Some(half(powi(g, 2))),
        Expr::Pow(p) if !p[1].contains_var(var) => {
            if let Some((a, _)) = linear_in(&p[0], var) {
                let n = add([p[1].clone(), one]);
                return Some(if n.is_zero() {
                    div(&log(&p[0]), &a)
                } else {
                    div(&pow(p[0].clone(), n.clone()), &mul([a, n]))
                });
            }
            let Expr::Func(f, u) = &p[0] else { return None };
            let (a, _) = linear_in(u, var)?;
            let (sin, cos) = (func(Func::Sin, u), func(Func::Cos, u));
            let whole = match (f, p[1].as_integer()?.to_i64()?) {
                (Func::Cos, -2) => func(Func::Tan, u),
                (Func::Sin, -2) => neg(&div(&cos, &sin)),
                (Func::Cos, -1) => log(&div(&add([one, sin]), &cos)),
                (Func::Sin, -1) => log(&div(&sub(&one, &cos), &sin)),
                (Func::Tan, -1) => log(&sin),
                _ => return None,
            };
            Some(div(&whole, &a))
        }
        Expr::Pow(p) if !p[0].contains_var(var) => {
            let (a, _) = linear_in(&p[1], var)?;
            Some(div(g, &mul([a, func(Func::Ln, &p[0])])))
        }
        Expr::Func(f, u) => {
            let (a, _) = linear_in(u, var)?;
            let u = &**u;
            let leg = || sqrt(sub(&Expr::int(1), &powi(u, 2)));
            let whole = match f {
                Func::Sin => neg(&func(Func::Cos, u)),
                Func::Cos => func(Func::Sin, u),
                Func::Tan => neg(&log(&func(Func::Cos, u))),
                Func::Ln => sub(&mul([u.clone(), g.clone()]), u),
                Func::Asin => add([mul([u.clone(), g.clone()]), leg()]),
                Func::Acos => sub(&mul([u.clone(), g.clone()]), &leg()),
                Func::Atan => {
                    sub(&mul([u.clone(), g.clone()]), &half(func(Func::Ln, &add([one, powi(u, 2)]))))
                }
                Func::Abs => half(mul([u.clone(), g.clone()])),
                Func::Exp | Func::Sqrt => return None,
            };
            Some(div(&whole, &a))
        }
        _ => None,
    }
}

/// Pieces of `f` worth naming, largest first so that `exp(x²)` offers `x²` after itself.
fn candidates(f: &Expr, var: &str) -> Vec<Expr> {
    fn walk(e: &Expr, var: &str, out: &mut BTreeSet<Expr>) {
        if !e.contains_var(var) {
            return;
        }
        match e {
            Expr::Func(..) => {
                out.insert(e.clone());
            }
            Expr::Pow(p) => {
                match (&p[0], p[1].as_num()) {
                    // x⁴ may hide x², and x⁶ also x³.
                    (Expr::Var(_), Some(n)) if n.is_integer() => {
                        let n = n.numer().to_i64().unwrap_or(1).abs();
                        out.extend((2..n).filter(|k| n % k == 0).map(|k| powi(&p[0], k)));
                    }
                    (_, Some(n)) if !n.is_integer() => {
                        out.insert(pow(p[0].clone(), Expr::Num(Rational::new(1.into(), n.denom().clone()))));
                    }
                    _ => {}
                }
                if !matches!(&p[1], Expr::Num(n) if n.is_negative()) {
                    out.insert(e.clone());
                }
                if p[0] == Expr::E {
                    // Every exponential of a multiple of u is a power of the slowest one.
                    out.insert(p[1].clone());
                }
            }
            Expr::Add(_) => {
                out.insert(primitive(e).1);
            }
            _ => {}
        }
        e.children().iter().for_each(|c| walk(c, var, out));
    }
    let mut out = BTreeSet::new();
    walk(f, var, &mut out);
    let mut out: Vec<Expr> = out.into_iter().filter(|u| !matches!(u, Expr::Var(_)) && u != f).collect();
    out.sort_by_key(Expr::node_count);
    out
}

/// Write `e` in terms of `t`, which stands for `u`.
fn replace(e: &Expr, u: &Expr, t: &Expr) -> Expr {
    if e == u {
        return t.clone();
    }
    match (e, u) {
        (Expr::Add(_), Expr::Add(_)) => {
            let ((c, a), (d, b)) = (primitive(e), primitive(u));
            if a == b {
                return scale(&(c / d), t);
            }
        }
        (Expr::Pow(p), Expr::Pow(q)) if p[0] == q[0] => {
            if let Some(r) = multiple_of(&p[1], &q[1]).filter(|r| r.is_integer()) {
                return pow(t.clone(), Expr::Num(r));
            }
        }
        // Even powers of the other wave are polynomials in this one.
        (Expr::Pow(p), Expr::Func(Func::Sin | Func::Cos, v)) => {
            if let (Expr::Func(Func::Sin | Func::Cos, w), Some(n)) = (&p[0], p[1].as_num()) {
                let n = n / rat(2, 1);
                if v == w && p[0] != *u && n.is_integer() {
                    return pow(sub(&Expr::int(1), &powi(t, 2)), Expr::Num(n));
                }
            }
        }
        _ => {}
    }
    canonical(&e.map(&mut |c| replace(c, u, t)))
}

#[cfg(test)]
mod tests {
    use super::super::parse::parse_expr;
    use super::*;

    /// No integrand is known to make the search propose a wrong candidate, so the proof is given some.
    #[test]
    fn only_a_proved_candidate_is_returned() {
        let read = |s: &str| simplify(&parse_expr(s).unwrap());
        let f = read("2x cos(x^2)");
        for wrong in ["cos(x^2)", "sin(x^2) + x/1000000000000", "2 sin(x^2)", "ln(-1 - x^2)"] {
            assert_eq!(first_proved(&f, [read(wrong)], "x"), None, "{wrong}");
        }
        assert_eq!(first_proved(&f, [read("cos(x^2)"), read("sin(x^2)")], "x"), Some(read("sin(x^2)")));
    }

    #[test]
    fn a_root_that_is_nowhere_real_gets_no_candidate() {
        let read = |s: &str| simplify(&parse_expr(s).unwrap());
        for f in ["1/sqrt(-x^2 - 1)", "(-x^2 - 1)^(-3/2)", "1/sqrt(-x^2 - a^2)"] {
            assert_eq!(radical(&read(f), "x"), None, "{f}");
        }
        assert!(radical(&read("1/sqrt(1 - x^2)"), "x").is_some());
    }
}
