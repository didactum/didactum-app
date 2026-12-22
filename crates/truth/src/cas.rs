//! Symbolic Computer Algebra System (CAS) wrapping `symcas 0.1.1` with multi-point
//! numeric verification (`exmex 0.22.0`), principal-branch complex evaluation for
//! negative-radicand `sqrt` proofs, derivation step checking, and `verify_math_lie`.
//!
//! No `symcas` types are exposed in the public API.

use crate::numeric::{
    self, guard_expr_syntax, normalize_math_expr, NumericError, NumericExpr,
};
use crate::types::{CasResult, SymbolicEngine, TruthVerdict, Value};
use std::borrow::Cow;
use std::collections::BTreeSet;
use symcas::Context;
use thiserror::Error;

/// Maximum Taylor expansion order permitted (prevents combinatorial blowup).
pub const MAX_TAYLOR_ORDER: u32 = 20;

#[derive(Debug, Error, Clone, PartialEq)]
pub enum CasError {
    #[error("invalid syntax: {0}")]
    Syntax(#[from] NumericError),
    #[error("invalid symbol name `{0}`: must match [A-Za-z_][A-Za-z0-9_]*")]
    InvalidSymbol(String),
    #[error("CAS parse error: {0}")]
    Parse(String),
    #[error("Taylor order {0} exceeds maximum {MAX_TAYLOR_ORDER}")]
    OrderTooHigh(u32),
    #[error("exponent magnitude too large for safe symbolic expansion")]
    ExponentTooLarge,
}

/// Default `symcas 0.1.1`-backed [`SymbolicEngine`].
#[derive(Debug, Default, Clone, Copy)]
pub struct SymcasEngine;

impl SymbolicEngine for SymcasEngine {
    fn eval_simplify(&self, expr: &str) -> Result<CasResult, String> {
        eval_simplify(expr).map_err(|e| e.to_string())
    }

    fn expand(&self, expr: &str) -> Result<CasResult, String> {
        expand(expr).map_err(|e| e.to_string())
    }

    fn factor(&self, expr: &str) -> Result<CasResult, String> {
        factor(expr).map_err(|e| e.to_string())
    }

    fn diff(&self, expr: &str, var: &str) -> Result<CasResult, String> {
        diff(expr, var).map_err(|e| e.to_string())
    }

    fn taylor(&self, expr: &str, var: &str, point: i64, order: u32) -> Result<CasResult, String> {
        taylor(expr, var, point, order).map_err(|e| e.to_string())
    }

    fn to_latex(&self, expr: &str) -> Result<String, String> {
        to_latex(expr).map_err(|e| e.to_string())
    }

    fn verify_equivalence(&self, lhs: &str, rhs: &str) -> TruthVerdict {
        verify_equivalence(lhs, rhs)
    }

    fn verify_derivation_step(&self, prev_eq: &str, next_eq: &str) -> TruthVerdict {
        verify_derivation_step(prev_eq, next_eq)
    }

    fn verify_math_lie(&self, steps: &[&str], lie_index: usize) -> TruthVerdict {
        verify_math_lie(steps, lie_index)
    }
}

fn validate_var_name(var: &str) -> Result<(), CasError> {
    let mut chars = var.chars();
    let ok = matches!(chars.next(), Some(c) if c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_');
    if ok {
        Ok(())
    } else {
        Err(CasError::InvalidSymbol(var.to_string()))
    }
}

/// Guard against astronomical integer literal exponents before symbolic expansion.
fn guard_exponents(normalized: &str) -> Result<(), CasError> {
    let bytes = normalized.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'^' {
            i += 1;
            while i < bytes.len() && (bytes[i] == b' ' || bytes[i] == b'(' || bytes[i] == b'-' || bytes[i] == b'+') {
                i += 1;
            }
            let start = i;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
            if i > start {
                if let Ok(exp_val) = normalized[start..i].parse::<u64>() {
                    if exp_val > 64 {
                        return Err(CasError::ExponentTooLarge);
                    }
                } else {
                    return Err(CasError::ExponentTooLarge);
                }
            }
        } else {
            i += 1;
        }
    }
    Ok(())
}

fn parse_symcas(ctx: &Context, raw: &str) -> Result<symcas::Expr, CasError> {
    guard_expr_syntax(raw)?;
    let norm = normalize_math_expr(raw, false);
    symcas::parse(ctx, &norm).map_err(|e| CasError::Parse(e.to_string()))
}

fn extract_exact_rational(ctx: &Context, expr: &symcas::Expr) -> Option<(i128, i128)> {
    let r = ctx.eval_rational(expr, &[])?;
    let s = r.to_string();
    if let Some((num_s, den_s)) = s.split_once('/') {
        let num = num_s.trim().parse::<i128>().ok()?;
        let den = den_s.trim().parse::<i128>().ok()?;
        if den > 0 {
            Some((num, den))
        } else {
            None
        }
    } else {
        let num = s.trim().parse::<i128>().ok()?;
        Some((num, 1))
    }
}

fn build_cas_result(ctx: &Context, expr: &symcas::Expr) -> CasResult {
    CasResult {
        plain: symcas::plain(ctx, expr),
        latex: symcas::latex(ctx, expr),
        exact_rational: extract_exact_rational(ctx, expr),
    }
}

/// Simplify an expression symbolically and fold exact rationals.
pub fn eval_simplify(expr: &str) -> Result<CasResult, CasError> {
    let ctx = Context::new();
    let parsed = parse_symcas(&ctx, expr)?;
    let simplified = ctx.simplify(&ctx.cancel(&parsed));
    Ok(build_cas_result(&ctx, &simplified))
}

/// Expand products and non-negative integer powers.
pub fn expand(expr: &str) -> Result<CasResult, CasError> {
    guard_expr_syntax(expr)?;
    let norm = normalize_math_expr(expr, false);
    guard_exponents(&norm)?;
    let ctx = Context::new();
    let parsed = symcas::parse(&ctx, &norm).map_err(|e| CasError::Parse(e.to_string()))?;
    let expanded = ctx.simplify(&ctx.expand(&parsed));
    Ok(build_cas_result(&ctx, &expanded))
}

/// Factor a polynomial expression symbolically.
pub fn factor(expr: &str) -> Result<CasResult, CasError> {
    guard_expr_syntax(expr)?;
    let norm = normalize_math_expr(expr, false);
    guard_exponents(&norm)?;
    let ctx = Context::new();
    let parsed = symcas::parse(&ctx, &norm).map_err(|e| CasError::Parse(e.to_string()))?;
    let expanded = ctx.expand(&parsed);
    let factored = ctx.factor(&expanded);
    Ok(build_cas_result(&ctx, &factored))
}

/// Symbolically differentiate `expr` with respect to `var`.
pub fn diff(expr: &str, var: &str) -> Result<CasResult, CasError> {
    validate_var_name(var)?;
    let ctx = Context::new();
    let parsed = parse_symcas(&ctx, expr)?;
    let x = ctx.sym(var);
    let d = ctx.simplify(&ctx.diff(&parsed, &x));
    Ok(build_cas_result(&ctx, &d))
}

/// Compute the Taylor polynomial of `expr` around `var = point` up to `(var - point)^order`.
pub fn taylor(expr: &str, var: &str, point: i64, order: u32) -> Result<CasResult, CasError> {
    validate_var_name(var)?;
    if order > MAX_TAYLOR_ORDER {
        return Err(CasError::OrderTooHigh(order));
    }
    let ctx = Context::new();
    let parsed = parse_symcas(&ctx, expr)?;
    let x = ctx.sym(var);
    let t = ctx.simplify(&ctx.taylor(&parsed, &x, point, order));
    Ok(build_cas_result(&ctx, &t))
}

/// Render an expression as canonical LaTeX via `symcas`.
pub fn to_latex(expr: &str) -> Result<String, CasError> {
    let ctx = Context::new();
    let parsed = parse_symcas(&ctx, expr)?;
    Ok(symcas::latex(&ctx, &parsed))
}

// ---------------------------------------------------------------------------
// Principal-branch complex constant evaluator (for sqrt(-1) / negative radicands)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
struct C64 {
    re: f64,
    im: f64,
}

impl C64 {
    const fn real(re: f64) -> Self {
        Self { re, im: 0.0 }
    }

