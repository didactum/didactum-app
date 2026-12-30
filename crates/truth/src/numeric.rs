//! Reactive numeric expression evaluator (`exmex 0.22.0`), bounded sampling,
//! root finding, local extrema, and steepest-slope computation.
//!
//! *Computed, Never Typed*: bet truth values, curve samples, roots, extrema,
//! and steepest points are always derived numerically from expressions rather
//! than trusted from model text.

use crate::types::NumericEngine;
use exmex::prelude::*;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use thiserror::Error;

/// Maximum allowed expression length in bytes (DoS / stack-overflow guard).
pub const MAX_EXPR_LEN: usize = 4096;
/// Maximum allowed parenthesis nesting depth.
pub const MAX_PAREN_DEPTH: usize = 64;
/// Maximum samples permitted in a single 1D curve query.
pub const MAX_CURVE_STEPS: usize = 100_000;
/// Maximum total grid points permitted in a 2D field query.
pub const MAX_FIELD_CELLS: usize = 250_000;

#[derive(Debug, Error, Clone, PartialEq)]
pub enum NumericError {
    #[error("empty expression")]
    EmptyExpression,
    #[error("expression exceeds maximum length of {MAX_EXPR_LEN} bytes")]
    ExpressionTooLong,
    #[error("parenthesis nesting exceeds maximum depth of {MAX_PAREN_DEPTH}")]
    NestingTooDeep,
    #[error("unbalanced parentheses in expression")]
    UnbalancedParens,
    #[error("parse error: {0}")]
    Parse(String),
    #[error("evaluation error: {0}")]
    Eval(String),
    #[error("missing binding for variable `{0}`")]
    MissingVariable(String),
    #[error("invalid range [{min}, {max}]")]
    InvalidRange { min: f64, max: f64 },
    #[error("invalid sample count: {0}")]
    InvalidSampleCount(String),
    #[error("non-finite evaluation result")]
    NonFinite,
}

/// A sampled point on a 1D curve.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct CurvePoint {
    pub x: f64,
    pub y: f64,
}

/// A sampled 2D scalar field `z = f(x, y)`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Field2D {
    pub xs: Vec<f64>,
    pub ys: Vec<f64>,
    /// Row-major grid of length `nx * ny` (`values[iy * nx + ix]`), `None` where undefined/non-finite.
    pub values: Vec<Option<f64>>,
    pub nx: usize,
    pub ny: usize,
}

/// Classification of a local extremum.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExtremumKind {
    LocalMin,
    LocalMax,
}

/// A computed local minimum or maximum of `f(x)`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Extremum {
    pub kind: ExtremumKind,
    pub x: f64,
    pub y: f64,
}

/// A point where `|f'(x)|` is locally or globally maximized.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct SteepestPoint {
    pub x: f64,
    pub y: f64,
    /// Signed derivative `f'(x)` at this point.
    pub slope: f64,
    /// Absolute slope `|f'(x)|`.
    pub abs_slope: f64,
}

/// Compiled, opaque reactive numeric expression (hides `exmex` types).
#[derive(Debug, Clone)]
pub struct NumericExpr {
    normalized: String,
    compiled: exmex::FlatEx<f64>,
    var_names: Vec<String>,
}

/// Default `exmex`-backed [`NumericEngine`].
#[derive(Debug, Default, Clone, Copy)]
pub struct ExmexNumericEngine;

impl NumericEngine for ExmexNumericEngine {
    fn vars(&self, expr: &str) -> Result<Vec<String>, String> {
        vars(expr).map_err(|e| e.to_string())
    }

    fn eval(&self, expr: &str, bindings: &[(&str, f64)]) -> Result<f64, String> {
        eval(expr, bindings).map_err(|e| e.to_string())
    }
}

/// Known unary/binary function names that must NEVER have `*` inserted between name and `(`.
const KNOWN_FUNCS: &[&str] = &[
    "sin", "cos", "tan", "asin", "acos", "atan", "atan2", "sinh", "cosh", "tanh", "asinh",
    "acosh", "atanh", "exp", "ln", "log", "log10", "log2", "sqrt", "cbrt", "abs", "signum",
    "floor", "ceil", "round", "fact", "min", "max",
];

