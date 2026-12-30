//! Step-traced calculus and optimisation: Riemann sums, Newton and secant root finding, and
//! gradient descent with momentum. Every number comes from evaluating the learner's expression
//! through [`crate::numeric`]; iterations are bounded and stop before anything becomes infinite.
//!
//! Slopes, antiderivatives and algebra steps are exact, through [`crate::sym`], wherever its reading
//! of an expression agrees with the numeric one.

use crate::linalg::{format_number as num, record, StepTrace};
use crate::numeric::{NumericError, NumericExpr};
use crate::sym::{self, AntiderivativeCheck, Ball, BallError, Equivalence, Expr, SymError};
use serde::Serialize;
use thiserror::Error;

/// Most subintervals a Riemann sum may use.
pub const MAX_PARTITIONS: usize = 1000;
/// Most iterations of a root finder.
pub const MAX_ITERATIONS: usize = 50;
/// Most steps of a descent.
pub const MAX_DESCENT_STEPS: usize = 500;
/// A coordinate or value past this has run away.
const RUNAWAY: f64 = 1e8;
/// Evaluations the reference integral may spend before the integral is called unbounded.
const REFERENCE_BUDGET: usize = 200_000;

#[derive(Debug, Error, Clone, PartialEq)]
pub enum CalcError {
    #[error(transparent)]
    Expression(#[from] NumericError),
    #[error("the expression may only use {allowed}, not `{found}`")]
    Variable { allowed: &'static str, found: String },
    #[error("the interval needs two different finite ends")]
    Interval,
    #[error("use between 1 and {MAX_PARTITIONS} subintervals")]
    Partitions,
    #[error("Simpson's rule needs an even number of subintervals")]
    OddSimpson,
    #[error("f is undefined or infinite at {0}")]
    Undefined(String),
    #[error("the area does not settle on this interval, so the integral may not exist")]
    Unbounded,
    #[error("that antiderivative does not differentiate back to f at x = {0}")]
    NotAntiderivative(String),
    #[error("the antiderivative breaks near x = {0}, so F(b) - F(a) is not the area")]
    Broken(String),
    #[error("{0} is out of range")]
    Parameter(&'static str),
    #[error(transparent)]
    Symbolic(#[from] SymError),
}

fn compile(expr: &str, allowed: &[&str], shown: &'static str) -> Result<NumericExpr, CalcError> {
    let compiled = NumericExpr::parse(expr)?;
    match compiled.var_names().iter().find(|v| !allowed.contains(&v.as_str())) {
        Some(found) => Err(CalcError::Variable { allowed: shown, found: found.clone() }),
        None => Ok(compiled),
    }
}

/// `f(x)` of an expression in at most the one variable `x`; `None` where it is not a finite number.
fn at(f: &NumericExpr, x: f64) -> Option<f64> {
    let values: &[f64] = if f.var_names().is_empty() { &[] } else { &[x] };
    f.eval_slice(values).ok()
}

fn need(f: &NumericExpr, x: f64) -> Result<f64, CalcError> {
    at(f, x).filter(|y| y.abs() <= 1e150).ok_or_else(|| CalcError::Undefined(format!("x = {}", num(x))))
}

/// Five-point stencil, falling back to a narrow central difference next to the edge of a domain.
fn derivative(f: impl Fn(f64) -> Option<f64>, x: f64) -> Option<f64> {
    let h = 5e-4 * x.abs().max(1.0);
    let wide = (|| Some((f(x - 2.0 * h)? - 8.0 * f(x - h)? + 8.0 * f(x + h)? - f(x + 2.0 * h)?) / (12.0 * h)))();
    wide.or_else(|| {
        let h = 1e-7 * x.abs().max(1.0);
        Some((f(x + h)? - f(x - h)?) / (2.0 * h))
    })
    .filter(|d| d.is_finite())
}

/* ---- Exact readings ---- */

/// The value of `e` at a point, where its enclosure is tight.
fn exact_at(e: &Expr, env: &[(&str, f64)]) -> Option<f64> {
    let env: Option<Vec<(&str, Ball)>> = env.iter().map(|(n, x)| Some((*n, Ball::point(*x)?))).collect();
    let y = sym::eval_ball(e, &env?).ok()?;
    (y.width() <= 1e-9 * y.magnitude().max(1.0)).then(|| y.midpoint())
}

/// The symbolic reading of an expression, when it means what the numeric engine computes. The two
/// differ on `-x^2` and `2^3^2`, and only the numeric engine knows functions such as `floor`.
fn exact_reading(expr: &str, f: &NumericExpr) -> Option<Expr> {
    let e = sym::parse_expr(expr).ok()?;
    let mut agreed = 0;
    for k in 0..24 {
        let x = 0.37 + 0.61 * f64::from(k / 2);
        let env: Vec<(&str, f64)> = ["x", "y"].into_iter().zip(if k % 2 == 0 { [x, 0.5 - x] } else { [-x, x] }).collect();
        if let (Ok(want), Some(got)) = (f.eval_named(&env), exact_at(&e, &env)) {
            if (want - got).abs() > 1e-9 * want.abs().max(1.0) {
                return None;
            }
            agreed += 1;
        }
    }
    (agreed > 0).then_some(e)
}

/// The exact derivative of an expression whose two readings agree.
fn exact_slope(expr: &str, f: &NumericExpr, var: &str) -> Option<Expr> {
    sym::diff(&exact_reading(expr, f)?, var).ok()
}

/// An expression ready to show.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ExactForm {
    pub plain: String,
    pub latex: String,
}

impl From<&Expr> for ExactForm {
    fn from(e: &Expr) -> Self {
        Self { plain: e.to_string(), latex: e.to_latex() }
    }
}

/// `f'`, in closed form.
pub fn exact_derivative(expr: &str) -> Result<ExactForm, CalcError> {
    Ok(ExactForm::from(&sym::diff(&sym::parse_expr(expr)?, "x")?))
}

/// Whether `candidate` is an antiderivative of `expr`, by algebra and by intervals.
pub fn check_antiderivative(expr: &str, candidate: &str) -> Result<AntiderivativeCheck, CalcError> {
    Ok(sym::verify_antiderivative(&sym::parse_expr(expr)?, &sym::parse_expr(candidate)?, "x")?)
}

/// Whether one line of algebra may be rewritten as the next.
pub fn check_step(before: &str, after: &str) -> Result<Equivalence, CalcError> {
    Ok(sym::equivalent(&sym::parse_expr(before)?, &sym::parse_expr(after)?))
}

/// A definite integral found by the fundamental theorem.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ExactIntegral {
    pub antiderivative: ExactForm,
    /// The area certainly lies between these two numbers.
    pub lo: f64,
    pub hi: f64,
}

/// `∫ f` from `a` to `b` through a proved antiderivative, with a guaranteed enclosure.
pub fn exact_integral(expr: &str, a: f64, b: f64) -> Result<ExactIntegral, CalcError> {
    let f = sym::parse_expr(expr)?;
    interval(a, b)?;
    real_on(&f, a, b)?;
    let big = sym::integrate(&f, "x")?;
    if let Some(x) = first_break(&big, |x| exact_at(&f, &[("x", x)]), a, b) {
        return Err(CalcError::Broken(num(x)));
    }
    let end = |x: f64| -> Result<Ball, CalcError> {
        let x = Ball::point(x).ok_or(CalcError::Interval)?;
        Ok(sym::eval_ball(&big, &[("x", x)])?)
    };
    let area = end(b)?.sub(end(a)?).map_err(SymError::from)?;
    Ok(ExactIntegral { antiderivative: ExactForm::from(&big), lo: area.lo(), hi: area.hi() })
}

/// Irregular points of the interval, which miss the poles and zeros that sit at round numbers.
fn scattered(a: f64, b: f64, n: u32) -> impl Iterator<Item = f64> {
    let shift = |i: u32| (f64::from(i) * std::f64::consts::SQRT_2).fract();
    (0..n).map(move |i| a + (b - a) * (f64::from(i) + 0.1 + 0.8 * shift(i + 1)) / f64::from(n))
}

/// An error unless `f` is a real function of `x` alone, defined throughout the interval but for
/// single points such as a pole.
fn real_on(f: &Expr, a: f64, b: f64) -> Result<(), SymError> {
    if let Some(other) = f.variables().iter().find(|v| ***v != *"x") {
        return Err(SymError::Unbound(other.to_string()));
    }
    if sym::simplify(f).has_i() {
        return Err(SymError::NotReal);
    }
    for x in scattered(a, b, 64) {
        let x = Ball::point(x).ok_or(SymError::NotReal)?;
        if let Err(e @ SymError::Ball(BallError::Domain(_))) = sym::eval_ball(f, &[("x", x)]) {
            return Err(e);
        }
    }
    Ok(())
}

/// A point of the interval where the slope of an antiderivative certainly is not `f`.
fn slope_mismatch(slope: &Expr, f: &Expr, a: f64, b: f64) -> Option<f64> {
    let Equivalence::Refuted { at } = sym::equivalent(slope, f) else { return None };
    let enclosed = |e: &Expr, x: f64| sym::eval_ball(e, &[("x", Ball::point(x)?)]).ok();
    let apart = |x: &f64| enclosed(slope, *x).zip(enclosed(f, *x)).is_some_and(|(s, y)| !s.overlaps(y));
    // Algebra alone refutes everywhere. A point may lie outside the interval: x is |x| on [0, 1].
    let anywhere = at.is_empty().then(|| a.midpoint(b));
    scattered(a, b, 256).find(apart).or(anywhere)
}

/// The first place found inside the interval where the antiderivative `big` of `f` jumps or runs
/// off. A part of the interval on which `big` has an enclosure has no such place.
fn first_break(big: &Expr, f: impl Fn(f64) -> Option<f64>, a: f64, b: f64) -> Option<f64> {
    const CELLS: usize = 4000;
    const ZOOM: f64 = 1000.0;
    let (a, b) = (a.min(b), a.max(b));
    let narrow = 1e-12 * a.abs().max(b.abs()).max(1.0);
    let value = |x: f64| exact_at(big, &[("x", x)]);
    let size = |x: f64| (a..=b).contains(&x).then(|| f(x).map(f64::abs)).flatten();
    // Report the round number the cell surrounds, not the cell's own last digits.
    let place = |x: f64| (x / (ZOOM * narrow)).round() * (ZOOM * narrow);
    let mut cells = vec![(a, b)];
    for _ in 0..CELLS {
        let (l, r) = cells.pop()?;
        if sym::eval_ball(big, &[("x", Ball::new(l, r)?)]).is_ok() {
            continue;
        }
        let width = r - l;
        if width > narrow {
            let m = l.midpoint(r);
            cells.extend([(m, r), (l, m)]);
            continue;
        }
        if l == a || r == b {
            // The ends themselves are evaluated on their own.
            continue;
        }
        let jumps = match (value(l), value(r)) {
            (Some(l), Some(r)) => (r - l).abs() > 1e-3 * l.abs().max(r.abs()).max(1.0),
            _ => true,
        };
        // Around 1/x the area |f|·width stays the same at every zoom; around 1/√x it shrinks away.
        let mass = |l: f64, r: f64| Some(size(l)?.min(size(r)?) * (r - l));
        let near = mass(l, r);
        let far = mass(l - ZOOM * width, r + ZOOM * width);
        if jumps || near.zip(far).is_some_and(|(near, far)| near >= 0.4 * far && far > 0.0) {
            return Some(place(l.midpoint(r)));
        }
    }
    None
}

/* ---- Riemann sums and the fundamental theorem ---- */

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Rule {
    Left,
    Right,
    Midpoint,
    Trapezoid,
    Simpson,
}

impl Rule {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "left" => Some(Self::Left),
            "right" => Some(Self::Right),
            "midpoint" | "mid" => Some(Self::Midpoint),
            "trapezoid" | "trapezoidal" | "trap" => Some(Self::Trapezoid),
            "simpson" | "simpsons" => Some(Self::Simpson),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Left => "left",
            Self::Right => "right",
            Self::Midpoint => "midpoint",
            Self::Trapezoid => "trapezoid",
            Self::Simpson => "Simpson",
        }
    }

