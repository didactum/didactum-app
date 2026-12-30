//! Exact symbolic algebra with interval-checked answers.
//!
//! - [`parse_expr`] reads textbook and LaTeX notation into an immutable [`Expr`] over exact rationals.
//! - [`simplify`] and [`equivalent`] work on a canonical form; [`diff`], [`integrate`] and [`solve`]
//!   return exact expressions.
//! - [`eval_ball`] encloses a value between two floats, rounded outward at every operation, so a
//!   disagreement between two enclosures is a proof and not a rounding accident.
//!
//! Variables stand for real numbers. Two expressions are *equal* when they agree at every real point
//! where both are defined, the usual reading of `x²/x = x` and of `ln(x²) = 2·ln(x)`.

#![forbid(unsafe_code)]

mod ball;
mod ball_fn;
mod calculus;
mod canon;
mod canon_fn;
mod display;
mod equiv;
mod eval;
mod expr;
mod integrate;
mod integrate_parts;
mod integrate_rational;
mod names;
mod normal;
mod parse;
mod poly;
mod prepare;
mod roots;
mod sign;
mod simplify;
mod solve;
mod special;
mod upoly;

pub use ball::{Ball, BallError};
pub use calculus::{diff, nth_diff, verify_antiderivative, AntiderivativeCheck};
pub use equiv::{equivalent, Equivalence};
pub use eval::eval_ball;
pub use expr::{Constant, Expr, Func, Rational, SymError};
pub use integrate::integrate;
pub use parse::{parse_equation, parse_expr};
pub use simplify::simplify;
pub use solve::{solve, solve_equation, Root, Solutions};