/// Validate length and parenthesis balance/depth before passing untrusted input to any parser.
pub(crate) fn guard_expr_syntax(raw: &str) -> Result<(), NumericError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(NumericError::EmptyExpression);
    }
    if trimmed.len() > MAX_EXPR_LEN {
        return Err(NumericError::ExpressionTooLong);
    }
    let mut depth: usize = 0;
    for ch in trimmed.chars() {
        match ch {
            '(' => {
                depth += 1;
                if depth > MAX_PAREN_DEPTH {
                    return Err(NumericError::NestingTooDeep);
                }
            }
            ')' => {
                if depth == 0 {
                    return Err(NumericError::UnbalancedParens);
                }
                depth -= 1;
            }
            _ => {}
        }
    }
    if depth != 0 {
        return Err(NumericError::UnbalancedParens);
    }
    Ok(())
}

/// Convert `|inner|` absolute value bars into `abs(inner)` safely (single-level & simple nested).
pub(crate) fn replace_abs_bars(input: &str) -> String {
    if !input.contains('|') {
        return input.to_string();
    }
    let chars: Vec<char> = input.chars().collect();
    let mut out = String::with_capacity(input.len() + 8);
    let mut open_abs = false;
    let mut i = 0;
    while i < chars.len() {
        let ch = chars[i];
        if ch == '|' {
            // Decide whether this '|' opens or closes an abs(...) group.
            // If we're not inside an abs group, or the previous non-space char is an operator/'(', open it.
            let prev = out.chars().rev().find(|c| !c.is_whitespace());
            let starts_expr = matches!(
                prev,
                None | Some('+' | '-' | '*' | '/' | '^' | '(' | ',' | '=')
            );
            if !open_abs || starts_expr {
                out.push_str("abs(");
                open_abs = true;
            } else {
                out.push(')');
                open_abs = false;
            }
        } else {
            out.push(ch);
        }
        i += 1;
    }
    if open_abs {
        // Unmatched '|': return raw so parser rejects cleanly instead of corrupting.
        return input.to_string();
    }
    out
}

