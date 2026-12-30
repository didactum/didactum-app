//! Exact solutions of equations in one unknown.
//!
//! The equation is reduced to a polynomial in one function of the unknown, the polynomial is solved
//! by factoring and radicals, and the function is inverted. Each candidate is then put back into
//! the equation as it was written, which removes the extra ones that squaring or inverting adds.

use super::ball::BallError;
use super::canon::{add, div, func, mul, neg, pow, powi, scale, sub};
use super::equiv::equivalent;
use super::eval::eval_complex;
use super::expr::{check_var, rat, Expr, Func, SymError};
use super::normal::{numerator, reduced};
use super::poly::Poly;
use super::roots::polynomial_roots;
use super::sign::constant_sign;
use super::simplify::{canonical, linear_in, simplify};
use super::special::lcm;
use num_bigint::BigInt;
use num_traits::{Signed, ToPrimitive};
use std::cmp::Ordering;

/// Reductions nested inside one another.
const MAX_DEPTH: usize = 6;
/// Members of a periodic family looked at before the whole equation repeats.
const MAX_MEMBERS: i64 = 12;

/// One solution, or one family of them.
#[derive(Debug, Clone, PartialEq)]
pub struct Root {
    pub value: Expr,
    pub multiplicity: u32,
    /// When set, `value + k·period` is a solution for every integer `k`.
    pub period: Option<Expr>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Solutions {
    /// The equation holds wherever it is defined.
    All,
    /// Every solution: all complex ones for a polynomial, all real ones otherwise.
    Roots(Vec<Root>),
}

impl Solutions {
    pub fn roots(&self) -> &[Root] {
        match self {
            Self::All => &[],
            Self::Roots(r) => r,
        }
    }
}

/// Solve `lhs = rhs` for `var`.
pub fn solve_equation(lhs: &Expr, rhs: &Expr, var: &str) -> Result<Solutions, SymError> {
    solve(&Expr::sum(vec![lhs.clone(), Expr::negated(rhs.clone())]), var)
}

/// Solve `e = 0` for `var`. The list is complete: when some part of the equation cannot be solved
/// exactly the result is an error, not the solutions that were found. Coefficients made of other
/// variables are taken to be nonzero.
pub fn solve(e: &Expr, var: &str) -> Result<Solutions, SymError> {
    check_var(var)?;
    let unsolved = || SymError::Unsolved(e.to_string());
    let f = simplify(e);
    if !f.contains_var(var) {
        return match equivalent(e, &Expr::int(0)) {
            v if v.is_proved() => Ok(Solutions::All),
            v if v.is_refuted() => Ok(Solutions::Roots(Vec::new())),
            _ => Err(unsolved()),
        };
    }
    let Some(candidates) = zeros(&f, var, 0) else {
        return if equivalent(e, &Expr::int(0)).is_proved() { Ok(Solutions::All) } else { Err(unsolved()) };
    };
    let mut roots = Vec::new();
    for root in candidates {
        let root = Root { value: simplify(&root.value), ..root };
        roots.extend(match &root.period {
            Some(period) => family(e, var, &root, period).ok_or_else(unsolved)?,
            None if satisfies(e, var, &root.value).ok_or_else(unsolved)? => vec![root],
            None => Vec::new(),
        });
    }
    let mut kept: Vec<Root> = Vec::new();
    for root in roots {
        match kept.iter_mut().find(|r| r.value == root.value && r.period == root.period) {
            Some(same) => same.multiplicity = same.multiplicity.max(root.multiplicity),
            None => kept.push(root),
        }
    }
    let place = |r: &Root| eval_complex(&r.value, &[]).map_or((0.0, 0.0), |z| (z.im.midpoint(), z.re.midpoint()));
    kept.sort_by(|a, b| {
        let ((ai, ar), (bi, br)) = (place(a), place(b));
        (ai != 0.0).cmp(&(bi != 0.0)).then(ar.total_cmp(&br)).then(ai.total_cmp(&bi))
    });
    Ok(Solutions::Roots(kept))
}

/// The members of `root.value + k·period` that solve the equation, for every integer `k` at once.
///
/// When the equation repeats after `n` periods, members `0..n` speak for all the others. Without that
/// (`sin x·ln x = 0`) no number of members would, and the answer is `None`.
fn family(e: &Expr, var: &str, root: &Root, period: &Expr) -> Option<Vec<Root>> {
    let n = periods_to_repeat(e, var, period)?.to_i64().filter(|n| *n <= MAX_MEMBERS)?;
    let mut members = Vec::new();
    for k in 0..n {
        let value = simplify(&add([root.value.clone(), scale(&rat(k, 1), period)]));
        if satisfies(e, var, &value)? {
            members.push(Root { value, period: Some(scale(&rat(n, 1), period)), ..root.clone() });
        }
    }
    Some(if members.len() as i64 == n { vec![root.clone()] } else { members })
}

/// The least `n` for which moving `var` by `n·period` turns every wave in `e` a whole number of times.
/// `None` when `var` also appears elsewhere, or no such `n` is found.
fn periods_to_repeat(e: &Expr, var: &str, period: &Expr) -> Option<BigInt> {
    /// Built from `var` by adding and scaling alone, so defined for every value of it.
    fn everywhere(u: &Expr, var: &str) -> bool {
        matches!(u, Expr::Var(_))
            || !u.contains_var(var)
            || matches!(u, Expr::Add(_) | Expr::Mul(_) | Expr::Neg(_)) && u.children().iter().all(|c| everywhere(c, var))
    }
    match e {
        Expr::Var(v) if **v == *var => None,
        Expr::Func(f @ (Func::Sin | Func::Cos | Func::Tan), u) if everywhere(u, var) && u.contains_var(var) => {
            let (speed, _) = linear_in(&reduced(u).ok()?, var)?;
            let turn = scale(&rat(if *f == Func::Tan { 1 } else { 2 }, 1), &Expr::PI);
            let turns = simplify(&func(Func::Abs, &div(&mul([speed, period.clone()]), &turn)));
            turns.as_num().map(|r| r.denom().clone())
        }
        _ => e.children().iter().try_fold(BigInt::from(1), |n, c| Some(lcm(&n, &periods_to_repeat(c, var, period)?))),
    }
}

/// `e` with `value` in place of `var`, and whether every argument that held `var` still has a value.
///
/// Arguments are put in canonical form one by one, so √(√2 - √2) is √0 and not a rounding error, while
/// ln(-1) - ln(-1) stays undefined. An argument is judged before that: canonical form makes 1 of tan x/tan x.
fn put_back(e: &Expr, var: &str, value: &Expr, defined: &mut bool) -> Expr {
    let mut argument = |x: &Expr| {
        let settled = put_back(x, var, value, defined);
        let broken = matches!(eval_complex(&settled, &[]), Err(SymError::Ball(b)) if b != BallError::Overflow);
        *defined &= !(broken && x.contains_var(var));
        canonical(&settled)
    };
    match e {
        Expr::Var(v) if **v == *var => value.clone(),
        Expr::Func(f, x) => Expr::apply(*f, argument(x)),
        Expr::Pow(p) => Expr::power(argument(&p[0]), argument(&p[1])),
        _ => e.map(&mut |c| put_back(c, var, value, defined)),
    }
}

/// Whether `value` solves the equation as written; `None` when that cannot be decided.
fn satisfies(e: &Expr, var: &str, value: &Expr) -> Option<bool> {
    let mut defined = true;
    let put_back = put_back(e, var, value, &mut defined);
    if !defined {
        return Some(false);
    }
    let verdict = equivalent(&put_back, &Expr::int(0));
    if verdict.holds() {
        return Some(true);
    }
    let constant = put_back.variables().is_empty();
    (verdict.is_refuted() || (constant && eval_complex(&put_back, &[]).is_err())).then_some(false)
}

pub(crate) fn simple(value: Expr) -> Root {
    Root { value, multiplicity: 1, period: None }
}

/// Zeros of a product: those of each factor. Zeros of a denominator are dropped by the final check.
fn product_zeros(factors: &[Expr], var: &str, depth: usize) -> Option<Vec<Root>> {
    let mut out = Vec::new();
    for f in factors.iter().filter(|f| f.contains_var(var)) {
        let (base, times) = match f {
            Expr::Pow(p) if !p[1].contains_var(var) => match p[1].as_num() {
                Some(n) if n.is_negative() => continue,
                Some(n) => (&p[0], n.to_integer().to_u32().unwrap_or(1).max(1)),
                None => (&p[0], 1),
            },
            _ => (f, 1),
        };
        out.extend(zeros(base, var, depth + 1)?.into_iter().map(|r| Root { multiplicity: r.multiplicity * times, ..r }));
    }
    Some(out)
}

/// `c·Π aᵢ^uᵢ + d·Π bᵢ^vᵢ = 0` over constant bases is linear in the exponents after taking logarithms.
fn exponential_balance(gens: &[Expr], num: &Poly) -> Option<Expr> {
    let terms: Vec<_> = num.terms().collect();
    let [(m, c), (n, d)] = terms.as_slice() else { return None };
    let ratio = -(*d / *c);
    let mut sum = vec![neg(&func(Func::Ln, &Expr::Num(ratio.clone())))];
    for (g, base) in gens.iter().enumerate() {
        let times = |m: &[u32]| i64::from(m.get(g).copied().unwrap_or(0));
        let k = times(m) - times(n);
        let log = func(Func::Ln, base);
        if k != 0 && log == Expr::apply(Func::Ln, base.clone()) && base.variables().is_empty() {
            sum.push(scale(&rat(k, 1), &log));
        } else if k != 0 {
            let Expr::Pow(p) = base else { return None };
            sum.push(mul([Expr::int(k), p[1].clone(), func(Func::Ln, &p[0])]));
        }
    }
    ratio.is_positive().then(|| add(sum))
}

/// Candidate zeros of `f`. All real ones are among them, or `None` is returned.
fn zeros(f: &Expr, var: &str, depth: usize) -> Option<Vec<Root>> {
    if depth > MAX_DEPTH {
        return None;
    }
    match f {
        Expr::Mul(v) => return product_zeros(v, var, depth),
        Expr::Pow(p) if p[1].as_num().is_some() => return product_zeros(std::slice::from_ref(f), var, depth),
        _ => {}
    }
    let (field, num) = numerator(f).ok()?;
    let bound: Vec<usize> = (0..field.gens.len()).filter(|g| num.uses(*g) && field.gens[*g].contains_var(var)).collect();
    let parts = |p: &Poly, g: usize| -> Vec<Expr> { p.coefficients(g).iter().map(|c| field.expr(c)).collect() };
    let gen = |g: usize| &field.gens[g];
    let exponential = |g: &usize| matches!(gen(*g), Expr::Pow(p) if !p[0].contains_var(var));
    let logs = |g: &usize| matches!(gen(*g), Expr::Func(Func::Ln, _));
    match bound.as_slice() {
        // Every point is a zero, which is no list of roots.
        [] if num.is_zero() => None,
        [] => Some(Vec::new()),
        [g] if matches!(gen(*g), Expr::Var(_)) => polynomial_roots(&parts(&num, *g)),
        [g] => {
            let mut out = Vec::new();
            for t in polynomial_roots(&parts(&num, *g))? {
                for root in invert(gen(*g), &t.value, var, depth)? {
                    out.push(Root { multiplicity: root.multiplicity * t.multiplicity, ..root });
                }
            }
            Some(out)
        }
        many if many.iter().any(|g| num.coefficients(*g)[0].is_zero()) => {
            // Something divides every term.
            let g = many.iter().find(|g| num.coefficients(**g)[0].is_zero())?;
            let rest = num.div_exact(&Poly::generator(*g, 1))?;
            product_zeros(&[canonical(gen(*g)), field.expr(&rest)], var, depth)
        }
        many if many.iter().all(exponential) => match exponential_balance(&field.gens, &num) {
            Some(balance) => zeros(&simplify(&balance), var, depth + 1),
            None => None,
        },
        many if many.iter().all(logs) => {
            // Σ kᵢ·ln|fᵢ| + c = 0 is Π fᵢ^kᵢ = ±e^-c.
            let mut rest = num.clone();
            let mut product = Vec::new();
            for g in many {
                let [below, k] = <[Poly; 2]>::try_from(rest.coefficients(*g)).ok()?;
                let k = k.as_constant()?;
                let inside = &gen(*g).children()[0];
                let inside = if let Expr::Func(Func::Abs, x) = inside { x } else { inside };
                product.push(pow(inside.clone(), Expr::Num(k)));
                rest = below;
            }
            let level = pow(Expr::E, neg(&field.expr(&rest)));
            let product = mul(product);
            let mut out = zeros(&sub(&product, &level), var, depth + 1)?;
            out.extend(zeros(&add([product, level]), var, depth + 1)?);
            Some(out)
        }
        many => {
            if let Some(g) = many.iter().find(|g| matches!(gen(**g), Expr::Func(Func::Abs, _))) {
                let inside = gen(*g).children()[0].clone();
                let mut out = Vec::new();
                for branch in [inside.clone(), neg(&inside)] {
                    let p = add(parts(&num, *g).into_iter().enumerate().map(|(k, c)| mul([c, powi(&branch, k as i64)])));
                    out.extend(zeros(&p, var, depth + 1)?);
                }
                return Some(out);
            }
            let square_root = |g: &&usize| matches!(gen(**g), Expr::Pow(p) if p[1] == Expr::Num(rat(1, 2)));
            if let Some(g) = many.iter().find(square_root) {
                // a + b·√u = 0 implies a² = b²·u.
                let [a, b] = <[Expr; 2]>::try_from(parts(&num, *g)).ok()?;
                let under = gen(*g).children()[0].clone();
                return zeros(&sub(&powi(&a, 2), &mul([powi(&b, 2), under])), var, depth + 1);
            }
            waves(&field.gens, &num, many, &parts, var, depth)
        }
    }
}

/// Zeros of `a(cos u) + sin u·b(cos u)`.
fn waves(
    gens: &[Expr],
    num: &Poly,
    bound: &[usize],
    parts: &dyn Fn(&Poly, usize) -> Vec<Expr>,
    var: &str,
    depth: usize,
) -> Option<Vec<Root>> {
    let [s, c] = bound else { return None };
    let (Expr::Func(Func::Sin, u), Expr::Func(Func::Cos, v)) = (&gens[*s], &gens[*c]) else { return None };
    if u != v {
        return None;
    }
    let [a, b] = <[Poly; 2]>::try_from(num.coefficients(*s)).ok()?;
    if a.is_zero() {
        let mut out = invert(&gens[*s], &Expr::int(0), var, depth)?;
        for t in polynomial_roots(&parts(&b, *c))? {
            out.extend(invert(&gens[*c], &t.value, var, depth)?);
        }
        return Some(out);
    }
    if let ([zero, k], [b]) = (parts(&a, *c).as_slice(), parts(&b, *c).as_slice()) {
        if zero.is_zero() {
            return unwrap_period(u, &func(Func::Atan, &neg(&div(k, b))), Some(Expr::PI), var, depth);
        }
    }
    // With t = tan(u/2) both waves are rational; the one angle t misses is π.
    let name = format!("_h{depth}");
    let t = Expr::var(&name);
    let norm = powi(&add([Expr::int(1), powi(&t, 2)]), -1);
    let sin = mul([Expr::int(2), t.clone(), norm.clone()]);
    let cos = mul([sub(&Expr::int(1), &powi(&t, 2)), norm]);
    let at = |p: &Poly| add(parts(p, *c).into_iter().enumerate().map(|(k, c)| mul([c, powi(&cos, k as i64)])));
    let rational = add([at(&a), mul([sin, at(&b)])]);
    let turn = scale(&rat(2, 1), &Expr::PI);
    let mut out = unwrap_period(u, &Expr::PI, Some(turn.clone()), var, depth)?;
    for root in zeros(&rational, &name, depth + 1)?.into_iter().filter(|r| !r.value.has_i()) {
        let angle = scale(&rat(2, 1), &func(Func::Atan, &root.value));
        out.extend(unwrap_period(u, &angle, Some(turn.clone()), var, depth)?);
    }
    Some(out)
}

/// Solve `g(x) = t` for a generator `g` of the normal form.
fn invert(g: &Expr, t: &Expr, var: &str, depth: usize) -> Option<Vec<Root>> {
    if t.has_i() {
        return Some(Vec::new());
    }
    let sign = constant_sign(t);
    let beyond_one = |t: &Expr| constant_sign(&sub(&func(Func::Abs, t), &Expr::int(1))) == Some(Ordering::Greater);
    let turn = || Some(scale(&rat(2, 1), &Expr::PI));
    let plain = |u: &Expr, values: Vec<Expr>| -> Option<Vec<Root>> {
        let found: Option<Vec<Vec<Root>>> = values.iter().map(|v| unwrap_period(u, v, None, var, depth)).collect();
        Some(found?.into_iter().flatten().collect())
    };
    match g {
        Expr::Pow(p) if !p[0].contains_var(var) => {
            if t.is_zero() || sign == Some(Ordering::Less) {
                return Some(Vec::new());
            }
            plain(&p[1], vec![div(&func(Func::Ln, t), &func(Func::Ln, &p[0]))])
        }
        Expr::Pow(p) => {
            if sign == Some(Ordering::Less) {
                return Some(Vec::new());
            }
            plain(&p[0], vec![pow(t.clone(), Expr::Num(p[1].as_num()?.recip()))])
        }
        Expr::Func(f, u) => match f {
            Func::Sin | Func::Cos if beyond_one(t) => Some(Vec::new()),
            Func::Sin | Func::Cos => {
                let first = func(if *f == Func::Sin { Func::Asin } else { Func::Acos }, t);
                let second = if *f == Func::Sin { sub(&Expr::PI, &first) } else { neg(&first) };
                let mut out = unwrap_period(u, &first, turn(), var, depth)?;
                // At ±1 the two families are one.
                if !func(Func::Abs, t).is_one() {
                    out.extend(unwrap_period(u, &second, turn(), var, depth)?);
                }
                Some(out)
            }
            Func::Abs => plain(u, vec![t.clone(), neg(t)]),
            Func::Ln => {
                let level = pow(Expr::E, t.clone());
                match &**u {
                    Expr::Func(Func::Abs, inner) => plain(inner, vec![level.clone(), neg(&level)]),
                    _ => plain(u, vec![level]),
                }
            }
            Func::Asin => plain(u, vec![func(Func::Sin, t)]),
            Func::Atan => plain(u, vec![func(Func::Tan, t)]),
            _ => None,
        },
        _ => None,
    }
}

/// Solve `u(x) = value + k·period`.
fn unwrap_period(u: &Expr, value: &Expr, period: Option<Expr>, var: &str, depth: usize) -> Option<Vec<Root>> {
    match (linear_in(u, var), period) {
        (Some((a, b)), period) => {
            let period = period.map(|p| func(Func::Abs, &div(&p, &a)));
            Some(vec![Root { value: div(&sub(value, &b), &a), multiplicity: 1, period }])
        }
        (None, None) => zeros(&sub(u, value), var, depth + 1),
        (None, Some(_)) => None,
    }
}