    /// The error falls like `h^order`.
    fn order(self) -> i32 {
        match self {
            Self::Left | Self::Right => 1,
            Self::Midpoint | Self::Trapezoid => 2,
            Self::Simpson => 4,
        }
    }
}

/// One strip (for Simpson, one double strip). `y0`, `ym`, `y1` shape its top edge.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct Strip {
    pub x0: f64,
    pub x1: f64,
    pub y0: f64,
    pub ym: f64,
    pub y1: f64,
    pub area: f64,
    /// The signed area from `a` through this strip.
    pub cumulative: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Riemann {
    pub rule: Rule,
    pub a: f64,
    pub b: f64,
    pub n: usize,
    pub strips: Vec<Strip>,
    pub sum: f64,
    /// The integral to about ten digits, computed independently of `rule`.
    pub reference: f64,
    /// `sum - reference`.
    pub error: f64,
    /// Richardson's estimate from doubling `n`, which needs no reference.
    pub error_estimate: f64,
    pub steps: Vec<StepTrace>,
}

fn strips(f: &NumericExpr, a: f64, b: f64, n: usize, rule: Rule) -> Result<Vec<Strip>, CalcError> {
    let h = (b - a) / n as f64;
    let width = if rule == Rule::Simpson { 2 } else { 1 };
    let mut out = Vec::with_capacity(n / width);
    let mut cumulative = 0.0;
    for i in (0..n).step_by(width) {
        let x0 = a + i as f64 * h;
        let x1 = if i + width == n { b } else { a + (i + width) as f64 * h };
        let mid = 0.5 * (x0 + x1);
        let (y0, ym, y1) = match rule {
            Rule::Left => {
                let y = need(f, x0)?;
                (y, y, y)
            }
            Rule::Right => {
                let y = need(f, x1)?;
                (y, y, y)
            }
            Rule::Midpoint => {
                let y = need(f, mid)?;
                (y, y, y)
            }
            Rule::Trapezoid => {
                let (l, r) = (need(f, x0)?, need(f, x1)?);
                (l, 0.5 * (l + r), r)
            }
            Rule::Simpson => (need(f, x0)?, need(f, mid)?, need(f, x1)?),
        };
        let area = match rule {
            Rule::Simpson => (x1 - x0) / 6.0 * (y0 + 4.0 * ym + y1),
            _ => (x1 - x0) * ym,
        };
        cumulative += area;
        out.push(Strip { x0, x1, y0, ym, y1, area, cumulative });
    }
    Ok(out)
}