/// Normalize Unicode math notation and implicit multiplication into clean ASCII math syntax.
///
/// `for_exmex`: when `true`, converts `log(` → `ln(` and `pi` → `PI`, `tau` → `TAU`, `e` → `E` (careful: only `pi`/`tau`, keeping `e` as variable unless uppercase `E` so `e` in algebra doesn't break!).
pub(crate) fn normalize_math_expr(raw: &str, for_exmex: bool) -> String {
    let pre = replace_abs_bars(raw.trim());
    let mut s = String::with_capacity(pre.len() + 16);
    for ch in pre.chars() {
        match ch {
            '−' | '–' | '—' => s.push('-'),
            '×' | '·' | '⋅' | '∗' => s.push('*'),
            '÷' => s.push('/'),
            '²' => s.push_str("^2"),
            '³' => s.push_str("^3"),
            '⁴' => s.push_str("^4"),
            '√' => s.push_str("sqrt"),
            'π' => s.push_str(if for_exmex { "PI" } else { "pi" }),
            'τ' => s.push_str(if for_exmex { "TAU" } else { "tau" }),
            _ => s.push(ch),
        }
    }

    // Tokenize into minimal pieces so we can cleanly insert implicit '*' and rewrite function names.
    #[derive(Debug, Clone, PartialEq)]
    enum Tok {
        Num(String),
        Ident(String),
        LParen,
        RParen,
        Op(char),
    }

    let bytes: Vec<char> = s.chars().collect();
    let mut toks: Vec<Tok> = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i];
        if c.is_whitespace() {
            i += 1;
            continue;
        }
        if c.is_ascii_digit() || (c == '.' && bytes.get(i + 1).is_some_and(|n| n.is_ascii_digit()))
        {
            let start = i;
            let mut has_dot = c == '.';
            i += 1;
            while i < bytes.len() {
                let nc = bytes[i];
                if nc.is_ascii_digit() {
                    i += 1;
                } else if nc == '.' && !has_dot {
                    has_dot = true;
                    i += 1;
                } else if (nc == 'e' || nc == 'E')
                    && bytes.get(i + 1).is_some_and(|m| {
                        m.is_ascii_digit()
                            || ((*m == '+' || *m == '-')
                                && bytes.get(i + 2).is_some_and(|d| d.is_ascii_digit()))
                    })
                {
                    // Scientific notation like 1e-5 or 2.5E3
                    i += 1;
                    if bytes.get(i).is_some_and(|m| *m == '+' || *m == '-') {
                        i += 1;
                    }
                } else {
                    break;
                }
            }
            toks.push(Tok::Num(bytes[start..i].iter().collect()));
            continue;
        }
        if c.is_alphabetic() || c == '_' {
            let start = i;
            i += 1;
            while i < bytes.len() && (bytes[i].is_alphanumeric() || bytes[i] == '_') {
                i += 1;
            }
            let ident: String = bytes[start..i].iter().collect();
            toks.push(Tok::Ident(ident));
            continue;
        }
        match c {
            '(' => toks.push(Tok::LParen),
            ')' => toks.push(Tok::RParen),
            _ => toks.push(Tok::Op(c)),
        }
        i += 1;
    }

    let mut out = String::with_capacity(s.len() + 16);
    for idx in 0..toks.len() {
        let cur = &toks[idx];
        if idx > 0 {
            let prev = &toks[idx - 1];
            let need_mul = match (prev, cur) {
                // 2x, 2sin(x), 2(x+1)
                (Tok::Num(_), Tok::Ident(_) | Tok::LParen) => true,
                // (x+1)(x-1), (x+1)2, (x+1)x
                (Tok::RParen, Tok::LParen | Tok::Num(_) | Tok::Ident(_)) => true,
                // x(y+1) where x is NOT a known function name
                (Tok::Ident(name), Tok::LParen) => !is_known_func(name),
                // x 2 (rare) -> x*2
                (Tok::Ident(_), Tok::Num(_)) => true,
                // Two adjacent idents separated by space, e.g. `sin x` vs `a b`:
                // If prev is a known unary func (`sin x`), emit space (or wrap); otherwise `*`.
                (Tok::Ident(prev_name), Tok::Ident(_)) => !is_known_func(prev_name),
                _ => false,
            };
            if need_mul {
                out.push('*');
            } else if matches!((prev, cur), (Tok::Ident(p), Tok::Ident(_)) if is_known_func(p)) {
                out.push(' ');
            }
        }

        match cur {
            Tok::Num(n) => match n.parse::<f64>() {
                // exmex reads no exponents, so 1e-8 goes in as 0.00000001.
                Ok(v) if for_exmex && v.is_finite() && n.contains(['e', 'E']) => {
                    out.push_str(&v.to_string());
                }
                _ => out.push_str(n),
            },
            Tok::LParen => out.push('('),
            Tok::RParen => out.push(')'),
            Tok::Op(c) => out.push(*c),
            Tok::Ident(name) => {
                let next_is_lparen = matches!(toks.get(idx + 1), Some(Tok::LParen));
                if for_exmex {
                    if next_is_lparen && name == "log" {
                        out.push_str("ln");
                    } else if !next_is_lparen && (name == "pi" || name == "Pi") {
                        out.push_str("PI");
                    } else if !next_is_lparen && (name == "tau" || name == "Tau") {
                        out.push_str("TAU");
                    } else {
                        out.push_str(name);
                    }
                } else if next_is_lparen && name == "ln" {
                    out.push_str("log");
                } else {
                    out.push_str(name);
                }
            }
        }
    }
    // Handle space-applied unary trig like `sin x` -> `sin(x)` for both exmex and symcas
    wrap_bare_unary_func_args(&out)
}