    fn is_finite(self) -> bool {
        self.re.is_finite() && self.im.is_finite()
    }

    fn abs(self) -> f64 {
        self.re.hypot(self.im)
    }

    fn add(self, o: Self) -> Self {
        Self {
            re: self.re + o.re,
            im: self.im + o.im,
        }
    }

    fn sub(self, o: Self) -> Self {
        Self {
            re: self.re - o.re,
            im: self.im - o.im,
        }
    }

    fn mul(self, o: Self) -> Self {
        Self {
            re: self.re * o.re - self.im * o.im,
            im: self.re * o.im + self.im * o.re,
        }
    }

    fn div(self, o: Self) -> Option<Self> {
        let denom = o.re * o.re + o.im * o.im;
        if denom == 0.0 || !denom.is_finite() {
            return None;
        }
        Some(Self {
            re: (self.re * o.re + self.im * o.im) / denom,
            im: (self.im * o.re - self.re * o.im) / denom,
        })
    }

    /// Principal branch square root: for negative real `-r`, returns `+i * sqrt(r)`.
    fn sqrt(self) -> Self {
        if self.im == 0.0 {
            if self.re >= 0.0 {
                Self {
                    re: self.re.sqrt(),
                    im: 0.0,
                }
            } else {
                Self {
                    re: 0.0,
                    im: (-self.re).sqrt(),
                }
            }
        } else {
            let r = self.abs();
            let re = ((r + self.re) * 0.5).max(0.0).sqrt();
            let im_mag = ((r - self.re) * 0.5).max(0.0).sqrt();
            let im = if self.im >= 0.0 { im_mag } else { -im_mag };
            Self { re, im }
        }
    }

    fn pow(self, exp: Self) -> Option<Self> {
        if exp.im.abs() < 1e-12 && (exp.re - exp.re.round()).abs() < 1e-12 {
            let n = exp.re.round() as i64;
            if n.abs() <= 64 {
                let mut base = self;
                let mut acc = Self::real(1.0);
                let mut k = n.unsigned_abs();
                while k > 0 {
                    if k & 1 == 1 {
                        acc = acc.mul(base);
                    }
                    base = base.mul(base);
                    k >>= 1;
                }
                return if n >= 0 {
                    Some(acc)
                } else {
                    Self::real(1.0).div(acc)
                };
            }
        }
        if self.abs() == 0.0 {
            return if exp.re > 0.0 {
                Some(Self::real(0.0))
            } else {
                None
            };
        }
        // Principal log: ln(z) = ln|z| + i*arg(z)
        let ln_r = self.abs().ln();
        let arg = self.im.atan2(self.re);
        let w = Self { re: ln_r, im: arg }.mul(exp);
        let mag = w.re.exp();
        let res = Self {
            re: mag * w.im.cos(),
            im: mag * w.im.sin(),
        };
        res.is_finite().then_some(res)
    }

    fn format(self) -> String {
        if self.im.abs() < 1e-10 {
            format!("{:.6}", self.re)
                .trim_end_matches('0')
                .trim_end_matches('.')
                .to_string()
        } else if self.re.abs() < 1e-10 {
            format!("{:.6}i", self.im)
        } else {
            format!("{:.6} + {:.6}i", self.re, self.im)
        }
    }
}

/// Tiny recursive-descent constant complex evaluator (handles `+ - * / ^ () sqrt abs sin cos exp ln pi i`).
fn eval_constant_complex(raw: &str) -> Option<C64> {
    guard_expr_syntax(raw).ok()?;
    let norm = normalize_math_expr(raw, false);
    let chars: Vec<char> = norm.chars().collect();
    let mut p = ComplexParser { chars, pos: 0 };
    let val = p.parse_expr()?;
    p.skip_ws();
    if p.pos != p.chars.len() || !val.is_finite() {
        return None;
    }
    Some(val)
}

struct ComplexParser {
    chars: Vec<char>,
    pos: usize,
}

impl ComplexParser {
    fn skip_ws(&mut self) {
        while self.pos < self.chars.len() && self.chars[self.pos].is_whitespace() {
            self.pos += 1;
        }
    }

    fn peek(&mut self) -> Option<char> {
        self.skip_ws();
        self.chars.get(self.pos).copied()
    }

    fn parse_expr(&mut self) -> Option<C64> {
        let mut lhs = self.parse_term()?;
        loop {
            match self.peek() {
                Some('+') => {
                    self.pos += 1;
                    lhs = lhs.add(self.parse_term()?);
                }
                Some('-') => {
                    self.pos += 1;
                    lhs = lhs.sub(self.parse_term()?);
                }
                _ => break,
            }
        }
        Some(lhs)
    }

    fn parse_term(&mut self) -> Option<C64> {
        let mut lhs = self.parse_unary()?;
        loop {
            match self.peek() {
                Some('*') => {
                    self.pos += 1;
                    lhs = lhs.mul(self.parse_unary()?);
                }
                Some('/') => {
                    self.pos += 1;
                    lhs = lhs.div(self.parse_unary()?)?;
                }
                _ => break,
            }
        }
        Some(lhs)
    }

    fn parse_unary(&mut self) -> Option<C64> {
        match self.peek() {
            Some('+') => {
                self.pos += 1;
                self.parse_unary()
            }
            Some('-') => {
                self.pos += 1;
                let v = self.parse_unary()?;
                Some(C64 {
                    re: -v.re,
                    im: -v.im,
                })
            }
            _ => self.parse_power(),
        }
    }

    fn parse_power(&mut self) -> Option<C64> {
        let base = self.parse_atom()?;
        if self.peek() == Some('^') {
            self.pos += 1;
            let exp = self.parse_unary()?;
            base.pow(exp)
        } else {
            Some(base)
        }
    }

