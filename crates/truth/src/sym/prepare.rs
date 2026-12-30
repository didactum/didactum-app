//! Rewriting an expression into the functions the rational normal form understands.

use super::canon::{add, func, mul, neg, pow, primitive, scale};
use super::expr::{rat, Expr, Func, Rational, SymError};
use super::normal::reduced;
use super::sign::is_positive;
use super::special::factor_rational;
use super::upoly::UPoly;
use num_traits::{One, Signed, Zero};

/// Tangents as quotients, arccosines as
/// arcsines, logarithms of products as sums, roots of perfect powers taken, arguments expanded.
pub(crate) fn prepare(e: &Expr) -> Result<Expr, SymError> {
    Ok(match e {
        Expr::Num(_) | Expr::Const(_) | Expr::Var(_) => e.clone(),
        Expr::Neg(x) => neg(&prepare(x)?),
        Expr::Add(v) => add(v.iter().map(prepare).collect::<Result<Vec<_>, _>>()?),
        Expr::Mul(v) => mul(v.iter().map(prepare).collect::<Result<Vec<_>, _>>()?),
        Expr::Pow(p) if p[1].as_integer().is_some() => pow(prepare(&p[0])?, p[1].clone()),
        Expr::Pow(p) if p[0] == Expr::E => {
            let u = reduced(&p[1])?;
            match split_imaginary(&u) {
                Some((re, im)) => {
                    let turn = add([func(Func::Cos, &im), mul([Expr::I, func(Func::Sin, &im)])]);
                    mul([pow(Expr::E, re), turn])
                }
                None => pow(Expr::E, u),
            }
        }
        Expr::Pow(p) => pow(factored(&p[0])?, reduced(&p[1])?),
        Expr::Func(Func::Tan, x) => {
            let x = reduced(x)?;
            mul([func(Func::Sin, &x), pow(func(Func::Cos, &x), Expr::int(-1))])
        }
        Expr::Func(Func::Acos, x) => {
            add([scale(&rat(1, 2), &Expr::PI), neg(&func(Func::Asin, &reduced(x)?))])
        }
        Expr::Func(Func::Ln, x) if !x.has_i() => log_sum(&factored(x)?),
        Expr::Func(Func::Abs, x) => func(Func::Abs, &factored(x)?),
        Expr::Func(f, x) => func(*f, &reduced(x)?),
    })
}

/// `u = re + i·im`, or `None` when `u` is real or `i` sits inside a function.
fn split_imaginary(u: &Expr) -> Option<(Expr, Expr)> {
    let terms: &[Expr] = if let Expr::Add(v) = u { v } else { std::slice::from_ref(u) };
    let (imaginary, real): (Vec<&Expr>, Vec<&Expr>) = terms.iter().partition(|t| t.has_i());
    let im = add(imaginary.iter().map(|t| mul([(*t).clone(), neg(&Expr::I)])));
    (!imaginary.is_empty() && !im.has_i()).then(|| (add(real.into_iter().cloned()), im))
}

/// Factors of `e` over the rationals, where it is a product or a polynomial in one variable.
fn factored(e: &Expr) -> Result<Expr, SymError> {
    match e {
        Expr::Mul(v) => Ok(mul(v.iter().map(factored).collect::<Result<Vec<_>, _>>()?)),
        Expr::Pow(p) if p[1].as_num().is_some() => Ok(pow(factored(&p[0])?, p[1].clone())),
        Expr::Add(_) => {
            let flat = reduced(e)?;
            if !matches!(flat, Expr::Add(_)) {
                return Ok(flat);
            }
            let names = flat.variables();
            let poly = names.first().filter(|_| names.len() == 1).and_then(|v| Some((v, UPoly::from_expr(&flat, v)?)));
            let Some((var, poly)) = poly else { return Ok(flat) };
            let x = Expr::Var(var.clone());
            let (lead, factors) = poly.factor();
            Ok(mul(factors
                .into_iter()
                .map(|(f, k)| pow(f.to_expr(&x), Expr::int(i64::from(k))))
                .chain([Expr::Num(lead)])))
        }
        _ => reduced(e),
    }
}

/// `ln|e|` over the factors of a product. Where `ln e` is defined the two agree.
fn log_sum(e: &Expr) -> Expr {
    match e {
        Expr::Num(r) if !r.is_zero() => add(factor_rational(&r.abs()).into_iter().map(|(p, k)| {
            mul([Expr::int(k), Expr::apply(Func::Ln, Expr::Num(Rational::from_integer(p)))])
        })),
        Expr::Const(_) if *e == Expr::E => Expr::int(1),
        Expr::Mul(v) => add(v.iter().map(log_sum)),
        Expr::Add(_) if !primitive(e).0.is_one() => {
            let (c, base) = primitive(e);
            add([log_sum(&Expr::Num(c)), log_sum(&base)])
        }
        Expr::Pow(p) if p[0] == Expr::E => p[1].clone(),
        Expr::Pow(p) if !p[0].is_negative_num() && (p[1].as_num().is_some() || is_positive(&p[0])) => {
            mul([p[1].clone(), log_sum(&p[0])])
        }
        Expr::Func(Func::Abs, x) => log_sum(x),
        _ => Expr::apply(Func::Ln, func(Func::Abs, e)),
    }
}