fn is_known_func(name: &str) -> bool {
    KNOWN_FUNCS.contains(&name)
}

/// Rewrite `sin x` / `cos x` / `sqrt x` (when followed by a single space and an identifier or number)
/// into `sin(x)` so both `symcas` and `exmex` parse textbook notation cleanly.
fn wrap_bare_unary_func_args(s: &str) -> String {
    let mut result = s.to_string();
    for func in ["sin", "cos", "tan", "exp", "ln", "log", "sqrt", "abs"] {
        let needle = format!("{func} ");
        let mut rebuilt = String::with_capacity(result.len() + 4);
        let mut rest = result.as_str();
        while let Some(pos) = rest.find(&needle) {
            // Ensure `func` is not part of a longer identifier
            let before_ok = pos == 0
                || !rest[..pos]
                    .chars()
                    .next_back()
                    .is_some_and(|c| c.is_alphanumeric() || c == '_');
            rebuilt.push_str(&rest[..pos]);
            if !before_ok {
                rebuilt.push_str(&needle);
                rest = &rest[pos + needle.len()..];
                continue;
            }
            let after = &rest[pos + needle.len()..];
            // Read one simple atom (identifier or number)
            let atom_len = after
                .chars()
                .take_while(|c| c.is_alphanumeric() || *c == '_' || *c == '.')
                .map(char::len_utf8)
                .sum::<usize>();
            if atom_len > 0 && !after[atom_len..].starts_with('(') {
                rebuilt.push_str(func);
                rebuilt.push('(');
                rebuilt.push_str(&after[..atom_len]);
                rebuilt.push(')');
                rest = &after[atom_len..];
            } else {
                rebuilt.push_str(&needle);
                rest = after;
            }
        }
        rebuilt.push_str(rest);
        result = rebuilt;
    }
    result
}

impl NumericExpr {
    /// Parse and compile an expression string safely.
    pub fn parse(raw: &str) -> Result<Self, NumericError> {
        guard_expr_syntax(raw)?;
        let normalized = normalize_math_expr(raw, true);
        let compiled =
            exmex::parse::<f64>(&normalized).map_err(|e| NumericError::Parse(e.to_string()))?;
        let var_names = compiled.var_names().to_vec();
        Ok(Self {
            normalized,
            compiled,
            var_names,
        })
    }

    /// Return discovered variable names in deterministic order (sorted by `exmex`).
    pub fn var_names(&self) -> &[String] {
        &self.var_names
    }

    /// Return the normalized expression string.
    pub fn normalized(&self) -> &str {
        &self.normalized
    }

    /// Evaluate with named bindings `(var, value)`.
    pub fn eval_named(&self, bindings: &[(&str, f64)]) -> Result<f64, NumericError> {
        let mut values = Vec::with_capacity(self.var_names.len());
        for name in &self.var_names {
            let val = bindings
                .iter()
                .rev()
                .find(|(k, _)| k == name)
                .map(|(_, v)| *v)
                .ok_or_else(|| NumericError::MissingVariable(name.clone()))?;
            values.push(val);
        }
        self.eval_slice(&values)
    }

    /// Evaluate with positional values matching `self.var_names()`.
    pub fn eval_slice(&self, values: &[f64]) -> Result<f64, NumericError> {
        let v = self
            .compiled
            .eval(values)
            .map_err(|e| NumericError::Eval(e.to_string()))?;
        if !v.is_finite() {
            return Err(NumericError::NonFinite);
        }
        Ok(v)
    }

    /// Fast 1-variable evaluation when the expression has 0 or 1 variables (matching `var`).
    fn eval_1d(&self, var: &str, x: f64) -> Result<f64, NumericError> {
        if self.var_names.is_empty() {
            return self.eval_slice(&[]);
        }
        if self.var_names.len() == 1 && self.var_names[0] == var {
            return self.eval_slice(&[x]);
        }
        self.eval_named(&[(var, x)])
    }
}