    fn parse_atom(&mut self) -> Option<C64> {
        match self.peek()? {
            '(' => {
                self.pos += 1;
                let v = self.parse_expr()?;
                if self.peek() != Some(')') {
                    return None;
                }
                self.pos += 1;
                Some(v)
            }
            c if c.is_ascii_digit() || c == '.' => {
                let start = self.pos;
                while self.pos < self.chars.len()
                    && (self.chars[self.pos].is_ascii_digit() || self.chars[self.pos] == '.')
                {
                    self.pos += 1;
                }
                let s: String = self.chars[start..self.pos].iter().collect();
                Some(C64::real(s.parse::<f64>().ok()?))
            }
            c if c.is_ascii_alphabetic() || c == '_' => {
                let start = self.pos;
                while self.pos < self.chars.len()
                    && (self.chars[self.pos].is_ascii_alphanumeric() || self.chars[self.pos] == '_')
                {
                    self.pos += 1;
                }
                let ident: String = self.chars[start..self.pos].iter().collect();
                if self.peek() == Some('(') {
                    self.pos += 1;
                    let arg = self.parse_expr()?;
                    if self.peek() != Some(')') {
                        return None;
                    }
                    self.pos += 1;
                    match ident.as_str() {
                        "sqrt" => Some(arg.sqrt()),
                        "abs" => Some(C64::real(arg.abs())),
                        "sin" if arg.im.abs() < 1e-12 => Some(C64::real(arg.re.sin())),
                        "cos" if arg.im.abs() < 1e-12 => Some(C64::real(arg.re.cos())),
                        "tan" if arg.im.abs() < 1e-12 => Some(C64::real(arg.re.tan())),
                        "exp" => {
                            let m = arg.re.exp();
                            Some(C64 {
                                re: m * arg.im.cos(),
                                im: m * arg.im.sin(),
                            })
                        }
                        "log" | "ln" if arg.im.abs() < 1e-12 && arg.re > 0.0 => {
                            Some(C64::real(arg.re.ln()))
                        }
                        _ => None,
                    }
                } else {
                    match ident.as_str() {
                        "pi" | "PI" => Some(C64::real(std::f64::consts::PI)),
                        "tau" | "TAU" => Some(C64::real(std::f64::consts::TAU)),
                        "E" => Some(C64::real(std::f64::consts::E)),
                        "i" => Some(C64 { re: 0.0, im: 1.0 }),
                        _ => None,
                    }
                }
            }
            _ => None,
        }
    }
}

// ---------------------------------------------------------------------------
// Equivalence Verification
// ---------------------------------------------------------------------------

/// Safe non-special domain sample pool covering negative, fractional, and positive values.
const SAMPLE_VALUES: &[f64] = &[
    0.37, 1.13, 2.41, -0.73, -1.89, 0.53, 3.19, -2.67, 1.71, -0.29, 4.23, -3.41,
];

/// Verify whether two expressions `lhs` and `rhs` are mathematically equivalent.
///
/// Uses exact symbolic polynomial/rational cancellation via `symcas 0.1.1` first,
/// then falls back to multi-point numeric spot-checking via `exmex 0.22.0` across
/// safe domain points (and principal-branch complex evaluation for constant `sqrt(-1)` expressions).
pub fn verify_equivalence(lhs: &str, rhs: &str) -> TruthVerdict {
    if let Err(e) = guard_expr_syntax(lhs) {
        return TruthVerdict::Refuted {
            line: 0,
            reason: format!("invalid LHS expression: {e}"),
            expected: "valid mathematical expression".into(),
            got: lhs.into(),
            fix_hint: "Check parentheses and syntax on the left-hand side.".into(),
        };
    }
    if let Err(e) = guard_expr_syntax(rhs) {
        return TruthVerdict::Refuted {
            line: 0,
            reason: format!("invalid RHS expression: {e}"),
            expected: "valid mathematical expression".into(),
            got: rhs.into(),
            fix_hint: "Check parentheses and syntax on the right-hand side.".into(),
        };
    }

    // 1. Constant complex check (handles sqrt((-1)*(-1)) vs sqrt(-1)*sqrt(-1) accurately!)
    if let (Some(lc), Some(rc)) = (eval_constant_complex(lhs), eval_constant_complex(rhs)) {
        let diff = lc.sub(rc).abs();
        let scale = 1.0 + lc.abs() + rc.abs();
        if diff <= 1e-8 * scale {
            let latex = to_latex(lhs).ok().zip(to_latex(rhs).ok()).map(|(a, b)| format!("{a} = {b}"));
            return TruthVerdict::Verified {
                computed: Value::Bool(true),
                latex,
                summary: format!("Exact constant equivalence verified ({} = {})", lc.format(), rc.format()),
            };
        } else {
            let hint = if lhs.contains("sqrt") || rhs.contains("sqrt") {
                "Recall sqrt(a*b) = sqrt(a)*sqrt(b) fails when both a < 0 and b < 0, and sqrt(u^2) = |u|, not u."
            } else {
                "Recompute both sides carefully; their numeric values disagree."
            };
            return TruthVerdict::Refuted {
                line: 0,
                reason: format!("expressions evaluate to different constants: {} != {}", lc.format(), rc.format()),
                expected: lc.format(),
                got: rc.format(),
                fix_hint: hint.into(),
            };
        }
    }

    // 2. Exact symbolic difference via symcas
    let ctx = Context::new();
    let has_sqrt = lhs.contains("sqrt") || rhs.contains("sqrt") || lhs.contains('√') || rhs.contains('√');
    let sym_equiv = if let (Ok(le), Ok(re)) = (parse_symcas(&ctx, lhs), parse_symcas(&ctx, rhs)) {
        let diff_raw = le.clone() - re.clone();
        let d1 = ctx.simplify(&diff_raw);
        let d2 = if symcas::plain(&ctx, &d1) == "0" {
            d1
        } else {
            let norm_l = normalize_math_expr(lhs, false);
            let norm_r = normalize_math_expr(rhs, false);
            if guard_exponents(&norm_l).is_ok() && guard_exponents(&norm_r).is_ok() {
                ctx.simplify(&ctx.cancel(&ctx.expand(&diff_raw)))
            } else {
                ctx.simplify(&ctx.cancel(&diff_raw))
            }
        };
        if symcas::plain(&ctx, &d2) == "0" {
            Some((symcas::latex(&ctx, &le), symcas::latex(&ctx, &re)))
        } else {
            None
        }
    } else {
        None
    };

    if let Some((l_tex, r_tex)) = sym_equiv {
        // Extra safety when sqrt appears: ensure negative domain points agree (guards against sqrt(x^2) = x)
        if !has_sqrt || numeric_spot_check_equiv(lhs, rhs).is_verified() {
            return TruthVerdict::Verified {
                computed: Value::Bool(true),
                latex: Some(format!("{l_tex} = {r_tex}")),
                summary: format!("Symbolic equivalence verified via CAS: {lhs} = {rhs}"),
            };
        }
    }

    // 3. Multi-point numeric spot-check via exmex (handles sin(2x) = 2sin(x)cos(x), exp(a+b) = exp(a)*exp(b), etc.)
    numeric_spot_check_equiv(lhs, rhs)
}

fn numeric_spot_check_equiv(lhs: &str, rhs: &str) -> TruthVerdict {
    let Ok(l_expr) = NumericExpr::parse(lhs) else {
        return TruthVerdict::Unverified {
            reason: format!("could not parse `{lhs}` for numeric spot-check"),
        };
    };
    let Ok(r_expr) = NumericExpr::parse(rhs) else {
        return TruthVerdict::Unverified {
            reason: format!("could not parse `{rhs}` for numeric spot-check"),
        };
    };

    let mut all_vars: BTreeSet<String> = BTreeSet::new();
    for v in l_expr.var_names() {
        all_vars.insert(v.clone());
    }
    for v in r_expr.var_names() {
        all_vars.insert(v.clone());
    }
    let vars: Vec<String> = all_vars.into_iter().collect();

    if vars.is_empty() {
        return match (l_expr.eval_slice(&[]), r_expr.eval_slice(&[])) {
            (Ok(lv), Ok(rv)) => {
                let tol = 1e-7 * (1.0 + lv.abs() + rv.abs());
                if (lv - rv).abs() <= tol {
                    TruthVerdict::Verified {
                        computed: Value::Bool(true),
                        latex: None,
                        summary: format!("Numeric equivalence verified ({lv:.6} = {rv:.6})"),
                    }
                } else {
                    TruthVerdict::Refuted {
                        line: 0,
                        reason: format!("constant expressions disagree: {lv} != {rv}"),
                        expected: format!("{lv}"),
                        got: format!("{rv}"),
                        fix_hint: "Check arithmetic signs and operations on both sides.".into(),
                    }
                }
            }
            _ => TruthVerdict::Unverified {
                reason: "expressions undefined over real numbers".into(),
            },
        };
    }

    // Generate deterministic multi-variable sample points covering positive & negative orthants.
    let num_trials = 24usize;
    let mut valid_matches = 0usize;
    let mut bindings: Vec<(&str, f64)> = Vec::with_capacity(vars.len());

    for trial in 0..num_trials {
        bindings.clear();
        for (vi, vname) in vars.iter().enumerate() {
            // Stride with coprime offsets so variables get distinct values across orthants
            let idx = (trial.wrapping_mul(5) + vi.wrapping_mul(3) + (trial / 2)) % SAMPLE_VALUES.len();
            let val = SAMPLE_VALUES[idx] + 0.013 * (vi as f64) * if trial % 2 == 0 { 1.0 } else { -1.0 };
            bindings.push((vname.as_str(), val));
        }

        let lv = l_expr.eval_named(&bindings);
        let rv = r_expr.eval_named(&bindings);
        match (lv, rv) {
            (Ok(a), Ok(b)) => {
                let tol = 1e-6 * (1.0 + a.abs() + b.abs());
                if (a - b).abs() > tol {
                    let pt_desc = bindings
                        .iter()
                        .map(|(k, v)| format!("{k}={v:.3}"))
                        .collect::<Vec<_>>()
                        .join(", ");
                    let hint = if lhs.contains("sqrt") || rhs.contains("sqrt") {
                        format!("Counterexample at ({pt_desc}): check domain signs — remember sqrt(u^2) = |u|, not u.")
                    } else {
                        format!("Expressions disagree at ({pt_desc}); check signs, distribution, or missing terms.")
                    };
                    return TruthVerdict::Refuted {
                        line: 0,
                        reason: format!("expressions are not equivalent at ({pt_desc}): LHS={a:.6}, RHS={b:.6}"),
                        expected: format!("{a:.6}"),
                        got: format!("{b:.6}"),
                        fix_hint: hint,
                    };
                }
                valid_matches += 1;
            }
            (Ok(_), Err(_)) | (Err(_), Ok(_)) => {
                // One side is defined while the other is undefined at this point — keep checking
                // (domain mismatch like x/x vs 1 only fails at measure-0 poles, whereas sqrt(x) vs sqrt(-x) has no shared domain).
            }
            (Err(_), Err(_)) => {}
        }
    }

    if valid_matches >= 5 {
        let latex = to_latex(lhs).ok().zip(to_latex(rhs).ok()).map(|(a, b)| format!("{a} = {b}"));
        TruthVerdict::Verified {
            computed: Value::Bool(true),
            latex,
            summary: format!("Equivalence verified across {valid_matches} domain sample points"),
        }
    } else {
        TruthVerdict::Unverified {
            reason: format!(
                "insufficient shared real domain points ({valid_matches} valid) to verify equivalence"
            ),
        }
    }
}

// ---------------------------------------------------------------------------
// Derivation Step & Math Lie Verification
// ---------------------------------------------------------------------------

/// Split an equation `"lhs = rhs"` into `(lhs, rhs)` cleanly.
pub(crate) fn split_equation(s: &str) -> Option<(&str, &str)> {
    // Reject `==` or `!=` or `<=` or `>=` from accidental splitting
    let trimmed = s.trim();
    if trimmed.contains("!=") || trimmed.contains("<=") || trimmed.contains(">=") {
        return None;
    }
    let normalized = trimmed.replace("==", "=");
    if normalized.matches('=').count() != 1 {
        return None;
    }
    let pos = trimmed.find('=')?;
    let lhs = trimmed[..pos].trim();
    let rhs = trimmed[pos + 1..].trim_start_matches('=').trim();
    if lhs.is_empty() || rhs.is_empty() {
        return None;
    }
    Some((lhs, rhs))
}

/// Verify a single derivation step `prev_eq => next_eq`.
///
/// Catches:
/// - Illegal division by a variable expression that can vanish (division by zero)
/// - Sign-flip errors
/// - Bogus factoring
/// - Dropped terms / distribution errors
/// - Invalid square-root steps (`sqrt(u^2) = u` dropping `|u|`, `sqrt(a*b) = sqrt(a)*sqrt(b)` for negative factors, `x^2 = 9 => x = 3` dropping `-3`)
pub fn verify_derivation_step(prev_eq: &str, next_eq: &str) -> TruthVerdict {
    verify_derivation_step_with_assumptions(prev_eq, next_eq, &[])
}

fn verify_derivation_step_with_assumptions(
    prev_eq: &str,
    next_eq: &str,
    assumptions: &[(String, String)],
) -> TruthVerdict {
    let prev_split = split_equation(prev_eq);
    let next_split = split_equation(next_eq);

    // If neither is an equation (expression-chain mode), verify direct equivalence.
    if prev_split.is_none() && next_split.is_none() {
        return verify_equivalence(prev_eq, next_eq);
    }

    let (Some((l1, r1)), Some((l2, r2))) = (prev_split, next_split) else {
        return TruthVerdict::Refuted {
            line: 0,
            reason: "cannot verify derivation between an equation and a non-equation".into(),
            expected: "equation of the form LHS = RHS".into(),
            got: next_eq.into(),
            fix_hint: "Write both derivation steps as complete equations `LHS = RHS`.".into(),
        };
    };

    // Guard syntax of all four sides
    for side in [l1, r1, l2, r2] {
        if let Err(e) = guard_expr_syntax(side) {
            return TruthVerdict::Refuted {
                line: 0,
                reason: format!("invalid expression `{side}`: {e}"),
                expected: "valid mathematical expression".into(),
                got: side.into(),
                fix_hint: "Fix syntax or unbalanced parentheses in the equation.".into(),
            };
        }
    }

    // 1. Constant equation case (both equations evaluate to complex/real constants with zero free variables)
    if let (Some(c_l1), Some(c_r1), Some(c_l2), Some(c_r2)) = (
        eval_constant_complex(l1),
        eval_constant_complex(r1),
        eval_constant_complex(l2),
        eval_constant_complex(r2),
    ) {
        let p = c_l1.sub(c_r1);
        let q = c_l2.sub(c_r2);
        let tol1 = 1e-8 * (1.0 + c_l1.abs() + c_r1.abs());
        let tol2 = 1e-8 * (1.0 + c_l2.abs() + c_r2.abs());
        let prev_holds = p.abs() <= tol1;
        let next_holds = q.abs() <= tol2;

        if prev_holds && next_holds {
            return TruthVerdict::Verified {
                computed: Value::Bool(true),
                latex: None,
                summary: format!("Valid numeric step: `{prev_eq}` => `{next_eq}`"),
            };
        }
        if prev_holds && !next_holds {
            let hint = if prev_eq.contains("sqrt")
                || next_eq.contains("sqrt")
                || prev_eq.contains('√')
                || next_eq.contains('√')
                || prev_eq.contains('|')
            {
                "Remember sqrt(u^2) = |u| (not u when u < 0), and sqrt(a*b) = sqrt(a)*sqrt(b) fails when a < 0 and b < 0."
            } else {
                "Previous equation holds, but this step produces unequal sides."
            };
            return TruthVerdict::Refuted {
                line: 0,
                reason: format!(
                    "step breaks equality: `{prev_eq}` is true, but `{next_eq}` evaluates to {} != {}",
                    c_l2.format(),
                    c_r2.format()
                ),
                expected: format!("{} = {}", c_l2.format(), c_l2.format()),
                got: format!("{} = {}", c_l2.format(), c_r2.format()),
                fix_hint: hint.into(),
            };
        }
        if !prev_holds && next_holds {
            // Next equation is itself a true identity (e.g., step right after a lie in a chained proof)
            return TruthVerdict::Verified {
                computed: Value::Bool(true),
                latex: None,
                summary: format!("Step `{next_eq}` is a valid identity ({} = {})", c_l2.format(), c_r2.format()),
            };
        }
        // Both prev_eq and next_eq are false (e.g., adding 9/2 to both sides of `4 - 9/2 = 5 - 9/2` => `4 = 5`):
        // Check if next_eq follows from prev_eq by adding the same constant or multiplying by the same nonzero constant!
        let dl = c_l2.sub(c_l1);
        let dr = c_r2.sub(c_r1);
        let same_shift = dl.sub(dr).abs() <= 1e-8 * (1.0 + dl.abs() + dr.abs());
        let same_scale = match (c_l2.div(c_l1), c_r2.div(c_r1)) {
            (Some(sl), Some(sr)) => sl.abs() > 1e-12 && sl.sub(sr).abs() <= 1e-8 * (1.0 + sl.abs() + sr.abs()),
            _ => false,
        };
        if same_shift || same_scale {
            return TruthVerdict::Verified {
                computed: Value::Bool(true),
                latex: None,
                summary: format!("Valid algebraic transformation applied to both sides: `{prev_eq}` => `{next_eq}`"),
            };
        }
        return TruthVerdict::Refuted {
            line: 0,
            reason: format!(
                "invalid transformation from `{prev_eq}` to `{next_eq}` (sides shifted/scaled inconsistently)"
            ),
            expected: "consistent operation applied to both sides".into(),
            got: next_eq.into(),
            fix_hint: "Apply the exact same arithmetic operation to both sides of the equation.".into(),
        };
    }

    // 2. Symbolic equation case
    let ctx = Context::new();
    let sym_parsed = (
        parse_symcas(&ctx, l1),
        parse_symcas(&ctx, r1),
        parse_symcas(&ctx, l2),
        parse_symcas(&ctx, r2),
    );

    let has_sqrt = prev_eq.contains("sqrt")
        || next_eq.contains("sqrt")
        || prev_eq.contains('√')
        || next_eq.contains('√');

    if let (Ok(el1), Ok(er1), Ok(el2), Ok(er2)) = sym_parsed {
        let p_raw = el1.clone() - er1.clone();
        let q_raw = el2.clone() - er2.clone();
        let p_exp = safe_expand_simplify(&ctx, &p_raw, prev_eq);
        let q_exp = safe_expand_simplify(&ctx, &q_raw, next_eq);

        let p_str = symcas::plain(&ctx, &p_exp);
        let q_str = symcas::plain(&ctx, &q_exp);

        // 2a. Identical difference (or negated): exact equivalence (adding/subtracting same expr, factoring, expanding)
        if !has_sqrt && (q_str == "0" || p_str == q_str || symcas::plain(&ctx, &ctx.simplify(&(p_exp.clone() + q_exp.clone()))) == "0") {
            return TruthVerdict::Verified {
                computed: Value::Bool(true),
                latex: None,
                summary: format!("Valid algebraic step: `{prev_eq}` => `{next_eq}`"),
            };
        }

        // 2b. Check if Q is a polynomial multiple of P: Q / P has no denominator with variables
        // (e.g., multiplying both sides by a constant or by `a` in `a = b => a^2 = a*b`, or squaring both sides)
        if !has_sqrt && p_str != "0" && q_str != "0" {
            let ratio_qp = ctx.simplify(&ctx.cancel(&(q_exp.clone() / p_exp.clone())));
            if !expr_has_variable_denominator(&ctx, &ratio_qp) {
                return TruthVerdict::Verified {
                    computed: Value::Bool(true),
                    latex: None,
                    summary: format!(
                        "Valid derivation step (Q = ({}) * P): `{prev_eq}` => `{next_eq}`",
                        symcas::plain(&ctx, &ratio_qp)
                    ),
                };
            }

            // 2c. Check for ILLEGAL DIVISION BY ZERO: P = D(vars) * Q where D contains a variable!
            let ratio_pq = ctx.simplify(&ctx.cancel(&(p_exp.clone() / q_exp.clone())));
            if !expr_has_variable_denominator(&ctx, &ratio_pq) && expr_contains_any_var(&ctx, &ratio_pq) {
                let divisor = symcas::plain(&ctx, &ratio_pq);
                return TruthVerdict::Refuted {
                    line: 0,
                    reason: format!(
                        "illegal division by `{divisor}`, which can equal zero (division by zero loses solutions / allows 1=2)"
                    ),
                    expected: format!("keep factor `({divisor})` or handle case `{divisor} = 0` separately"),
                    got: next_eq.into(),
                    fix_hint: format!(
                        "Do not divide both sides by `{divisor}` without proving `{divisor} != 0`; instead factor `{divisor} * ({q_str}) = 0`."
                    ),
                };
            }
        }

        // 2d. Check assumption-assisted substitution (e.g. `a = b` turning `a + b = b` into `2*b = b`).
        // Notice: `P - Q` (or `P + Q`) vanishes identically under the assumption `var -> rhs`!
        if !assumptions.is_empty() {
            let mut subst_pairs: Vec<(&str, symcas::Expr)> = Vec::new();
            for (var, rhs_s) in assumptions {
                if let Ok(rhs_e) = parse_symcas(&ctx, rhs_s) {
                    subst_pairs.push((var.as_str(), rhs_e));
                }
            }
            if !subst_pairs.is_empty() {
                let diff_pq = ctx.simplify(&ctx.expand(&ctx.subst(&(p_exp.clone() - q_exp.clone()), &subst_pairs)));
                let sum_pq = ctx.simplify(&ctx.expand(&ctx.subst(&(p_exp.clone() + q_exp.clone()), &subst_pairs)));
                if symcas::plain(&ctx, &diff_pq) == "0" || symcas::plain(&ctx, &sum_pq) == "0" {
                    return TruthVerdict::Verified {
                        computed: Value::Bool(true),
                        latex: None,
                        summary: format!(
                            "Valid substitution step using prior premise: `{prev_eq}` => `{next_eq}`"
                        ),
                    };
                }
            }
        }
    }

    // 3. Numeric root-preservation verification (catches sign flips, dropped terms, bogus factoring, sqrt ± loss)
    verify_step_numerically(prev_eq, next_eq, l1, r1, l2, r2)
}

fn safe_expand_simplify(ctx: &Context, expr: &symcas::Expr, src: &str) -> symcas::Expr {
    let norm = normalize_math_expr(src, false);
    if guard_exponents(&norm).is_ok() {
        ctx.simplify(&ctx.expand(expr))
    } else {
        ctx.simplify(expr)
    }
}

/// Returns `true` if `expr` contains a negative exponent on a variable-containing base (i.e. variable denominator).
fn expr_has_variable_denominator(ctx: &Context, expr: &symcas::Expr) -> bool {
    let s = symcas::plain(ctx, expr);
    // In symcas plain output, division by an expression containing a variable shows as `/` followed by an ident or `(` with an ident, or `^-`
    if let Some(idx) = s.find('/') {
        let after = &s[idx + 1..];
        if after.chars().any(|c| c.is_ascii_alphabetic()) {
            return true;
        }
    }
    s.contains("^-")
}

/// Returns `true` if the canonical expression contains at least one variable symbol.
fn expr_contains_any_var(ctx: &Context, expr: &symcas::Expr) -> bool {
    let s = symcas::plain(ctx, expr);
    s.chars().any(|c| c.is_ascii_alphabetic())
}

fn verify_step_numerically(
    prev_eq: &str,
    next_eq: &str,
    l1: &str,
    r1: &str,
    l2: &str,
    r2: &str,
) -> TruthVerdict {
    let p_str = format!("({l1}) - ({r1})");
    let q_str = format!("({l2}) - ({r2})");
    let (Ok(p_expr), Ok(q_expr), Ok(l2_expr), Ok(r2_expr)) = (
        NumericExpr::parse(&p_str),
        NumericExpr::parse(&q_str),
        NumericExpr::parse(l2),
        NumericExpr::parse(r2),
    ) else {
        return TruthVerdict::Unverified {
            reason: format!("could not parse `{prev_eq}` => `{next_eq}` numerically"),
        };
    };

    let mut var_set: BTreeSet<String> = BTreeSet::new();
    for v in p_expr.var_names() {
        var_set.insert(v.clone());
    }
    for v in q_expr.var_names() {
        var_set.insert(v.clone());
    }
    let vars: Vec<String> = var_set.into_iter().collect();

    if vars.is_empty() {
        return TruthVerdict::Unverified {
            reason: "constant step undefined over reals".into(),
        };
    }

    if vars.len() == 1 {
        let var = &vars[0];
        // Check if prev_eq is an identity (P == 0 everywhere): then Q must also be 0 everywhere!
        let mut p_all_zero = true;
        let mut p_finite = 0usize;
        for &x in SAMPLE_VALUES {
            if let Ok(pv) = p_expr.eval_named(&[(var.as_str(), x)]) {
                p_finite += 1;
                if pv.abs() > 1e-6 {
                    p_all_zero = false;
                }
            }
        }
        if p_finite >= 5 && p_all_zero {
            for &x in SAMPLE_VALUES {
                if let (Ok(qv), Ok(lv), Ok(rv)) = (
                    q_expr.eval_named(&[(var.as_str(), x)]),
                    l2_expr.eval_named(&[(var.as_str(), x)]),
                    r2_expr.eval_named(&[(var.as_str(), x)]),
                ) {
                    let tol = 1e-5 * (1.0 + lv.abs() + rv.abs());
                    if qv.abs() > tol {
                        return TruthVerdict::Refuted {
                            line: 0,
                            reason: format!(
                                "step fails at {var}={x:.3}: `{prev_eq}` holds, but `{next_eq}` gives {lv:.4} != {rv:.4}"
                            ),
                            expected: format!("{lv:.4}"),
                            got: format!("{rv:.4}"),
                            fix_hint: "Check algebraic signs, square-root absolute values (`sqrt(u^2) = |u|`), and dropped terms.".into(),
                        };
                    }
                }
            }
            return TruthVerdict::Verified {
                computed: Value::Bool(true),
                latex: None,
                summary: format!("Step verified across domain samples: `{prev_eq}` => `{next_eq}`"),
            };
        }

        // Find real roots of P(x) = 0 across [-25, 25], widening to [-100, 100] if empty
        let mut roots = numeric::find_roots(&p_str, var, -25.0, 25.0, 400).unwrap_or_default();
        if roots.is_empty() {
            roots = numeric::find_roots(&p_str, var, -100.0, 100.0, 600).unwrap_or_default();
        }
        if roots.is_empty() {
            return TruthVerdict::Unverified {
                reason: format!("no real solutions found for `{prev_eq}` in [-100, 100]"),
            };
        }

        for r in &roots {
            match (
                q_expr.eval_named(&[(var.as_str(), *r)]),
                l2_expr.eval_named(&[(var.as_str(), *r)]),
                r2_expr.eval_named(&[(var.as_str(), *r)]),
            ) {
                (Ok(qv), Ok(lv), Ok(rv)) => {
                    let tol = 1e-4 * (1.0 + lv.abs() + rv.abs());
                    if qv.abs() > tol {
                        let hint = if prev_eq.contains("^2") || prev_eq.contains("sqrt") || next_eq.contains("sqrt") {
                            format!("Solution {var}={r:.4} was lost — check ± signs when taking square roots or check factoring.")
                        } else {
                            format!("Solution {var}={r:.4} satisfies `{prev_eq}` but fails `{next_eq}` — check sign flips, distribution, or dropped terms.")
                        };
                        return TruthVerdict::Refuted {
                            line: 0,
                            reason: format!(
                                "derivation loses valid solution {var}={r:.4}: `{prev_eq}` holds, but `{next_eq}` evaluates to {lv:.4} != {rv:.4}"
                            ),
                            expected: format!("{var}={r:.4} satisfies next equation"),
                            got: format!("{lv:.4} != {rv:.4}"),
                            fix_hint: hint,
                        };
                    }
                }
                _ => {
                    return TruthVerdict::Refuted {
                        line: 0,
                        reason: format!("next equation is undefined at valid solution {var}={r:.4}"),
                        expected: "defined and satisfied".into(),
                        got: "undefined".into(),
                        fix_hint: "Avoid introducing a division by zero or invalid domain restriction.".into(),
                    };
                }
            }
        }

        return TruthVerdict::Verified {
            computed: Value::Bool(true),
            latex: None,
            summary: format!(
                "Verified: all {} real solution(s) of `{prev_eq}` satisfy `{next_eq}`",
                roots.len()
            ),
        };
    }

    // Multi-variable numeric check: slice by fixing all but one variable and testing roots of P = 0
    let target = &vars[vars.len() - 1];
    let mut checked_roots = 0usize;
    for slice_idx in 0..6 {
        let mut fixed_subst = p_str.clone();
        let mut fixed_bindings: Vec<(&str, f64)> = Vec::new();
        for (vi, vname) in vars[..vars.len() - 1].iter().enumerate() {
            let val = SAMPLE_VALUES[(slice_idx * 3 + vi * 2) % SAMPLE_VALUES.len()];
            fixed_bindings.push((vname.as_str(), val));
            fixed_subst = substitute_ident(&fixed_subst, vname, &format!("({val})"));
        }
        let Ok(roots) = numeric::find_roots(&fixed_subst, target, -15.0, 15.0, 200) else {
            continue;
        };
        for r in roots {
            let mut full = fixed_bindings.clone();
            full.push((target.as_str(), r));
            if let (Ok(qv), Ok(lv), Ok(rv)) = (
                q_expr.eval_named(&full),
                l2_expr.eval_named(&full),
                r2_expr.eval_named(&full),
            ) {
                let tol = 1e-4 * (1.0 + lv.abs() + rv.abs());
                if qv.abs() > tol {
                    let pt = full
                        .iter()
                        .map(|(k, v)| format!("{k}={v:.3}"))
                        .collect::<Vec<_>>()
                        .join(", ");
                    return TruthVerdict::Refuted {
                        line: 0,
                        reason: format!(
                            "derivation fails at solution ({pt}) of `{prev_eq}`: `{next_eq}` gives {lv:.4} != {rv:.4}"
                        ),
                        expected: format!("{lv:.4} = {lv:.4}"),
                        got: format!("{lv:.4} != {rv:.4}"),
                        fix_hint: "Check for illegal division by a variable expression, sign flips, or dropped terms.".into(),
                    };
                }
                checked_roots += 1;
            }
        }
    }

    if checked_roots >= 2 {
        TruthVerdict::Verified {
            computed: Value::Bool(true),
            latex: None,
            summary: format!("Verified across {checked_roots} multi-variable solution points"),
        }
    } else {
        TruthVerdict::Unverified {
            reason: format!("could not confirm `{prev_eq}` => `{next_eq}` symbolically or numerically"),
        }
    }
}

/// Replace standalone identifier occurrences `ident` with `replacement`.
fn substitute_ident(src: &str, ident: &str, replacement: &str) -> String {
    let chars: Vec<char> = src.chars().collect();
    let mut out = String::with_capacity(src.len() + 16);
    let mut i = 0;
    while i < chars.len() {
        if chars[i].is_alphabetic() || chars[i] == '_' {
            let start = i;
            i += 1;
            while i < chars.len() && (chars[i].is_alphanumeric() || chars[i] == '_') {
                i += 1;
            }
            let tok: String = chars[start..i].iter().collect();
            if tok == ident && chars.get(i) != Some(&'(') {
                out.push_str(replacement);
            } else {
                out.push_str(&tok);
            }
        } else {
            out.push(chars[i]);
            i += 1;
        }
    }
    out
}

/// Extract a simple premise assignment `var = expr` (where `var` is a single variable not occurring in `expr`).
fn extract_simple_premise(step: &str) -> Option<(String, String)> {
    let (lhs, rhs) = split_equation(step)?;
    let lhs_t = lhs.trim();
    if validate_var_name(lhs_t).is_ok() {
        // Ensure lhs_t does not appear as a free variable in rhs
        let rhs_vars = numeric::vars(rhs).unwrap_or_default();
        if !rhs_vars.iter().any(|v| v == lhs_t) {
            return Some((lhs_t.to_string(), rhs.trim().to_string()));
        }
    }
    None
}

/// Returns `true` if `s` contains two adjacent alphabetic words separated only by whitespace
/// (not a math function like `sin x`), indicating natural-language prose or source code.
fn has_adjacent_prose_words(s: &str) -> bool {
    const MATH_FUNCS: &[&str] = &[
        "sin", "cos", "tan", "sec", "csc", "cot", "asin", "acos", "atan",
        "sinh", "cosh", "tanh", "log", "ln", "exp", "sqrt", "abs", "lim",
    ];
    let bytes = s.as_bytes();
    let mut prev_word: Option<&str> = None;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if b.is_ascii_alphabetic() || b == b'_' {
            let start = i;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            let word = &s[start..i];
            if let Some(prev) = prev_word {
                if !MATH_FUNCS.contains(&prev.to_ascii_lowercase().as_str()) {
                    return true;
                }
            }
            prev_word = Some(word);
        } else {
            prev_word = None;
            i += 1;
        }
    }
    false
}