fn total(f: &NumericExpr, a: f64, b: f64, n: usize, rule: Rule) -> Result<f64, CalcError> {
    Ok(strips(f, a, b, n, rule)?.last().map_or(0.0, |s| s.cumulative))
}

/// Adaptive Simpson on a fixed initial mesh. An integrand that cannot be resolved within the
/// budget (a pole inside the interval) is reported, never returned as a number.
fn reference_integral(f: &NumericExpr, a: f64, b: f64) -> Result<f64, CalcError> {
    struct Piece {
        a: f64,
        b: f64,
        fa: f64,
        fm: f64,
        fb: f64,
        depth: u32,
    }
    const MESH: usize = 64;
    let area = |p: &Piece| (p.b - p.a) / 6.0 * (p.fa + 4.0 * p.fm + p.fb);
    // Irrational offsets keep an interior pole from hiding between equally spaced samples.
    let edge = |i: usize| match i {
        0 => a,
        MESH => b,
        i => a + (b - a) * (i as f64 + 0.1 * (i as f64 * std::f64::consts::SQRT_2).fract()) / MESH as f64,
    };
    let mut stack = Vec::with_capacity(MESH);
    let mut scale = 0.0;
    for i in 0..MESH {
        let (x0, x1) = (edge(i), edge(i + 1));
        let piece = Piece { a: x0, b: x1, fa: need(f, x0)?, fm: need(f, 0.5 * (x0 + x1))?, fb: need(f, x1)?, depth: 0 };
        scale += area(&piece).abs();
        stack.push(piece);
    }
    let tol = 1e-11 * scale.max(1.0) / MESH as f64;
    let (mut sum, mut spent) = (0.0, 0usize);
    while let Some(p) = stack.pop() {
        spent += 2;
        if spent > REFERENCE_BUDGET {
            return Err(CalcError::Unbounded);
        }
        let m = 0.5 * (p.a + p.b);
        let (lm, rm) = (need(f, 0.5 * (p.a + m))?, need(f, 0.5 * (m + p.b))?);
        let left = Piece { a: p.a, b: m, fa: p.fa, fm: lm, fb: p.fm, depth: p.depth + 1 };
        let right = Piece { a: m, b: p.b, fa: p.fm, fm: rm, fb: p.fb, depth: p.depth + 1 };
        let fine = area(&left) + area(&right);
        let gap = fine - area(&p);
        if gap.abs() <= 15.0 * tol / f64::from(1u32 << p.depth.min(10)) {
            sum += fine + gap / 15.0;
        } else if p.depth >= 40 {
            if area(&p).abs() > 1e-6 * scale.max(1.0) {
                return Err(CalcError::Unbounded);
            }
            sum += fine;
        } else {
            stack.push(left);
            stack.push(right);
        }
    }
    Ok(sum)
}