/// Automatically discover all free variables in a numeric expression (sorted).
pub fn vars(expr: &str) -> Result<Vec<String>, NumericError> {
    let compiled = NumericExpr::parse(expr)?;
    Ok(compiled.var_names)
}

/// Evaluate an expression with slice bindings `&[("x", 1.5), ...]`.
pub fn eval(expr: &str, bindings: &[(&str, f64)]) -> Result<f64, NumericError> {
    let compiled = NumericExpr::parse(expr)?;
    compiled.eval_named(bindings)
}

/// Evaluate an expression with a `BTreeMap` of variable bindings.
pub fn eval_map(expr: &str, bindings: &BTreeMap<String, f64>) -> Result<f64, NumericError> {
    let pairs: Vec<(&str, f64)> = bindings.iter().map(|(k, v)| (k.as_str(), *v)).collect();
    eval(expr, &pairs)
}

/// Sample a 1D curve `y = f(var)` across `[min, max]` with `steps` evenly spaced points.
///
/// Non-finite points (e.g., poles like `1/x` at `x=0`) are safely omitted.
pub fn sample_curve(
    expr: &str,
    var: &str,
    min: f64,
    max: f64,
    steps: usize,
) -> Result<Vec<CurvePoint>, NumericError> {
    if !min.is_finite() || !max.is_finite() || min >= max {
        return Err(NumericError::InvalidRange { min, max });
    }
    if !(2..=MAX_CURVE_STEPS).contains(&steps) {
        return Err(NumericError::InvalidSampleCount(format!(
            "steps must be in 2..={MAX_CURVE_STEPS}, got {steps}"
        )));
    }
    let compiled = NumericExpr::parse(expr)?;
    // Verify no unbound extra variables exist
    for v in compiled.var_names() {
        if v != var {
            return Err(NumericError::MissingVariable(v.clone()));
        }
    }
    let mut pts = Vec::with_capacity(steps);
    let denom = (steps - 1) as f64;
    for i in 0..steps {
        let x = min + (max - min) * (i as f64 / denom);
        if let Ok(y) = compiled.eval_1d(var, x) {
            pts.push(CurvePoint { x, y });
        }
    }
    Ok(pts)
}

/// Sample a 2D scalar field `z = f(x_var, y_var)` over `x_range × y_range` with `nx × ny` samples.
pub fn sample_2d_field(
    expr: &str,
    x_var: &str,
    y_var: &str,
    x_range: (f64, f64),
    y_range: (f64, f64),
    nx: usize,
    ny: usize,
) -> Result<Field2D, NumericError> {
    if !x_range.0.is_finite() || !x_range.1.is_finite() || x_range.0 >= x_range.1 {
        return Err(NumericError::InvalidRange {
            min: x_range.0,
            max: x_range.1,
        });
    }
    if !y_range.0.is_finite() || !y_range.1.is_finite() || y_range.0 >= y_range.1 {
        return Err(NumericError::InvalidRange {
            min: y_range.0,
            max: y_range.1,
        });
    }
    if nx < 2 || ny < 2 || nx.saturating_mul(ny) > MAX_FIELD_CELLS {
        return Err(NumericError::InvalidSampleCount(format!(
            "nx ({nx}) and ny ({ny}) must be >= 2 and nx*ny <= {MAX_FIELD_CELLS}"
        )));
    }
    let compiled = NumericExpr::parse(expr)?;
    for v in compiled.var_names() {
        if v != x_var && v != y_var {
            return Err(NumericError::MissingVariable(v.clone()));
        }
    }

    let xs: Vec<f64> = (0..nx)
        .map(|i| x_range.0 + (x_range.1 - x_range.0) * (i as f64 / (nx - 1) as f64))
        .collect();
    let ys: Vec<f64> = (0..ny)
        .map(|j| y_range.0 + (y_range.1 - y_range.0) * (j as f64 / (ny - 1) as f64))
        .collect();

    let mut values = Vec::with_capacity(nx * ny);
    for &y in &ys {
        for &x in &xs {
            let val = compiled.eval_named(&[(x_var, x), (y_var, y)]).ok();
            values.push(val);
        }
    }
    Ok(Field2D {
        xs,
        ys,
        values,
        nx,
        ny,
    })
}

