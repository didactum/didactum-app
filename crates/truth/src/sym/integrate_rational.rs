//! Rational functions: polynomial division, partial fractions, logarithms and arctangents.

use super::canon::{add, div, func, mul, neg, powi, scale, sqrt, sub};
use super::expr::{rat, Expr, Func, Rational};
use super::integrate_parts::polynomial_in;
use super::sign::is_nonneg;
use super::simplify::simplify;
use super::upoly::UPoly;
use num_traits::{One, ToPrimitive, Zero};

/// Read `e` as a quotient of polynomials in `var` with rational coefficients.
fn fraction(e: &Expr, var: &str) -> Option<(UPoly, UPoly)> {
    let one = || UPoly::constant(Rational::one());
    match e {
        Expr::Add(v) => v.iter().try_fold((UPoly::constant(Rational::zero()), one()), |(n, d), t| {
            let (p, q) = fraction(t, var)?;
            Some((n.mul(&q)?.add(&p.mul(&d)?), d.mul(&q)?))
        }),
        Expr::Mul(v) => v.iter().try_fold((one(), one()), |(n, d), t| {
            let (p, q) = fraction(t, var)?;
            Some((n.mul(&p)?, d.mul(&q)?))
        }),
        Expr::Pow(p) => {
            let n = p[1].as_integer()?.to_i32()?;
            let (num, den) = fraction(&p[0], var)?;
            let (num, den) = if n < 0 { (den, num) } else { (num, den) };
            Some((num.pow(n.unsigned_abs())?, den.pow(n.unsigned_abs())?))
        }
        _ => Some((UPoly::from_expr(e, var)?, one())),
    }
}

pub(crate) fn rational(g: &Expr, var: &str) -> Option<Expr> {
    let (num, den) = fraction(g, var)?;
    if den.is_zero() {
        return None;
    }
    let x = Expr::var(var);
    let (whole, rest) = num.div_rem(&den);
    let mut out: Vec<Expr> = (0..=whole.degree())
        .map(|k| mul([Expr::Num(whole.coefficient(k) / rat(k as i64 + 1, 1)), powi(&x, k as i64 + 1)]))
        .collect();
    if !rest.is_zero() {
        let (lead, factors) = den.factor();
        if factors.iter().any(|(p, _)| p.degree() > 2) {
            return None;
        }
        for piece in partial_fractions(&rest.scale(&lead.recip()), &factors)? {
            out.push(piece.integral(&x));
        }
    }
    Some(add(out))
}

/// `(slope·x + offset) / base^power`.
struct Piece {
    slope: Rational,
    offset: Rational,
    base: UPoly,
    power: u32,
}

/// Match coefficients of `num = Σ pieceᵢ · den/baseᵢ^powerᵢ`.
fn partial_fractions(num: &UPoly, factors: &[(UPoly, u32)]) -> Option<Vec<Piece>> {
    let product = |skip: usize, less: u32| {
        factors.iter().enumerate().try_fold(UPoly::constant(Rational::one()), |acc, (i, (p, k))| {
            acc.mul(&p.pow(if i == skip { k - less } else { *k })?)
        })
    };
    let mut columns = Vec::new();
    let mut pieces = Vec::new();
    for (i, (p, k)) in factors.iter().enumerate() {
        for power in 1..=*k {
            let cofactor = product(i, power)?;
            for shift in 0..p.degree() {
                columns.push(cofactor.mul(&UPoly::constant(Rational::one()).shifted(shift))?);
            }
            pieces.push((p.clone(), power));
        }
    }
    let solution = solve_linear(&columns, num)?;
    let mut values = solution.into_iter();
    pieces
        .into_iter()
        .map(|(base, power)| {
            let offset = values.next()?;
            let slope = if base.degree() == 2 { values.next()? } else { Rational::zero() };
            Some(Piece { slope, offset, base, power })
        })
        .collect()
}

/// Weights `w` with `Σ wᵢ·columnᵢ = target`, by exact elimination.
fn solve_linear(columns: &[UPoly], target: &UPoly) -> Option<Vec<Rational>> {
    let n = columns.len();
    let mut rows: Vec<Vec<Rational>> = (0..n)
        .map(|k| columns.iter().map(|c| c.coefficient(k)).chain([target.coefficient(k)]).collect())
        .collect();
    for col in 0..n {
        let pivot = (col..n).find(|r| !rows[*r][col].is_zero())?;
        rows.swap(col, pivot);
        let by = rows[col][col].recip();
        rows[col].iter_mut().for_each(|v| *v *= &by);
        let lead = rows[col].clone();
        for (r, row) in rows.iter_mut().enumerate() {
            if r != col && !row[col].is_zero() {
                let by = row[col].clone();
                row.iter_mut().zip(&lead).for_each(|(v, l)| *v -= &by * l);
            }
        }
    }
    Some(rows.into_iter().map(|row| row[n].clone()).collect())
}