/// Returns `true` when `step` looks like a mathematical equation or algebraic expression
/// that the CAS can decide, as opposed to prose claims, history facts, or source code.
fn is_decidable_math_step(step: &str) -> bool {
    let trimmed = step.trim();
    if trimmed.is_empty() {
        return false;
    }
    if trimmed
        .chars()
        .any(|c| matches!(c, ':' | ';' | '?' | '!' | ',' | '"' | '\''))
    {
        return false;
    }
    if trimmed.chars().any(|c| {
        c.is_alphabetic()
            && !c.is_ascii_alphabetic()
            && !matches!(c, 'π' | 'τ' | 'θ' | 'φ' | 'α' | 'β' | 'γ' | 'Δ' | 'Ω')
    }) {
        return false;
    }
    if has_adjacent_prose_words(trimmed) {
        return false;
    }
    if let Some((lhs, rhs)) = split_equation(trimmed) {
        guard_expr_syntax(lhs).is_ok() && guard_expr_syntax(rhs).is_ok()
    } else {
        guard_expr_syntax(trimmed).is_ok()
            && trimmed
                .chars()
                .any(|c| matches!(c, '+' | '-' | '*' | '/' | '^' | '(' | ')' | '|' | '0'..='9' | '√'))
    }
}

const MATH_FUNCS_AND_CONSTS: &[&str] = &[
    "sin", "cos", "tan", "sec", "csc", "cot", "asin", "acos", "atan",
    "sinh", "cosh", "tanh", "log", "ln", "exp", "sqrt", "abs", "lim",
    "pi", "tau",
];

