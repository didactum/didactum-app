//! Differentiation, and checking an antiderivative against its integrand.

use super::ball::Ball;
use super::canon::{add, div, func, mul, neg, pow, powi, sub};
use super::equiv::{equivalent, probe_point, Equivalence};
use super::eval::eval_ball;
use super::expr::{check_var, Expr, Func, SymError, MAX_NODES};
use super::simplify::{canonical, simplify};

/// Highest derivative that may be asked for.
const MAX_ORDER: u32 = 64;
/// Intervals an antiderivative is checked on.
const CHECK_INTERVALS: usize = 12;

/// The exact derivative of `e` with respect to `var`.
pub fn diff(e: &Expr, var: &str) -> Result<Expr, SymError> {
    nth_diff(e, var, 1)
}

/// The derivative of the given order; order 0 simplifies `e`.
pub fn nth_diff(e: &Expr, var: &str, order: u32) -> Result<Expr, SymError> {
    check_var(var)?;
    if order > MAX_ORDER {
        return Err(SymError::TooLarge);
    }
    let mut out = simplify(e);
    for _ in 0..order {
        if out.node_count() > MAX_NODES / 4 {
            return Err(SymError::TooLarge);
        }
        out = simplify(&derivative(&out, var));
    }
    Ok(out)
}

/// The differentiation rules, applied to a canonical expression.
pub(crate) fn derivative(e: &Expr, var: &str) -> Expr {
    if !e.contains_var(var) {
        return Expr::int(0);
    }
    match e {
        Expr::Num(_) | Expr::Const(_) => Expr::int(0),
        Expr::Var(_) => Expr::int(1),
        Expr::Neg(x) => neg(&derivative(x, var)),
        Expr::Add(v) => add(v.iter().map(|t| derivative(t, var))),
        Expr::Mul(v) => add((0..v.len()).map(|k| {
            mul(v.iter().enumerate().map(|(j, f)| if j == k { derivative(f, var) } else { f.clone() }))
        })),
        Expr::Pow(p) => {
            let (b, n) = (&p[0], &p[1]);
            let by_base = if b.contains_var(var) {
                mul([n.clone(), pow(b.clone(), sub(n, &Expr::int(1))), derivative(b, var)])
            } else {
                Expr::int(0)
            };
            // 0^n is 0 wherever n is positive, so it does not move with n.
            let by_exponent = if n.contains_var(var) && !b.is_zero() {
                mul([e.clone(), func(Func::Ln, b), derivative(n, var)])
            } else {
                Expr::int(0)
            };
            add([by_base, by_exponent])
        }
        Expr::Func(f, u) => {
            let one = Expr::int(1);
            let square = || powi(u, 2);
            let leg = || pow(sub(&one, &square()), Expr::Num(super::expr::rat(-1, 2)));
            let outer = match f {
                Func::Sin => func(Func::Cos, u),
                Func::Cos => neg(&func(Func::Sin, u)),
                Func::Tan => powi(&func(Func::Cos, u), -2),
                Func::Asin => leg(),
                Func::Acos => neg(&leg()),
                Func::Atan => powi(&add([one.clone(), square()]), -1),
                Func::Exp => e.clone(),
                Func::Ln => powi(u, -1),
                Func::Sqrt => div(&one, &mul([Expr::int(2), e.clone()])),
                Func::Abs => div(u, e),
            };
            mul([outer, derivative(u, var)])
        }
    }
}

/// The result of [`verify_antiderivative`].
#[derive(Debug, Clone, PartialEq)]
pub struct AntiderivativeCheck {
    /// Whether the derivative of the candidate is the integrand.
    pub verdict: Equivalence,
    /// The candidate's derivative.
    pub derivative: Expr,
    /// Intervals on which the candidate's change was enclosed by the integrand's area.
    pub intervals: usize,
}

impl AntiderivativeCheck {
    /// Proved by algebra and confirmed on at least one interval.
    pub fn is_proved(&self) -> bool {
        self.verdict.is_proved() && self.intervals > 0
    }
}

/// Check that `candidate` differentiates to `integrand`, in two independent ways.
///
/// The first compares the symbolic derivative with the integrand. The second never differentiates:
/// by the mean value theorem `F(b) - F(a)` lies in `(b - a)·f([a, b])`, so disjoint enclosures of
/// the two refute the candidate whatever the algebra says.
pub fn verify_antiderivative(integrand: &Expr, candidate: &Expr, var: &str) -> Result<AntiderivativeCheck, SymError> {
    let slope = diff(candidate, var)?;
    let mut verdict = equivalent(&slope, integrand);
    let mut intervals = 0;
    if verdict.is_refuted() {
        return Ok(AntiderivativeCheck { verdict, derivative: slope, intervals });
    }
    let names: Vec<_> = integrand.variables().union(&candidate.variables()).cloned().collect();
    for k in 0..CHECK_INTERVALS * 6 {
        let values: Vec<f64> = (0..names.len()).map(|j| probe_point(k, j)).collect();
        let start = names.iter().position(|n| **n == *var).map_or_else(|| probe_point(k, 0), |j| values[j]);
        let end = start + 1.0 / 1024.0;
        let env = |x: Option<Ball>| -> Option<Vec<(&str, Ball)>> {
            let fixed = names.iter().zip(&values).filter(|(n, _)| ***n != *var);
            let mut env: Vec<(&str, Ball)> = fixed.map(|(n, v)| Some((&**n, Ball::point(*v)?))).collect::<Option<_>>()?;
            env.push((var, x?));
            Some(env)
        };
        let agree = (|| {
            let across = env(Ball::new(start, end))?;
            // Enclosing the candidate across the interval shows it has no jump there.
            eval_ball(candidate, &across).ok()?;
            let height = eval_ball(integrand, &across).ok()?;
            let at = |x: f64| eval_ball(candidate, &env(Ball::point(x))?).ok();
            let change = at(end)?.sub(at(start)?).ok()?;
            let width = Ball::point(end)?.sub(Ball::point(start)?).ok()?;
            Some(change.overlaps(height.mul(width).ok()?))
        })();
        match agree {
            Some(true) => intervals += 1,
            Some(false) => {
                verdict = Equivalence::Refuted { at: names.iter().map(|n| n.to_string()).zip(values).collect() };
                break;
            }
            None => {}
        }
        if intervals == CHECK_INTERVALS {
            break;
        }
    }
    Ok(AntiderivativeCheck { verdict, derivative: slope, intervals })
}

/// `F' = f` proved, for canonical expressions built by the integrator.
pub(crate) fn confirms(integrand: &Expr, candidate: &Expr, var: &str) -> bool {
    equivalent(&derivative(&canonical(candidate), var), integrand).is_proved()
}
