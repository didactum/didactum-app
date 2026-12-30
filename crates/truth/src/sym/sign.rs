//! What can be said about the sign of an expression from its shape alone.

use super::eval::eval_ball;
use super::expr::{Constant, Expr, Func};
use num_bigint::BigInt;
use num_traits::Signed;
use std::cmp::Ordering;

pub(crate) fn is_even(n: &BigInt) -> bool {
    !n.bit(0)
}

/// The sign of an expression without variables, where intervals can settle it.
pub(crate) fn constant_sign(e: &Expr) -> Option<Ordering> {
    let fixed = !e.any(&|n| matches!(n, Expr::Var(_) | Expr::Const(Constant::I)));
    fixed.then(|| eval_ball(e, &[]).ok()?.sign()).flatten()
}

/// Whether a real root of `e` may exist, which it does not for a negative constant such as `1 - π`.
fn has_root(e: &Expr) -> bool {
    constant_sign(e) != Some(Ordering::Less)
}

/// Real and never negative, wherever it is defined.
pub(crate) fn is_nonneg(e: &Expr) -> bool {
    match e {
        Expr::Num(r) => !r.is_negative(),
        Expr::Const(c) => *c != Constant::I,
        Expr::Var(_) => false,
        Expr::Add(v) => v.iter().all(is_nonneg) || constant_sign(e) == Some(Ordering::Greater),
        Expr::Mul(v) => v.iter().all(is_nonneg) || constant_sign(e) == Some(Ordering::Greater),
        Expr::Pow(p) => {
            // A fractional power is a principal root. A symbolic one says nothing: n may be 1 in xⁿ.
            let settled = match &p[1] {
                Expr::Num(n) if n.is_integer() => is_even(n.numer()),
                Expr::Num(_) => has_root(&p[0]),
                _ => false,
            };
            !e.has_i() && (settled || is_nonneg(&p[0]))
        }
        Expr::Neg(_) => constant_sign(e) == Some(Ordering::Greater),
        Expr::Func(Func::Sqrt, x) => !x.has_i() && has_root(x),
        Expr::Func(Func::Abs | Func::Exp | Func::Acos, x) => !x.has_i(),
        Expr::Func(..) => constant_sign(e) == Some(Ordering::Greater),
    }
}

/// Real and strictly positive, wherever it is defined.
pub(crate) fn is_positive(e: &Expr) -> bool {
    match e {
        Expr::Num(r) => r.is_positive(),
        Expr::Add(v) => {
            v.iter().all(is_nonneg) && v.iter().any(is_positive) || constant_sign(e) == Some(Ordering::Greater)
        }
        Expr::Mul(v) => v.iter().all(is_positive) || constant_sign(e) == Some(Ordering::Greater),
        Expr::Pow(p) => is_positive(&p[0]) && !p[1].has_i(),
        Expr::Const(c) => *c != Constant::I,
        Expr::Func(Func::Exp, x) => !x.has_i(),
        _ => constant_sign(e) == Some(Ordering::Greater),
    }
}