fn has_non_math_word(s: &str) -> bool {
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i].is_ascii_alphabetic() {
            let start = i;
            while i < bytes.len() && bytes[i].is_ascii_alphabetic() {
                i += 1;
            }
            let word = &s[start..i];
            if word.len() >= 2
                && !MATH_FUNCS_AND_CONSTS.contains(&word.to_ascii_lowercase().as_str())
            {
                return true;
            }
        } else {
            i += 1;
        }
    }
    false
}

/// Strips a trailing parenthetical prose annotation such as `"12 + 5 = 17 (add five)"` while
/// preserving mathematical parenthetical expressions such as `"(a - b)*(a + b) = b*(a - b)"` or
/// `"2*x = 2 (x + 1)"`.
fn strip_trailing_prose_note(s: &str) -> &str {
    let trimmed = s.trim();
    if !trimmed.ends_with(')') {
        return trimmed;
    }
    let bytes = trimmed.as_bytes();
    let mut depth = 0i32;
    let mut open_idx = None;
    for i in (0..bytes.len()).rev() {
        match bytes[i] {
            b')' => depth += 1,
            b'(' => {
                depth -= 1;
                if depth == 0 {
                    open_idx = Some(i);
                    break;
                }
            }
            _ => {}
        }
    }
    let Some(open) = open_idx else {
        return trimmed;
    };
    if open == 0 || !bytes[open - 1].is_ascii_whitespace() {
        return trimmed;
    }
    let prefix = trimmed[..open].trim_end();
    if prefix.is_empty() || !prefix.contains('=') {
        return trimmed;
    }
    if prefix
        .chars()
        .last()
        .is_some_and(|c| matches!(c, '+' | '-' | '*' | '/' | '^' | '=' | '('))
    {
        return trimmed;
    }
    let inner = trimmed[open + 1..trimmed.len() - 1].trim();
    if inner.is_empty() {
        return trimmed;
    }
    let looks_like_prose = has_adjacent_prose_words(inner)
        || (has_non_math_word(inner)
            && !inner
                .chars()
                .any(|c| matches!(c, '+' | '-' | '*' | '/' | '^' | '=')))
        || !is_decidable_math_step(inner);
    if looks_like_prose {
        prefix
    } else {
        trimmed
    }
}