fn interval(a: f64, b: f64) -> Result<(), CalcError> {
    if a.is_finite() && b.is_finite() && a != b && a.abs() <= RUNAWAY && b.abs() <= RUNAWAY {
        Ok(())
    } else {
        Err(CalcError::Interval)
    }
}

pub fn riemann(expr: &str, a: f64, b: f64, n: usize, rule: Rule) -> Result<Riemann, CalcError> {
    let f = compile(expr, &["x"], "x")?;
    interval(a, b)?;
    if !(1..=MAX_PARTITIONS).contains(&n) {
        return Err(CalcError::Partitions);
    }
    if rule == Rule::Simpson && n % 2 == 1 {
        return Err(CalcError::OddSimpson);
    }
    let strips = strips(&f, a, b, n, rule)?;
    let sum = strips.last().map_or(0.0, |s| s.cumulative);
    let reference = reference_integral(&f, a, b)?;
    let error = sum - reference;
    let error_estimate = (total(&f, a, b, n * 2, rule)? - sum).abs() / (f64::from(1 << rule.order()) - 1.0);

    let h = (b - a) / n as f64;
    let mut steps = Vec::new();
    record(
        &mut steps,
        "Cut the interval",
        format!("[{}, {}] in {n} strips of width h = {}.", num(a), num(b), num(h)),
        vec![],
        error.abs(),
    );
    if let Some(first) = strips.first() {
        record(
            &mut steps,
            format!("Measure one strip ({} rule)", rule.name()),
            format!("The first strip, from {} to {}, has area {}.", num(first.x0), num(first.x1), num(first.area)),
            vec![],
            error.abs(),
        );
    }
    record(
        &mut steps,
        "Add the strips",
        format!("The sum is {}; the area itself is {}.", num(sum), num(reference)),
        vec![],
        error.abs(),
    );
    record(
        &mut steps,
        "Halve the strips",
        format!(
            "The error shrinks like h^{}; doubling the strips predicts an error near {}.",
            rule.order(),
            num(error_estimate)
        ),
        vec![],
        error_estimate,
    );
    let mid = &strips[strips.len() / 2];
    let slope = mid.area / (mid.x1 - mid.x0);
    record(
        &mut steps,
        "Fundamental theorem",
        format!(
            "The running area A(x) climbs at the height of the curve: ΔA/Δx = {} on the middle strip, where f({}) = {}.",
            num(slope),
            num(0.5 * (mid.x0 + mid.x1)),
            num(need(&f, 0.5 * (mid.x0 + mid.x1))?)
        ),
        vec![],
        error.abs(),
    );
    Ok(Riemann { rule, a, b, n, strips, sum, reference, error, error_estimate, steps })
}