/// Find real roots of `f(var) = 0` inside `[min, max]` using bracketed bisection plus
/// tangent-root local minimum refinement (catches even-multiplicity roots like `x^2 = 0`).
pub fn find_roots(
    expr: &str,
    var: &str,
    min: f64,
    max: f64,
    samples: usize,
) -> Result<Vec<f64>, NumericError> {
    if !min.is_finite() || !max.is_finite() || min >= max {
        return Err(NumericError::InvalidRange { min, max });
    }
    let n = samples.clamp(16, MAX_CURVE_STEPS);
    let compiled = NumericExpr::parse(expr)?;
    for v in compiled.var_names() {
        if v != var {
            return Err(NumericError::MissingVariable(v.clone()));
        }
    }

    let eval_f = |x: f64| compiled.eval_1d(var, x).ok();
    let mut xs = Vec::with_capacity(n + 1);
    let mut ys = Vec::with_capacity(n + 1);
    for i in 0..=n {
        let x = min + (max - min) * (i as f64 / n as f64);
        xs.push(x);
        ys.push(eval_f(x));
    }

    let mut roots: Vec<f64> = Vec::new();
    let zero_tol = 1e-10;

    // 1. Exact/near-exact grid hits
    for i in 0..=n {
        if let Some(y) = ys[i] {
            if y.abs() <= zero_tol {
                push_unique_sorted(&mut roots, xs[i], 1e-6);
            }
        }
    }

    // 2. Sign-change brackets with bisection
    for i in 0..n {
        let (Some(y0), Some(y1)) = (ys[i], ys[i + 1]) else {
            continue;
        };
        if y0 == 0.0 || y1 == 0.0 {
            continue;
        }
        if (y0 < 0.0 && y1 > 0.0) || (y0 > 0.0 && y1 < 0.0) {
            // Guard against vertical asymptote (e.g. tan(x) or 1/x): check midpoint stays bounded
            let mut a = xs[i];
            let mut b = xs[i + 1];
            let mut fa = y0;
            let mut valid = true;
            for _ in 0..64 {
                let mid = 0.5 * (a + b);
                let Some(fm) = eval_f(mid) else {
                    valid = false;
                    break;
                };
                if fm.abs() <= 1e-13 {
                    a = mid;
                    b = mid;
                    break;
                }
                if (fa < 0.0 && fm < 0.0) || (fa > 0.0 && fm > 0.0) {
                    a = mid;
                    fa = fm;
                } else {
                    b = mid;
                }
            }
            if valid {
                let root = 0.5 * (a + b);
                if let Some(fr) = eval_f(root) {
                    // Reject poles where |f(root)| stays large despite sign flip
                    if fr.abs() < 1e-5 {
                        push_unique_sorted(&mut roots, root, 1e-6);
                    }
                }
            }
        }
    }

    // 3. Even-multiplicity tangent roots (where |f(x)| has a local minimum near 0)
    for i in 1..n {
        let (Some(y_prev), Some(y_cur), Some(y_next)) = (ys[i - 1], ys[i], ys[i + 1]) else {
            continue;
        };
        if y_cur.abs() <= y_prev.abs() && y_cur.abs() <= y_next.abs() {
            let x_star = golden_section_min(|x| eval_f(x).map(f64::abs), xs[i - 1], xs[i + 1], 56);
            if let Some(val) = eval_f(x_star) {
                if val.abs() < 1e-7 {
                    push_unique_sorted(&mut roots, x_star, 1e-5);
                }
            }
        }
    }

    Ok(roots)
}