/// True when the trailing note on a line can change what its equation claims: modular or base
/// arithmetic, an approximation (said, or a rounded constant within 1%), or words in a script
/// these English stems cannot read.
fn note_changes_meaning(step: &str) -> bool {
    let bare = step.replace('$', "");
    let claim = strip_trailing_prose_note(&bare);
    let note = bare.trim()[claim.len()..].to_lowercase();
    if note.is_empty() {
        return false;
    }
    const STEMS: [&str; 8] = ["mod", "approx", "aprox", "round", "binar", "base", "hex", "octal"];
    if note.contains(['≈', '~'])
        || note.chars().any(|c| c.is_alphabetic() && !c.is_ascii())
        || note
            .split(|c: char| !c.is_ascii_alphabetic())
            .any(|word| STEMS.iter().any(|stem| word.starts_with(stem)))
    {
        return true;
    }
    claim.contains('.')
        && split_equation(claim).is_some_and(|(lhs, rhs)| {
            match (eval_constant_complex(lhs), eval_constant_complex(rhs)) {
                (Some(l), Some(r)) => l.sub(r).abs() <= 0.01 * l.abs().max(r.abs()),
                _ => false,
            }
        })
}

fn normalize_latex_mul(raw: &str) -> Cow<'_, str> {
    if raw.contains("\\cdot") || raw.contains("\\times") {
        Cow::Owned(raw.replace("\\cdot", "*").replace("\\times", "*"))
    } else {
        Cow::Borrowed(raw)
    }
}