impl Piece {
    fn integral(&self, x: &Expr) -> Expr {
        if self.offset.is_zero() && self.slope.is_zero() {
            return Expr::int(0);
        }
        let base = self.base.to_expr(x);
        let k = i64::from(self.power);
        if self.base.degree() == 1 {
            let c = Expr::Num(&self.offset / self.base.lead());
            return mul([
                c,
                if k == 1 {
                    func(Func::Ln, &func(Func::Abs, &base))
                } else {
                    scale(&rat(-1, k - 1), &powi(&base, 1 - k))
                },
            ]);
        }
        let quadratic = [0, 1, 2].map(|k| Expr::Num(self.base.coefficient(k)));
        over_quadratic(&Expr::Num(self.slope.clone()), &Expr::Num(self.offset.clone()), &quadratic, k, x)
    }
}

/// `∫ (s·x + t)/(a·x² + b·x + c)^k`, by the standard reduction in `k`.
fn over_quadratic(s: &Expr, t: &Expr, [c, b, a]: &[Expr; 3], k: i64, x: &Expr) -> Expr {
    let q = add([mul([a.clone(), powi(x, 2)]), mul([b.clone(), x.clone()]), c.clone()]);
    let twice = scale(&rat(2, 1), a);
    let slope = div(s, &twice);
    let offset = sub(t, &mul([slope.clone(), b.clone()]));
    let head = if k == 1 {
        func(Func::Ln, &func(Func::Abs, &q))
    } else {
        scale(&rat(-1, k - 1), &powi(&q, 1 - k))
    };
    let inner = add([mul([twice.clone(), x.clone()]), b.clone()]);
    // 4ac - b²: positive when the quadratic has no real root.
    let gap = simplify(&sub(&mul([Expr::int(4), a.clone(), c.clone()]), &powi(b, 2)));
    if gap.is_zero() {
        // The quadratic is inner²/4a, and inner' = 2a.
        let power = mul([powi(&scale(&rat(4, 1), a), k), powi(&inner, 1 - 2 * k)]);
        return add([mul([slope, head]), mul([offset, div(&power, &scale(&rat(1 - 2 * k, 1), &twice))])]);
    }
    let mut tail = if is_nonneg(&neg(&gap)) {
        // Either root serves, so √a² may be a.
        let root = match sqrt(neg(&gap)) {
            Expr::Mul(v) => mul(v.iter().map(unsigned)),
            other => unsigned(&other),
        };
        let ratio = div(&sub(&inner, &root), &add([inner.clone(), root.clone()]));
        div(&func(Func::Ln, &func(Func::Abs, &ratio)), &root)
    } else {
        let root = sqrt(gap.clone());
        scale(&rat(2, 1), &div(&func(Func::Atan, &div(&inner, &root)), &root))
    };
    for j in 2..=k {
        let first = div(&inner, &mul([Expr::int(j - 1), gap.clone(), powi(&q, j - 1)]));
        let factor = div(&scale(&rat(2 * (2 * j - 3), j - 1), a), &gap);
        tail = add([first, mul([factor, tail])]);
    }
    add([mul([slope, head]), mul([offset, tail])])
}

/// `x` for `|x|`, which has the same square.
fn unsigned(e: &Expr) -> Expr {
    match e {
        Expr::Func(Func::Abs, x) => (**x).clone(),
        _ => e.clone(),
    }
}

/// `(s·x + t)·(a·x² + b·x + c)^-k` with other variables among the coefficients.
pub(crate) fn symbolic_quadratic(g: &Expr, var: &str) -> Option<Expr> {
    let factors: &[Expr] = if let Expr::Mul(v) = g { v } else { std::slice::from_ref(g) };
    let at = factors.iter().position(|f| matches!(f, Expr::Pow(p) if p[1].is_negative_num()))?;
    let Expr::Pow(p) = &factors[at] else { return None };
    let k = p[1].as_integer()?.to_i64()?.checked_neg()?;
    let quadratic: [Expr; 3] = polynomial_in(&p[0], var)?.try_into().ok()?;
    let above = mul(factors.iter().enumerate().filter(|(j, _)| *j != at).map(|(_, f)| f.clone()));
    let mut above = polynomial_in(&above, var)?;
    if above.len() > 2 || k > 8 {
        return None;
    }
    above.resize(2, Expr::int(0));
    Some(over_quadratic(&above[1], &above[0], &quadratic, k, &Expr::var(var)))
}
