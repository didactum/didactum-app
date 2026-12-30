//! Interval evaluation of expression trees, exactly as written.

use super::ball::{Ball, BallError};
use super::expr::{Constant, Expr, Func, Rational, SymError};
use num_traits::{ToPrimitive, Zero};

/// Enclose the value of `e` with each variable ranging over its interval.
pub fn eval_ball(e: &Expr, env: &[(&str, Ball)]) -> Result<Ball, SymError> {
    Ok(match e {
        Expr::Num(r) => Ball::from_rational(r)?,
        Expr::Const(Constant::Pi) => Ball::PI,
        Expr::Const(Constant::E) => Ball::E,
        Expr::Const(Constant::I) => return Err(SymError::NotReal),
        Expr::Var(v) => {
            env.iter().rev().find(|(name, _)| **name == **v).ok_or_else(|| SymError::Unbound(v.to_string()))?.1
        }
        Expr::Add(v) => v.iter().try_fold(Ball::ZERO, |acc, t| Ok::<_, SymError>(acc.add(eval_ball(t, env)?)?))?,
        Expr::Mul(v) => product(v, env)?,
        Expr::Neg(x) => eval_ball(x, env)?.neg(),
        Expr::Pow(p) => {
            let base = &p[0];
            if *base == Expr::E {
                return Ok(eval_ball(&p[1], env)?.exp()?);
            }
            let b = eval_ball(base, env)?;
            match constant_exponent(&p[1]) {
                Some(n) => b.pow_rational(&n)?,
                None => b.pow(eval_ball(&p[1], env)?)?,
            }
        }
        Expr::Func(f, x) => {
            let x = eval_ball(x, env)?;
            match f {
                Func::Sin => x.sin()?,
                Func::Cos => x.cos()?,
                Func::Tan => x.tan()?,
                Func::Asin => x.asin()?,
                Func::Acos => x.acos()?,
                Func::Atan => x.atan()?,
                Func::Exp => x.exp()?,
                Func::Ln => x.ln()?,
                Func::Sqrt => x.sqrt()?,
                Func::Abs => x.abs(),
            }
        }
    })
}

/// A quotient is evaluated as one division, which is tighter than multiplying by a reciprocal.
fn product(factors: &[Expr], env: &[(&str, Ball)]) -> Result<Ball, SymError> {
    let mut acc = Ball::ONE;
    for f in factors {
        acc = match f {
            Expr::Pow(p) if p[1].is_negative_num() && p[1].as_integer().is_some() && p[0] != Expr::E => {
                let n = p[1].as_integer().and_then(ToPrimitive::to_i64).ok_or(BallError::Overflow)?;
                acc.div(eval_ball(&p[0], env)?.powi(n.checked_neg().ok_or(BallError::Overflow)?)?)?
            }
            _ => acc.mul(eval_ball(f, env)?)?,
        };
    }
    Ok(acc)
}

/// The exact value of an exponent such as `-1` or `1/3`, however it was written.
fn constant_exponent(e: &Expr) -> Option<Rational> {
    match e {
        Expr::Num(r) => Some(r.clone()),
        Expr::Neg(x) => constant_exponent(x).map(|r| -r),
        Expr::Mul(v) => v.iter().map(constant_exponent).product(),
        Expr::Pow(p) if p[1] == Expr::int(-1) => constant_exponent(&p[0]).filter(|b| !b.is_zero()).map(|b| b.recip()),
        _ => None,
    }
}

/// A rectangle in the complex plane.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Complex {
    pub re: Ball,
    pub im: Ball,
}

impl Complex {
    pub(crate) fn overlaps(self, o: Self) -> bool {
        self.re.overlaps(o.re) && self.im.overlaps(o.im)
    }

    fn mul(self, o: Self) -> Result<Self, BallError> {
        Ok(Self {
            re: self.re.mul(o.re)?.sub(self.im.mul(o.im)?)?,
            im: self.re.mul(o.im)?.add(self.im.mul(o.re)?)?,
        })
    }

    fn recip(self) -> Result<Self, BallError> {
        let size = self.re.powi(2)?.add(self.im.powi(2)?)?;
        Ok(Self { re: self.re.div(size)?, im: self.im.neg().div(size)? })
    }
}

/// Like [`eval_ball`], for trees where `i` appears in sums, products, integer powers and exponentials.
pub(crate) fn eval_complex(e: &Expr, env: &[(&str, Ball)]) -> Result<Complex, SymError> {
    if !e.has_i() {
        return Ok(Complex { re: eval_ball(e, env)?, im: Ball::ZERO });
    }
    let one = Complex { re: Ball::ONE, im: Ball::ZERO };
    let exp = |x: &Expr| -> Result<Complex, SymError> {
        let z = eval_complex(x, env)?;
        let size = z.re.exp()?;
        Ok(Complex { re: size.mul(z.im.cos()?)?, im: size.mul(z.im.sin()?)? })
    };
    match e {
        Expr::Const(Constant::I) => Ok(Complex { re: Ball::ZERO, im: Ball::ONE }),
        Expr::Neg(x) => eval_complex(x, env).map(|z| Complex { re: z.re.neg(), im: z.im.neg() }),
        Expr::Add(v) => v.iter().try_fold(Complex { re: Ball::ZERO, im: Ball::ZERO }, |acc, t| {
            let z = eval_complex(t, env)?;
            Ok(Complex { re: acc.re.add(z.re)?, im: acc.im.add(z.im)? })
        }),
        Expr::Mul(v) => v.iter().try_fold(one, |acc, t| Ok(acc.mul(eval_complex(t, env)?)?)),
        Expr::Pow(p) if p[0] == Expr::E => exp(&p[1]),
        Expr::Func(Func::Exp, x) => exp(x),
        Expr::Pow(p) => {
            let n = p[1].as_integer().and_then(ToPrimitive::to_i32).filter(|n| n.abs() <= 64).ok_or(SymError::NotReal)?;
            let z = eval_complex(&p[0], env)?;
            let power = (0..n.abs()).try_fold(one, |acc, _| acc.mul(z))?;
            Ok(if n < 0 { power.recip()? } else { power })
        }
        _ => Err(SymError::NotReal),
    }
}
