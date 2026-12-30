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

/// Real and never negative, wherever it is defined.
pub(crate) fn is_nonneg(e: &Expr) -> bool {
    match e {
        Expr::Num(r) => !r.is_negative(),
        Expr::Const(c) => *c != Constant::I,
        Expr::Var(_) => false,
        Expr::Add(v) => v.iter().all(is_nonneg) || constant_sign(e) == Some(Ordering::Greater),
        Expr::Mul(v) => v.iter().all(is_nonneg) || constant_sign(e) == Some(Ordering::Greater),
        Expr::Pow(p) => {
            let real = !e.has_i();
            // A fractional or symbolic real power is only defined on a nonnegative base.
            let principal = !matches!(&p[1], Expr::Num(n) if n.is_integer());
            let whole = p[1].as_integer().is_some_and(is_even);
            let negative_root = p[0].is_negative_num() && principal;
            real && !negative_root && (is_nonneg(&p[0]) || principal || whole)
        }
        Expr::Neg(_) => constant_sign(e) == Some(Ordering::Greater),
        Expr::Func(Func::Abs | Func::Exp | Func::Sqrt | Func::Acos, x) => !x.has_i() && !x.is_negative_num(),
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