/// Extract the decidable math claim from a step line:
/// - If a single `$...$` (or `$$...$$`) span holds an equation, decide that span (so
///   `"$12 + 5 = 17$ (add five)"` is decided on `12 + 5 = 17`).
/// - If `$` marks appear but no single `$...$` span holds an equation (for example
///   `"$12 + 5$ = $17$"` or `"$12 + 5$ = $17$ (add five)"`), decide the line with `$` removed.
/// - Strip any trailing parenthetical prose note (for example `"12 + 5 = 17 (add five)"`).
fn extract_math_claim(step: &str) -> Cow<'_, str> {
    let trimmed = step.trim();
    if !trimmed.contains('$') {
        let stripped = strip_trailing_prose_note(trimmed);
        return normalize_latex_mul(stripped);
    }
    let bytes = trimmed.as_bytes();
    let mut spans: Vec<&str> = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'$' {
            let delim_len = if i + 1 < bytes.len() && bytes[i + 1] == b'$' {
                2
            } else {
                1
            };
            let start = i + delim_len;
            let mut j = start;
            let mut found = None;
            while j + delim_len <= bytes.len() {
                if delim_len == 2 {
                    if bytes[j] == b'$' && bytes[j + 1] == b'$' {
                        found = Some(j);
                        break;
                    }
                } else if bytes[j] == b'$' {
                    found = Some(j);
                    break;
                }
                j += 1;
            }
            if let Some(end) = found {
                let inner = trimmed[start..end].trim();
                if !inner.is_empty() {
                    spans.push(inner);
                }
                i = end + delim_len;
                continue;
            }
        }
        i += 1;
    }
    let eq_spans: Vec<&str> = spans.iter().copied().filter(|s| s.contains('=')).collect();
    if eq_spans.len() == 1 {
        return normalize_latex_mul(eq_spans[0]);
    }
    let without_dollars = trimmed.replace('$', "");
    let stripped = strip_trailing_prose_note(&without_dollars);
    Cow::Owned(normalize_latex_mul(stripped).into_owned())
}

/// Verify a single standalone mathematical equation marked as `lie` on a mixed board
/// (where other nodes on the board are non-mathematical prose).
///
/// Refutes the mark whenever the equation is decidably true (constant arithmetic equality or
/// algebraic identity). Confirms genuinely false constant arithmetic, and leaves non-math or
/// non-identity symbolic formulas (such as `$F = ma$` beside prose) undecided.
pub fn verify_standalone_math_lie(step: &str) -> TruthVerdict {
    let claim = extract_math_claim(step);
    let claim_str = claim.as_ref();
    if !is_decidable_math_step(claim_str) {
        return TruthVerdict::Unverified {
            reason: format!(
                "marked lie step (`{step}`) is not a decidable mathematical equation; leaving undecided"
            ),
        };
    }
    if let Some((lhs, rhs)) = split_equation(claim_str) {
        match verify_equivalence(lhs, rhs).with_line(1) {
            TruthVerdict::Verified { .. } => TruthVerdict::Refuted {
                line: 1,
                reason: format!(
                    "step (`{step}`) was marked as the lie, but it is mathematically valid"
                ),
                expected: "a mathematically false equation".into(),
                got: format!("valid equation `{step}` marked as lie"),
                fix_hint: format!(
                    "Step (`{step}`) is mathematically VALID; introduce a genuine mathematical error at the marked step or mark a false step instead."
                ),
            },
            TruthVerdict::Refuted { .. }
                if eval_constant_complex(lhs).is_some()
                    && eval_constant_complex(rhs).is_some() =>
            {
                TruthVerdict::Verified {
                    computed: Value::Bool(true),
                    latex: None,
                    summary: format!("Confirmed standalone mathematical lie: `{step}`"),
                }
            }
            _ => TruthVerdict::Unverified {
                reason: format!(
                    "could not mathematically decide standalone marked lie step (`{step}`)"
                ),
            },
        }
    } else {
        TruthVerdict::Unverified {
            reason: format!("marked lie step (`{step}`) is not an equation; leaving undecided"),
        }
    }
}