/// Find interior local minima and maxima of `f(var)` on `[min, max]` refined via golden-section search.
pub fn find_extrema(
    expr: &str,
    var: &str,
    min: f64,
    max: f64,
    samples: usize,
) -> Result<Vec<Extremum>, NumericError> {
    if !min.is_finite() || !max.is_finite() || min >= max {
        return Err(NumericError::InvalidRange { min, max });
    }
    let n = samples.clamp(16, MAX_CURVE_STEPS);
    let compiled = NumericExpr::parse(expr)?;
    for v in compiled.var_names() {
        if v != var {
            return Err(NumericError::MissingVariable(v.clone()));
        }
    }

    let eval_f = |x: f64| compiled.eval_1d(var, x).ok();
    let mut xs = Vec::with_capacity(n + 1);
    let mut ys = Vec::with_capacity(n + 1);
    for i in 0..=n {
        let x = min + (max - min) * (i as f64 / n as f64);
        xs.push(x);
        ys.push(eval_f(x));
    }

    let mut out: Vec<Extremum> = Vec::new();
    for i in 1..n {
        let (Some(y_prev), Some(y_cur), Some(y_next)) = (ys[i - 1], ys[i], ys[i + 1]) else {
            continue;
        };
        // Avoid flat-constant plateaus generating fake extrema
        let is_max = (y_cur >= y_prev && y_cur > y_next) || (y_cur > y_prev && y_cur >= y_next);
        let is_min = (y_cur <= y_prev && y_cur < y_next) || (y_cur < y_prev && y_cur <= y_next);
        if is_max {
            let x_star =
                golden_section_min(|x| eval_f(x).map(|v| -v), xs[i - 1], xs[i + 1], 56);
            if let Some(y_star) = eval_f(x_star) {
                push_unique_extremum(
                    &mut out,
                    Extremum {
                        kind: ExtremumKind::LocalMax,
                        x: x_star,
                        y: y_star,
                    },
                    1e-5,
                );
            }
        } else if is_min {
            let x_star = golden_section_min(eval_f, xs[i - 1], xs[i + 1], 56);
            if let Some(y_star) = eval_f(x_star) {
                push_unique_extremum(
                    &mut out,
                    Extremum {
                        kind: ExtremumKind::LocalMin,
                        x: x_star,
                        y: y_star,
                    },
                    1e-5,
                );
            }
        }
    }
    Ok(out)
}