/// `F(b) - F(a)`, after checking that `F' = f` across the interval and that `F` does not break in it.
pub fn fundamental_theorem(expr: &str, antiderivative: &str, a: f64, b: f64) -> Result<f64, CalcError> {
    let f = compile(expr, &["x"], "x")?;
    let big = compile(antiderivative, &["x"], "x")?;
    interval(a, b)?;
    let reading = exact_reading(antiderivative, &big);
    let slope = reading.as_ref().and_then(|e| sym::diff(e, "x").ok());
    if let (Some(slope), Some(f)) = (&slope, exact_reading(expr, &f)) {
        if let Some(x) = slope_mismatch(slope, &f, a, b) {
            return Err(CalcError::NotAntiderivative(num(x)));
        }
    }
    for i in 0..17 {
        let x = a + (b - a) * (f64::from(i) + 0.5) / 17.0;
        let want = need(&f, x)?;
        let got = slope
            .as_ref()
            .and_then(|e| exact_at(e, &[("x", x)]))
            .or_else(|| derivative(|x| at(&big, x), x))
            .ok_or_else(|| CalcError::Undefined(format!("x = {}", num(x))))?;
        if (got - want).abs() > 1e-6 * want.abs().max(1.0) {
            return Err(CalcError::NotAntiderivative(num(x)));
        }
    }
    let area = need(&big, b)? - need(&big, a)?;
    match reading.and_then(|e| first_break(&e, |x| at(&f, x), a, b)) {
        Some(x) => Err(CalcError::Broken(num(x))),
        None => Ok(area),
    }
}