/// Verify a "spot the lie" math proof (`hunt_sqrt_lie` killer!).
///
/// Asserts BOTH:
/// 1. The step at `lie_index` (0-based) IS genuinely mathematically invalid, AND
/// 2. Every other decidable step (`j != lie_index`) IS mathematically valid!
///
/// Returns `TruthVerdict::Unverified` when the marked step itself is not a decidable mathematical
/// claim (for example prose claims in biology, history, physics, or source code) or cannot be
/// decided by the kernel. Annotated or non-math sibling steps are left undecided rather than
/// suppressing verification of a decidable marked step. Returns `TruthVerdict::Refuted` with an
/// exact 1-indexed line number and actionable `fix_hint` if a valid mathematical step was
/// mistakenly flagged as the lie OR if an unflagged decidable mathematical step is broken.
pub fn verify_math_lie(steps: &[&str], lie_index: usize) -> TruthVerdict {
    if steps.len() < 2 {
        return TruthVerdict::Refuted {
            line: 1,
            reason: "a derivation requires at least 2 steps to contain a lie".into(),
            expected: "at least 2 steps".into(),
            got: format!("{} step(s)", steps.len()),
            fix_hint: "Provide the full sequence of derivation steps.".into(),
        };
    }
    if lie_index >= steps.len() {
        return TruthVerdict::Refuted {
            line: steps.len(),
            reason: format!(
                "lie_index {lie_index} is out of bounds for {}-step derivation",
                steps.len()
            ),
            expected: format!("0..{}", steps.len()),
            got: format!("{lie_index}"),
            fix_hint: format!("Select a step index between 0 and {}.", steps.len() - 1),
        };
    }

    let claims: Vec<Cow<'_, str>> = steps.iter().map(|s| extract_math_claim(s)).collect();
    let claim_refs: Vec<&str> = claims.iter().map(|c| c.as_ref()).collect();

    if !is_decidable_math_step(claim_refs[lie_index]) {
        return TruthVerdict::Unverified {
            reason: format!(
                "marked lie step {} (`{}`) is not a decidable mathematical step; leaving undecided",
                lie_index + 1,
                steps[lie_index]
            ),
        };
    }

    // A note can change what an unmarked line means (`7 + 5 = 0 (mod 12)`, `22 / 7 = 3.14
    // (approx)`), so such a line is left undecided instead of being called wrong. Any other note
    // is stripped and the line is decided.
    let decidable: Vec<bool> = (0..steps.len())
        .map(|i| {
            is_decidable_math_step(claim_refs[i])
                && (i == lie_index || !note_changes_meaning(steps[i]))
        })
        .collect();
    let decidable_count = decidable.iter().filter(|&&d| d).count();

    // If the marked line is the sole decidable math line on a mixed board, decide it on its own
    // so a true equation/identity is refuted, a false constant is accepted, and a symbolic physics
    // formula (e.g. `F = m/a`) beside prose is not mistaken for an initial derivation premise.
    if decidable_count == 1 {
        return match verify_standalone_math_lie(steps[lie_index]) {
            TruthVerdict::Refuted {
                reason,
                expected,
                got,
                fix_hint,
                ..
            } => TruthVerdict::Refuted {
                line: lie_index + 1,
                reason,
                expected,
                got,
                fix_hint,
            },
            other => other,
        };
    }

    // Track simple premises like `a = b` from step 0 so later legitimate substitutions (`a + b = b => 2*b = b`) pass.
    let mut assumptions: Vec<(String, String)> = Vec::new();
    let mut step_verdicts: Vec<TruthVerdict> = Vec::with_capacity(steps.len());

    for i in 0..steps.len() {
        if !decidable[i] {
            step_verdicts.push(TruthVerdict::Unverified {
                reason: format!("step {} is not a decidable mathematical step", i + 1),
            });
            continue;
        }

        // Any standalone constant equation (e.g. `3 * 4 = 12` or `17 - 9 = 8`) is decided on its
        // own regardless of what other lines on the board contain.
        if let Some((l, r)) = split_equation(claim_refs[i]) {
            if eval_constant_complex(l).is_some() && eval_constant_complex(r).is_some() {
                step_verdicts.push(verify_equivalence(l, r).with_line(i + 1));
                continue;
            }
        }

        if i == 0 {
            let v = if split_equation(claim_refs[0]).is_some() {
                if let Some(premise) = extract_simple_premise(claim_refs[0]) {
                    assumptions.push(premise);
                }
                TruthVerdict::Verified {
                    computed: Value::Bool(true),
                    latex: None,
                    summary: format!("Initial premise accepted: `{}`", steps[0]),
                }
            } else {
                TruthVerdict::Verified {
                    computed: Value::Bool(true),
                    latex: None,
                    summary: format!("Initial expression accepted: `{}`", steps[0]),
                }
            };
            step_verdicts.push(v);
        } else if decidable[i - 1] {
            let v = verify_derivation_step_with_assumptions(
                claim_refs[i - 1],
                claim_refs[i],
                &assumptions,
            )
            .with_line(i + 1);
            step_verdicts.push(v);
        } else if let Some((l, r)) = split_equation(claim_refs[i]) {
            match verify_equivalence(l, r).with_line(i + 1) {
                v @ TruthVerdict::Verified { .. } => step_verdicts.push(v),
                _ => step_verdicts.push(TruthVerdict::Unverified {
                    reason: format!(
                        "preceding step {} is not decidable; leaving step {} undecided",
                        i,
                        i + 1
                    ),
                }),
            }
        } else {
            step_verdicts.push(TruthVerdict::Unverified {
                reason: format!(
                    "preceding step {} is not decidable; leaving step {} undecided",
                    i,
                    i + 1
                ),
            });
        }
    }

    if step_verdicts[lie_index].is_unverified() {
        return TruthVerdict::Unverified {
            reason: format!(
                "could not mathematically decide marked lie step {} (`{}`)",
                lie_index + 1,
                steps[lie_index]
            ),
        };
    }

    let invalid_indices: Vec<usize> = step_verdicts
        .iter()
        .enumerate()
        .filter_map(|(idx, v)| v.is_refuted().then_some(idx))
        .collect();

    // Check 1: Is the flagged lie_index actually invalid?
    if !step_verdicts[lie_index].is_refuted() {
        let actual_desc = if invalid_indices.is_empty() {
            "no invalid step found in derivation".to_string()
        } else {
            let list = invalid_indices
                .iter()
                .map(|i| format!("step {} (`{}`)", i + 1, steps[*i]))
                .collect::<Vec<_>>()
                .join(", ");
            format!("actual invalid step(s): {list}")
        };
        let fix_hint = if let Some(&first_bad) = invalid_indices.first() {
            format!(
                "Step {} (`{}`) is mathematically VALID. Mark step {} (`{}`) as the lie instead!",
                lie_index + 1,
                steps[lie_index],
                first_bad + 1,
                steps[first_bad]
            )
        } else {
            format!(
                "Step {} (`{}`) is mathematically VALID and no step in the derivation is broken; introduce a genuine mathematical error at the marked step.",
                lie_index + 1,
                steps[lie_index]
            )
        };
        return TruthVerdict::Refuted {
            line: lie_index + 1,
            reason: format!(
                "step {} (`{}`) was marked as the lie, but it is mathematically valid",
                lie_index + 1,
                steps[lie_index]
            ),
            expected: actual_desc,
            got: format!("lie marked at step {}", lie_index + 1),
            fix_hint,
        };
    }

    // Check 2: Are all other steps valid?
    let other_invalid: Vec<usize> = invalid_indices
        .into_iter()
        .filter(|&i| i != lie_index)
        .collect();
    if !other_invalid.is_empty() {
        let bad_idx = other_invalid[0];
        let bad_reason = match &step_verdicts[bad_idx] {
            TruthVerdict::Refuted { reason, .. } => reason.clone(),
            _ => "invalid step".into(),
        };
        return TruthVerdict::Refuted {
            line: bad_idx + 1,
            reason: format!(
                "unflagged step {} (`{}`) is ALSO invalid: {bad_reason}",
                bad_idx + 1,
                steps[bad_idx]
            ),
            expected: format!("only step {} should be invalid", lie_index + 1),
            got: format!("step {} is also broken", bad_idx + 1),
            fix_hint: format!(
                "Repair step {} (`{}`) so that step {} is the sole mathematical lie.",
                bad_idx + 1,
                steps[bad_idx],
                lie_index + 1
            ),
        };
    }

    // Extract the exact reason why lie_index is invalid for a rich Verified summary
    let lie_reason = match &step_verdicts[lie_index] {
        TruthVerdict::Refuted { reason, .. } => reason.clone(),
        _ => "invalid algebraic step".into(),
    };

    TruthVerdict::Verified {
        computed: Value::Json(serde_json::json!({
            "lie_index": lie_index,
            "lie_step_number": lie_index + 1,
            "lie_step": steps[lie_index],
            "lie_reason": lie_reason,
            "total_steps": steps.len()
        })),
        latex: None,
        summary: format!(
            "Verified lie at step {} (`{}`): {lie_reason}; all other {} step(s) are valid.",
            lie_index + 1,
            steps[lie_index],
            steps.len() - 1
        ),
    }
}