/// Find the steepest points (maximizing `|f'(var)|`, including endpoints and interior inflection points)
/// on `[min, max]`.
///
/// For `sin(x)` on `[0, 2*pi]`, this computes `x = 0` (`slope = +1`), `x = pi` (`slope = -1`),
/// and `x = 2*pi` (`slope = +1`) directly from the expression!
pub fn find_steepest_points(
    expr: &str,
    var: &str,
    min: f64,
    max: f64,
    samples: usize,
) -> Result<Vec<SteepestPoint>, NumericError> {
    if !min.is_finite() || !max.is_finite() || min >= max {
        return Err(NumericError::InvalidRange { min, max });
    }
    let n = samples.clamp(32, MAX_CURVE_STEPS);
    let compiled = NumericExpr::parse(expr)?;
    for v in compiled.var_names() {
        if v != var {
            return Err(NumericError::MissingVariable(v.clone()));
        }
    }

    let h = ((max - min) * 1e-6).clamp(1e-7, 1e-4);
    let deriv = |x: f64| -> Option<f64> {
        // Use central difference inside, one-sided 2nd-order difference right at endpoints
        if x - h >= min && x + h <= max {
            let fp = compiled.eval_1d(var, x + h).ok()?;
            let fm = compiled.eval_1d(var, x - h).ok()?;
            Some((fp - fm) / (2.0 * h))
        } else if x + 2.0 * h <= max {
            let f0 = compiled.eval_1d(var, x).ok()?;
            let f1 = compiled.eval_1d(var, x + h).ok()?;
            let f2 = compiled.eval_1d(var, x + 2.0 * h).ok()?;
            Some((-3.0 * f0 + 4.0 * f1 - f2) / (2.0 * h))
        } else if x - 2.0 * h >= min {
            let f0 = compiled.eval_1d(var, x).ok()?;
            let f1 = compiled.eval_1d(var, x - h).ok()?;
            let f2 = compiled.eval_1d(var, x - 2.0 * h).ok()?;
            Some((3.0 * f0 - 4.0 * f1 + f2) / (2.0 * h))
        } else {
            None
        }
    };

    let mut xs = Vec::with_capacity(n + 1);
    let mut slopes = Vec::with_capacity(n + 1);
    for i in 0..=n {
        let x = min + (max - min) * (i as f64 / n as f64);
        xs.push(x);
        slopes.push(deriv(x));
    }

    let mut candidates: Vec<SteepestPoint> = Vec::new();
    let mut add_candidate = |x: f64| {
        if let (Ok(y), Some(slope)) = (compiled.eval_1d(var, x), deriv(x)) {
            if !candidates.iter().any(|c| (c.x - x).abs() < 1e-4) {
                candidates.push(SteepestPoint {
                    x,
                    y,
                    slope,
                    abs_slope: slope.abs(),
                });
            }
        }
    };

    // Check endpoints
    if let (Some(s0), Some(s1)) = (slopes[0], slopes[1]) {
        if s0.abs() >= s1.abs() - 1e-9 {
            add_candidate(min);
        }
    }
    if let (Some(sn), Some(sn1)) = (slopes[n], slopes[n - 1]) {
        if sn.abs() >= sn1.abs() - 1e-9 {
            add_candidate(max);
        }
    }

    // Check interior maxima of |f'(x)|
    for i in 1..n {
        let (Some(sp), Some(sc), Some(sn)) = (slopes[i - 1], slopes[i], slopes[i + 1]) else {
            continue;
        };
        if sc.abs() >= sp.abs() && sc.abs() >= sn.abs() && (sc.abs() > sp.abs() || sc.abs() > sn.abs())
        {
            let x_star =
                golden_section_min(|x| deriv(x).map(|s| -s.abs()), xs[i - 1], xs[i + 1], 56);
            add_candidate(x_star);
        }
    }

    if candidates.is_empty() {
        return Ok(candidates);
    }

    // Keep points achieving the global maximum |f'(x)| (within 1e-4 relative tolerance)
    let global_max = candidates
        .iter()
        .map(|c| c.abs_slope)
        .fold(0.0_f64, f64::max);
    let tol = 1e-4 * global_max.max(1.0);
    candidates.retain(|c| (global_max - c.abs_slope) <= tol);
    candidates.sort_by(|a, b| a.x.total_cmp(&b.x));
    Ok(candidates)
}

fn golden_section_min<F: Fn(f64) -> Option<f64>>(f: F, mut a: f64, mut b: f64, iters: usize) -> f64 {
    const INV_PHI: f64 = 0.618_033_988_749_894_9;
    let mut c = b - INV_PHI * (b - a);
    let mut d = a + INV_PHI * (b - a);
    let mut fc = f(c).unwrap_or(f64::INFINITY);
    let mut fd = f(d).unwrap_or(f64::INFINITY);
    for _ in 0..iters {
        if fc < fd {
            b = d;
            d = c;
            fd = fc;
            c = b - INV_PHI * (b - a);
            fc = f(c).unwrap_or(f64::INFINITY);
        } else {
            a = c;
            c = d;
            fc = fd;
            d = a + INV_PHI * (b - a);
            fd = f(d).unwrap_or(f64::INFINITY);
        }
    }
    0.5 * (a + b)
}

fn push_unique_sorted(roots: &mut Vec<f64>, val: f64, eps: f64) {
    if !roots.iter().any(|r| (*r - val).abs() < eps) {
        roots.push(val);
        roots.sort_by(f64::total_cmp);
    }
}

fn push_unique_extremum(list: &mut Vec<Extremum>, item: Extremum, eps: f64) {
    if !list
        .iter()
        .any(|e| e.kind == item.kind && (e.x - item.x).abs() < eps)
    {
        list.push(item);
        list.sort_by(|a, b| a.x.total_cmp(&b.x));
    }
}