/* ---- Root finding ---- */

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RootStatus {
    Converged,
    /// A flat tangent (or secant) points nowhere.
    ZeroSlope,
    Diverged,
    /// Every trial step left the set where `f` is defined.
    LeftDomain,
    MaxIterations,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RootIteration {
    pub k: usize,
    pub x: f64,
    pub fx: f64,
    /// `f'(x)` for Newton, the secant slope for secant.
    pub slope: f64,
    /// `y = slope·x + intercept` is the line followed to zero.
    pub intercept: f64,
    pub next_x: f64,
    pub step_delta: f64,
    /// 1 for a full step, smaller when a full step would have made `|f|` grow.
    pub damping: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RootTrace {
    pub status: RootStatus,
    /// Set only when `status` is converged.
    pub root: Option<f64>,
    pub iterations: Vec<RootIteration>,
    pub steps: Vec<StepTrace>,
}

fn settled(x: f64, fx: f64, delta: f64) -> bool {
    fx == 0.0 || (fx.abs() <= 1e-10 && delta.abs() <= 1e-9 * x.abs().max(1.0))
}

/// Damped Newton (`previous = None`) or secant from two starts. `slope_of` is `f'` where it is known.
fn find_root(f: &NumericExpr, slope_of: Option<&Expr>, x0: f64, previous: Option<f64>) -> Result<RootTrace, CalcError> {
    if !x0.is_finite() || x0.abs() > RUNAWAY || previous.is_some_and(|p| !p.is_finite() || p.abs() > RUNAWAY || p == x0) {
        return Err(CalcError::Parameter("the starting point"));
    }
    let method = if previous.is_some() { "secant" } else { "tangent" };
    let mut last = match previous {
        Some(p) => Some((p, need(f, p)?)),
        None => None,
    };
    let (mut x, mut fx) = (x0, need(f, x0)?);
    let mut iterations = Vec::new();
    let mut steps = Vec::new();
    let mut status = RootStatus::MaxIterations;
    let mut delta = f64::INFINITY;

    for k in 0..MAX_ITERATIONS {
        if settled(x, fx, delta) {
            status = RootStatus::Converged;
            break;
        }
        let slope = match last {
            Some((p, fp)) => {
                let d = (fx - fp) / (x - p);
                (d != 0.0 && d.is_finite()).then_some(d)
            }
            None => slope_of.and_then(|e| exact_at(e, &[("x", x)])).or_else(|| derivative(|x| at(f, x), x)),
        };
        let Some(slope) = slope.filter(|s| s.abs() > 1e-10 * fx.abs().min(1.0)) else {
            status = RootStatus::ZeroSlope;
            record(
                &mut steps,
                format!("Step {}", k + 1),
                format!("The {method} at x = {} is flat, so it never reaches zero.", num(x)),
                vec![],
                fx.abs(),
            );
            break;
        };
        let full = -fx / slope;
        if !full.is_finite() || (x + full).abs() > RUNAWAY {
            status = RootStatus::Diverged;
            break;
        }
        // Halve the step while it makes things worse; secant keeps its classic full step.
        let mut damping = 1.0;
        let mut trial = at(f, x + full).map(|y| (x + full, y));
        while damping > 1.0 / 64.0 && trial.is_none_or(|(_, y)| previous.is_none() && y.abs() > fx.abs()) {
            damping *= 0.5;
            trial = at(f, x + damping * full).map(|y| (x + damping * full, y));
        }
        let Some((next, f_next)) = trial else {
            status = RootStatus::LeftDomain;
            break;
        };
        delta = next - x;
        iterations.push(RootIteration {
            k,
            x,
            fx,
            slope,
            intercept: fx - slope * x,
            next_x: next,
            step_delta: delta,
            damping,
        });
        record(
            &mut steps,
            format!("Step {}", k + 1),
            format!(
                "At x = {}, f = {} and the {method} slope is {}. Following it to zero gives x = {}{}.",
                num(x),
                num(fx),
                num(slope),
                num(next),
                if damping < 1.0 { " (step shortened)" } else { "" }
            ),
            vec![],
            f_next.abs(),
        );
        if previous.is_some() {
            last = Some((x, fx));
        }
        (x, fx) = (next, f_next);
    }
    if status == RootStatus::MaxIterations && settled(x, fx, delta) {
        status = RootStatus::Converged;
    }
    let root = (status == RootStatus::Converged).then_some(x);
    Ok(RootTrace { status, root, iterations, steps })
}

pub fn newton(expr: &str, x0: f64) -> Result<RootTrace, CalcError> {
    let f = compile(expr, &["x"], "x")?;
    find_root(&f, exact_slope(expr, &f, "x").as_ref(), x0, None)
}

pub fn secant(expr: &str, x0: f64, x1: f64) -> Result<RootTrace, CalcError> {
    find_root(&compile(expr, &["x"], "x")?, None, x1, Some(x0))
}

/* ---- Gradient descent ---- */

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DescentStatus {
    Converged,
    Diverged,
    MaxSteps,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DescentPoint {
    pub k: usize,
    pub x: f64,
    pub y: f64,
    pub f: f64,
    pub grad_norm: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Descent {
    pub lr: f64,
    pub momentum: f64,
    pub status: DescentStatus,
    /// The start and every finite point after it.
    pub path: Vec<DescentPoint>,
    pub steps: Vec<StepTrace>,
}

/// Heavy-ball descent on `f(x, y)`: `v ← β·v − lr·∇f`, `p ← p + v`.
pub fn gradient_descent(
    expr: &str,
    start: [f64; 2],
    lr: f64,
    momentum: f64,
    max_steps: usize,
) -> Result<Descent, CalcError> {
    let f = compile(expr, &["x", "y"], "x and y")?;
    if !(lr.is_finite() && lr > 0.0 && lr <= 1000.0) {
        return Err(CalcError::Parameter("the step size"));
    }
    if !(0.0..1.0).contains(&momentum) {
        return Err(CalcError::Parameter("momentum (0 up to 1)"));
    }
    if !(1..=MAX_DESCENT_STEPS).contains(&max_steps) {
        return Err(CalcError::Parameter("the step count"));
    }
    if start.iter().any(|v| !v.is_finite() || v.abs() > RUNAWAY) {
        return Err(CalcError::Parameter("the starting point"));
    }
    let slopes = ["x", "y"].map(|v| exact_slope(expr, &f, v));
    let exact = |k: usize, x: f64, y: f64| slopes[k].as_ref().and_then(|e| exact_at(e, &[("x", x), ("y", y)]));
    let value = |x: f64, y: f64| f.eval_named(&[("x", x), ("y", y)]).ok();
    // A point with its value and gradient, or nothing when any of them is not finite.
    let probe = |k: usize, x: f64, y: f64| -> Option<(DescentPoint, [f64; 2])> {
        let here = value(x, y)?;
        let gradient = [
            exact(0, x, y).or_else(|| derivative(|t| value(t, y), x))?,
            exact(1, x, y).or_else(|| derivative(|t| value(x, t), y))?,
        ];
        let grad_norm = gradient[0].hypot(gradient[1]);
        grad_norm.is_finite().then_some((DescentPoint { k, x, y, f: here, grad_norm }, gradient))
    };
    let (first, mut gradient) =
        probe(0, start[0], start[1]).ok_or_else(|| CalcError::Undefined("the starting point".to_string()))?;
    let ceiling = first.f + 1e4 * first.f.abs().max(1.0);
    let mut path = vec![first];
    let mut steps = Vec::new();
    let (mut vx, mut vy) = (0.0, 0.0);
    let mut status = DescentStatus::MaxSteps;

    for k in 1..=max_steps {
        let here = path[path.len() - 1];
        if here.grad_norm <= 1e-6 {
            status = DescentStatus::Converged;
            break;
        }
        vx = momentum * vx - lr * gradient[0];
        vy = momentum * vy - lr * gradient[1];
        let (x, y) = (here.x + vx, here.y + vy);
        let next = (x.abs() <= RUNAWAY && y.abs() <= RUNAWAY).then(|| probe(k, x, y)).flatten();
        let Some((point, g)) = next.filter(|(p, _)| p.f <= ceiling) else {
            status = DescentStatus::Diverged;
            record(
                &mut steps,
                "Stopped",
                format!("Step {k} runs away from the minimum: a step size of {} is too large here.", num(lr)),
                vec![],
                here.grad_norm,
            );
            break;
        };
        record(
            &mut steps,
            format!("Step {k}"),
            format!(
                "Move by ({}, {}) to ({}, {}); f = {}, slope size {}.",
                num(vx),
                num(vy),
                num(x),
                num(y),
                num(point.f),
                num(point.grad_norm)
            ),
            vec![],
            point.grad_norm,
        );
        path.push(point);
        gradient = g;
    }
    if status == DescentStatus::MaxSteps && path.last().is_some_and(|p| p.grad_norm <= 1e-6) {
        status = DescentStatus::Converged;
    }
    Ok(Descent { lr, momentum, status, path, steps })
}
