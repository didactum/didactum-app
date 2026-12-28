//! Step-traced linear algebra on small dense matrices: every algorithm returns its factors, the
//! exact reconstruction residual, and one [`StepTrace`] per move so a learner can replay it.
//!
//! Inputs are bounded (at most [`MAX_DIM`]×[`MAX_DIM`], finite, `|x| <= MAX_ENTRY`), so no call can
//! run long, overflow or produce a NaN. Ported from the first-principles labs of
//! `emrealtindag/ai-path/math` (MIT).

use serde::{Serialize, Serializer};
use thiserror::Error;

/// Largest row or column count.
pub const MAX_DIM: usize = 8;
/// Largest magnitude an input entry may have.
pub const MAX_ENTRY: f64 = 1e12;
/// Entries smaller than this are read as zero, so squared norms never underflow.
const TINY: f64 = 1e-100;

#[derive(Debug, Error, Clone, PartialEq)]
pub enum LinalgError {
    #[error("the matrix is empty")]
    Empty,
    #[error("the matrix is larger than {MAX_DIM}×{MAX_DIM}")]
    TooLarge,
    #[error("every row needs the same number of entries")]
    Ragged,
    #[error("the matrix holds a value that is not a finite number")]
    NonFinite,
    #[error("an entry is larger than {MAX_ENTRY:e} in magnitude")]
    OutOfRange,
    #[error("this needs a square matrix, not {rows}×{cols}")]
    NotSquare { rows: usize, cols: usize },
    #[error("shapes {left:?} and {right:?} do not fit together")]
    ShapeMismatch { left: (usize, usize), right: (usize, usize) },
    #[error("column {column} depends on the columns before it, so there is no full QR")]
    RankDeficient { column: usize },
    #[error("QR here needs at least as many rows as columns, not {rows}×{cols}")]
    TooFewRows { rows: usize, cols: usize },
    #[error("the matrix is not symmetric (entries {row},{col} and {col},{row} differ)")]
    NotSymmetric { row: usize, col: usize },
    #[error("not positive definite: pivot {column} is {pivot:.4}, so its square root does not exist")]
    NotPositiveDefinite { column: usize, pivot: f64 },
    #[error("this works on {wanted} matrices, not {rows}×{cols}")]
    UnsupportedSize { wanted: &'static str, rows: usize, cols: usize },
    #[error("the rotations did not settle")]
    NoConvergence,
}

/// A dense row-major matrix. It can only be built from valid input.
#[derive(Debug, Clone, PartialEq)]
pub struct Matrix {
    rows: usize,
    cols: usize,
    data: Vec<f64>,
}

impl Serialize for Matrix {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_seq(self.data.chunks(self.cols))
    }
}

impl Matrix {
    pub fn new(rows: usize, cols: usize, mut data: Vec<f64>) -> Result<Self, LinalgError> {
        if rows == 0 || cols == 0 {
            return Err(LinalgError::Empty);
        }
        if rows > MAX_DIM || cols > MAX_DIM {
            return Err(LinalgError::TooLarge);
        }
        if data.len() != rows * cols {
            return Err(LinalgError::Ragged);
        }
        for x in &mut data {
            if !x.is_finite() {
                return Err(LinalgError::NonFinite);
            }
            if x.abs() > MAX_ENTRY {
                return Err(LinalgError::OutOfRange);
            }
            if x.abs() < TINY {
                *x = 0.0;
            }
        }
        Ok(Self { rows, cols, data })
    }

    pub fn from_rows<R: AsRef<[f64]>>(rows: &[R]) -> Result<Self, LinalgError> {
        let cols = rows.first().map_or(0, |r| r.as_ref().len());
        if rows.iter().any(|r| r.as_ref().len() != cols) {
            return Err(LinalgError::Ragged);
        }
        if rows.len() > MAX_DIM || cols > MAX_DIM {
            return Err(LinalgError::TooLarge);
        }
        let data = rows.iter().flat_map(|r| r.as_ref().iter().copied()).collect();
        Self::new(rows.len(), cols, data)
    }

    fn zeros(rows: usize, cols: usize) -> Self {
        Self { rows, cols, data: vec![0.0; rows * cols] }
    }

    fn eye(n: usize) -> Self {
        let mut m = Self::zeros(n, n);
        for i in 0..n {
            m.data[i * n + i] = 1.0;
        }
        m
    }

    fn diagonal(values: &[f64]) -> Self {
        let n = values.len();
        let mut m = Self::zeros(n, n);
        for (i, v) in values.iter().enumerate() {
            m.data[i * n + i] = *v;
        }
        m
    }

    /// The `n`×`n` identity, `1 <= n <= MAX_DIM`.
    pub fn identity(n: usize) -> Result<Self, LinalgError> {
        match n {
            0 => Err(LinalgError::Empty),
            n if n > MAX_DIM => Err(LinalgError::TooLarge),
            n => Ok(Self::eye(n)),
        }
    }

    pub fn rows(&self) -> usize {
        self.rows
    }

    pub fn cols(&self) -> usize {
        self.cols
    }

    /// Entry at `(row, col)`, both zero-based and inside the matrix.
    pub fn get(&self, row: usize, col: usize) -> f64 {
        self.data[row * self.cols + col]
    }

    fn set(&mut self, row: usize, col: usize, value: f64) {
        self.data[row * self.cols + col] = value;
    }

    fn column(&self, col: usize) -> Vec<f64> {
        (0..self.rows).map(|r| self.get(r, col)).collect()
    }

    fn set_column(&mut self, col: usize, values: &[f64]) {
        for (r, v) in values.iter().enumerate() {
            self.set(r, col, *v);
        }
    }

    fn swap_rows(&mut self, a: usize, b: usize, cols: usize) {
        for c in 0..cols {
            self.data.swap(a * self.cols + c, b * self.cols + c);
        }
    }

    pub fn transpose(&self) -> Self {
        let mut t = Self::zeros(self.cols, self.rows);
        for r in 0..self.rows {
            for c in 0..self.cols {
                t.set(c, r, self.get(r, c));
            }
        }
        t
    }

    pub fn mul(&self, other: &Self) -> Result<Self, LinalgError> {
        if self.cols != other.rows {
            return Err(LinalgError::ShapeMismatch {
                left: (self.rows, self.cols),
                right: (other.rows, other.cols),
            });
        }
        Ok(self.product(other))
    }

    /// [`Self::mul`] for shapes the caller has already matched.
    fn product(&self, other: &Self) -> Self {
        let mut out = Self::zeros(self.rows, other.cols);
        for r in 0..self.rows {
            for c in 0..other.cols {
                out.set(r, c, (0..self.cols).map(|k| self.get(r, k) * other.get(k, c)).sum());
            }
        }
        out
    }

    pub fn frobenius_norm(&self) -> f64 {
        norm(&self.data)
    }

    /// `||self - other||_F` over the first `cols` columns.
    fn distance(&self, other: &Self, cols: usize) -> f64 {
        let mut sum = 0.0;
        for r in 0..self.rows {
            for c in 0..cols {
                sum += (self.get(r, c) - other.get(r, c)).powi(2);
            }
        }
        sum.sqrt()
    }

    fn max_abs(&self) -> f64 {
        self.data.iter().fold(0.0, |m, x| m.max(x.abs()))
    }

    fn require_square(&self) -> Result<usize, LinalgError> {
        if self.rows == self.cols {
            Ok(self.rows)
        } else {
            Err(LinalgError::NotSquare { rows: self.rows, cols: self.cols })
        }
    }

    fn require_symmetric(&self) -> Result<usize, LinalgError> {
        let n = self.require_square()?;
        let tol = 1e-12 * self.max_abs();
        for r in 0..n {
            for c in r + 1..n {
                if (self.get(r, c) - self.get(c, r)).abs() > tol {
                    return Err(LinalgError::NotSymmetric { row: r + 1, col: c + 1 });
                }
            }
        }
        Ok(n)
    }
}

fn dot(a: &[f64], b: &[f64]) -> f64 {
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}

fn norm(a: &[f64]) -> f64 {
    dot(a, a).sqrt()
}

/// A short decimal for prose: up to four decimals, scientific outside that range, never `-0`.
pub fn format_number(v: f64) -> String {
    if v == 0.0 {
        return "0".to_string();
    }
    let a = v.abs();
    if !(1e-4..1e7).contains(&a) {
        return format!("{v:.2e}");
    }
    let s = format!("{v:.4}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s == "-0" { "0".to_string() } else { s.to_string() }
}

use format_number as num;

/// One labelled matrix as it stands after a step.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct NamedMatrix {
    pub name: String,
    pub matrix: Matrix,
}

fn named(name: &str, matrix: &Matrix) -> NamedMatrix {
    NamedMatrix { name: name.to_string(), matrix: matrix.clone() }
}

/// One move of an algorithm. `residual_error` says how far the invariant of that moment is from
/// exact: the reconstruction error for factorisations, the remaining error for iterations.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StepTrace {
    pub step_index: usize,
    pub operation: String,
    pub explanation: String,
    pub matrix_snapshots: Vec<NamedMatrix>,
    pub residual_error: f64,
}

/// Appends a step, numbering it.
pub(crate) fn record(
    steps: &mut Vec<StepTrace>,
    operation: impl Into<String>,
    explanation: impl Into<String>,
    matrix_snapshots: Vec<NamedMatrix>,
    residual_error: f64,
) {
    steps.push(StepTrace {
        step_index: steps.len(),
        operation: operation.into(),
        explanation: explanation.into(),
        matrix_snapshots,
        residual_error,
    });
}

/* ---- LU with partial pivoting ---- */

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Lu {
    /// `P A = L U`.
    pub p: Matrix,
    pub l: Matrix,
    pub u: Matrix,
    pub swaps: usize,
    pub det: f64,
    /// A column had no usable pivot; the factors are still exact but `A` has no inverse.
    pub singular: bool,
    pub residual: f64,
    pub steps: Vec<StepTrace>,
}

pub fn lu(a: &Matrix) -> Result<Lu, LinalgError> {
    let n = a.require_square()?;
    let mut perm: Vec<usize> = (0..n).collect();
    let (mut l, mut u) = (Matrix::eye(n), a.clone());
    let tol = n as f64 * f64::EPSILON * a.max_abs();
    let (mut swaps, mut singular) = (0, false);
    let mut steps = Vec::new();

    let permutation = |perm: &[usize]| {
        let mut p = Matrix::zeros(n, n);
        for (r, c) in perm.iter().enumerate() {
            p.set(r, *c, 1.0);
        }
        p
    };
    let trace = |steps: &mut Vec<StepTrace>, op: String, why: String, perm: &[usize], l: &Matrix, u: &Matrix| {
        let p = permutation(perm);
        let residual = p.product(a).distance(&l.product(u), n);
        record(steps, op, why, vec![named("P", &p), named("L", l), named("U", u)], residual);
    };
    trace(&mut steps, "Start".into(), "U starts as A; L and P start as the identity.".into(), &perm, &l, &u);

    for k in 0..n {
        let pivot = (k..n).max_by(|&i, &j| u.get(i, k).abs().total_cmp(&u.get(j, k).abs())).unwrap_or(k);
        if u.get(pivot, k).abs() <= tol {
            singular = true;
            for i in k..n {
                u.set(i, k, 0.0);
            }
            let why = format!("Column {} has nothing left to pivot on, so A is singular.", k + 1);
            trace(&mut steps, "No pivot".into(), why, &perm, &l, &u);
            continue;
        }
        if pivot != k {
            u.swap_rows(k, pivot, n);
            l.swap_rows(k, pivot, k);
            perm.swap(k, pivot);
            swaps += 1;
            let why = format!(
                "Partial pivoting brings {}, the largest entry in column {}, to the diagonal.",
                num(u.get(k, k)),
                k + 1
            );
            trace(&mut steps, format!("Swap R{} and R{}", k + 1, pivot + 1), why, &perm, &l, &u);
        }
        for i in k + 1..n {
            let factor = u.get(i, k) / u.get(k, k);
            if factor == 0.0 {
                continue;
            }
            l.set(i, k, factor);
            for j in k..n {
                u.set(i, j, u.get(i, j) - factor * u.get(k, j));
            }
            u.set(i, k, 0.0);
            let why = format!(
                "The multiplier {} clears entry ({}, {}) and is stored in L.",
                num(factor),
                i + 1,
                k + 1
            );
            let op = format!("R{} − ({})·R{}", i + 1, num(factor), k + 1);
            trace(&mut steps, op, why, &perm, &l, &u);
        }
    }

    let sign = if swaps % 2 == 0 { 1.0 } else { -1.0 };
    let det = if singular { 0.0 } else { (0..n).fold(sign, |d, i| d * u.get(i, i)) };
    let p = permutation(&perm);
    let residual = p.product(a).distance(&l.product(&u), n);
    Ok(Lu { p, l, u, swaps, det, singular, residual, steps })
}

/* ---- QR by modified Gram-Schmidt ---- */

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Qr {
    pub q: Matrix,
    pub r: Matrix,
    /// `||A - QR||_F`.
    pub residual: f64,
    /// `||QᵀQ - I||_F`.
    pub orthogonality: f64,
    pub steps: Vec<StepTrace>,
}

/// Modified Gram-Schmidt with a second pass over each column, which keeps `Q` orthogonal to
/// machine precision even when the columns are nearly parallel.
pub fn qr(a: &Matrix) -> Result<Qr, LinalgError> {
    let (m, n) = (a.rows, a.cols);
    if m < n {
        return Err(LinalgError::TooFewRows { rows: m, cols: n });
    }
    let (mut q, mut r) = (Matrix::zeros(m, n), Matrix::zeros(n, n));
    let tol = 1e-12 * a.frobenius_norm();
    let mut steps = Vec::new();

    for j in 0..n {
        let mut v = a.column(j);
        let length = norm(&v);
        if length <= tol {
            return Err(LinalgError::RankDeficient { column: j + 1 });
        }
        for pass in 0..2 {
            for i in 0..j {
                let qi = q.column(i);
                let c = dot(&qi, &v);
                r.set(i, j, r.get(i, j) + c);
                v.iter_mut().zip(&qi).for_each(|(x, y)| *x -= c * y);
                if pass == 0 {
                    let why = format!(
                        "r{}{} = q{}·v = {}; subtracting that shadow leaves v at right angles to q{}.",
                        i + 1,
                        j + 1,
                        i + 1,
                        num(c),
                        i + 1
                    );
                    let residual = a.distance(&q.product(&r), j);
                    let op = format!("Project column {} off q{}", j + 1, i + 1);
                    record(&mut steps, op, why, vec![named("Q", &q), named("R", &r)], residual);
                }
            }
        }
        let rest = norm(&v);
        if rest <= 1e-12 * length {
            return Err(LinalgError::RankDeficient { column: j + 1 });
        }
        r.set(j, j, rest);
        v.iter_mut().for_each(|x| *x /= rest);
        q.set_column(j, &v);
        let why = format!("What is left has length r{0}{0} = {1}; dividing by it gives q{0}.", j + 1, num(rest));
        let residual = a.distance(&q.product(&r), j + 1);
        record(&mut steps, format!("Normalise to q{}", j + 1), why, vec![named("Q", &q), named("R", &r)], residual);
    }

    let residual = a.distance(&q.product(&r), n);
    let orthogonality = q.transpose().product(&q).distance(&Matrix::eye(n), n);
    Ok(Qr { q, r, residual, orthogonality, steps })
}

/* ---- Symmetric eigenvalues by Jacobi rotations ---- */

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Eigen {
    /// Largest first.
    pub values: Vec<f64>,
    /// Column `j` is the unit eigenvector of `values[j]`.
    pub vectors: Matrix,
    /// `||A - V D Vᵀ||_F`.
    pub residual: f64,
    pub steps: Vec<StepTrace>,
}

/// `(cos, sin)` of the smaller Jacobi rotation for the ratio `zeta`.
fn rotation(zeta: f64) -> (f64, f64) {
    let t = zeta.signum() / (zeta.abs() + 1f64.hypot(zeta));
    let c = 1.0 / 1f64.hypot(t);
    (c, t * c)
}

/// Columns `p, q` become `c·p − s·q` and `s·p + c·q`.
fn rotate_columns(m: &mut Matrix, p: usize, q: usize, c: f64, s: f64) {
    for r in 0..m.rows {
        let (x, y) = (m.get(r, p), m.get(r, q));
        m.set(r, p, c * x - s * y);
        m.set(r, q, s * x + c * y);
    }
}

fn off_diagonal(m: &Matrix) -> f64 {
    let mut sum = 0.0;
    for r in 0..m.rows {
        for c in 0..m.cols {
            if r != c {
                sum += m.get(r, c).powi(2);
            }
        }
    }
    sum.sqrt()
}

/// Makes the largest component of a column positive, so equal inputs read the same.
fn orient_column(m: &mut Matrix, col: usize) -> bool {
    let column = m.column(col);
    let lead = column.iter().copied().fold(0.0_f64, |a, x| if x.abs() > a.abs() + 1e-12 { x } else { a });
    if lead < 0.0 {
        m.set_column(col, &column.iter().map(|x| -x).collect::<Vec<_>>());
        return true;
    }
    false
}

fn reorder_columns(m: &Matrix, order: &[usize]) -> Matrix {
    let mut out = Matrix::zeros(m.rows, order.len());
    for (to, &from) in order.iter().enumerate() {
        out.set_column(to, &m.column(from));
    }
    out
}

fn descending(values: &[f64]) -> Vec<usize> {
    let mut order: Vec<usize> = (0..values.len()).collect();
    order.sort_by(|&i, &j| values[j].total_cmp(&values[i]));
    order
}

pub fn symmetric_eigen(a: &Matrix) -> Result<Eigen, LinalgError> {
    let n = a.require_symmetric()?;
    let mut d = a.clone();
    for r in 0..n {
        for c in 0..n {
            d.set(r, c, 0.5 * (a.get(r, c) + a.get(c, r)));
        }
    }
    let mut v = Matrix::eye(n);
    let tol = 1e-15 * a.frobenius_norm();
    let rebuild = |v: &Matrix, d: &Matrix| v.product(d).product(&v.transpose());
    let mut steps = Vec::new();
    record(&mut steps, "Start", "D starts as A and V as the identity.", vec![named("D", &d), named("V", &v)], 0.0);

    for sweep in 0.. {
        if off_diagonal(&d) <= tol {
            break;
        }
        if sweep == 40 {
            return Err(LinalgError::NoConvergence);
        }
        for p in 0..n {
            for q in p + 1..n {
                let apq = d.get(p, q);
                if apq.abs() <= tol / n as f64 {
                    continue;
                }
                let (c, s) = rotation((d.get(q, q) - d.get(p, p)) / (2.0 * apq));
                rotate_columns(&mut d, p, q, c, s);
                let mut t = d.transpose();
                rotate_columns(&mut t, p, q, c, s);
                d = t;
                d.set(p, q, 0.0);
                d.set(q, p, 0.0);
                rotate_columns(&mut v, p, q, c, s);
                let why = format!(
                    "A Givens rotation by {}° zeroes entry ({}, {}); off-diagonal size is now {}.",
                    num(s.atan2(c).to_degrees()),
                    p + 1,
                    q + 1,
                    num(off_diagonal(&d))
                );
                let residual = a.distance(&rebuild(&v, &d), n);
                let op = format!("Rotate axes {} and {}", p + 1, q + 1);
                record(&mut steps, op, why, vec![named("D", &d), named("V", &v)], residual);
            }
        }
    }

    let diagonal: Vec<f64> = (0..n).map(|i| d.get(i, i)).collect();
    let order = descending(&diagonal);
    let values: Vec<f64> = order.iter().map(|&i| diagonal[i]).collect();
    let mut vectors = reorder_columns(&v, &order);
    (0..n).for_each(|j| {
        orient_column(&mut vectors, j);
    });
    let lambda = Matrix::diagonal(&values);
    let residual = a.distance(&rebuild(&vectors, &lambda), n);
    let list: Vec<String> = values.iter().map(|x| num(*x)).collect();
    record(
        &mut steps,
        "Read off the eigenvalues",
        format!("Largest first: λ = {}. The columns of V are their eigenvectors.", list.join(", ")),
        vec![named("D", &lambda), named("V", &vectors)],
        residual,
    );
    Ok(Eigen { values, vectors, residual, steps })
}

/* ---- SVD of 2×2 and 3×3 by one-sided Jacobi ---- */

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Svd {
    pub u: Matrix,
    /// Largest first, never negative.
    pub sigma: Vec<f64>,
    /// `V` itself; `Vᵀ` is [`Svd::vt`]. Its determinant is always `+1`, a pure rotation.
    pub v: Matrix,
    pub vt: Matrix,
    /// `U` flips orientation, which happens exactly when `det A < 0`.
    pub u_reflects: bool,
    /// The geometric reading of `A = U Σ Vᵀ`, in the order it acts on a vector.
    pub action: [String; 3],
    /// `||A - U Σ Vᵀ||_F`.
    pub residual: f64,
    pub steps: Vec<StepTrace>,
}

fn determinant(m: &Matrix) -> f64 {
    let g = |r, c| m.get(r, c);
    match m.rows {
        2 => g(0, 0) * g(1, 1) - g(0, 1) * g(1, 0),
        _ => {
            g(0, 0) * (g(1, 1) * g(2, 2) - g(1, 2) * g(2, 1)) - g(0, 1) * (g(1, 0) * g(2, 2) - g(1, 2) * g(2, 0))
                + g(0, 2) * (g(1, 0) * g(2, 1) - g(1, 1) * g(2, 0))
        }
    }
}

/// A unit vector at right angles to the first `filled` columns of `u`.
fn complement(u: &Matrix, filled: usize) -> Vec<f64> {
    let mut best = vec![0.0; u.rows];
    let mut best_norm = 0.0;
    for k in 0..u.rows {
        let mut e = vec![0.0; u.rows];
        e[k] = 1.0;
        for _ in 0..2 {
            for i in 0..filled {
                let q = u.column(i);
                let c = dot(&q, &e);
                e.iter_mut().zip(&q).for_each(|(x, y)| *x -= c * y);
            }
        }
        let length = norm(&e);
        if length > best_norm + 1e-12 {
            best = e.iter().map(|x| x / length).collect();
            best_norm = length;
        }
    }
    best
}

pub fn svd(a: &Matrix) -> Result<Svd, LinalgError> {
    if a.rows != a.cols || !(2..=3).contains(&a.rows) {
        return Err(LinalgError::UnsupportedSize { wanted: "2×2 and 3×3", rows: a.rows, cols: a.cols });
    }
    let n = a.rows;
    let (mut w, mut v) = (a.clone(), Matrix::eye(n));
    let mut steps = Vec::new();
    record(&mut steps, "Start", "W starts as A and V as the identity.", vec![named("W", &w), named("V", &v)], 0.0);

    for sweep in 0.. {
        let mut rotated = false;
        for p in 0..n {
            for q in p + 1..n {
                let (x, y) = (w.column(p), w.column(q));
                let (alpha, beta, gamma) = (dot(&x, &x), dot(&y, &y), dot(&x, &y));
                if gamma == 0.0 || gamma.abs() <= 1e-15 * alpha.sqrt() * beta.sqrt() {
                    continue;
                }
                rotated = true;
                let (c, s) = rotation((beta - alpha) / (2.0 * gamma));
                rotate_columns(&mut w, p, q, c, s);
                rotate_columns(&mut v, p, q, c, s);
                let why = format!(
                    "Turning by {}° makes columns {} and {} of W = AV perpendicular.",
                    num(s.atan2(c).to_degrees()),
                    p + 1,
                    q + 1
                );
                let residual = a.distance(&w.product(&v.transpose()), n);
                let op = format!("Rotate columns {} and {}", p + 1, q + 1);
                record(&mut steps, op, why, vec![named("W", &w), named("V", &v)], residual);
            }
        }
        if !rotated {
            break;
        }
        if sweep == 60 {
            return Err(LinalgError::NoConvergence);
        }
    }

    let lengths: Vec<f64> = (0..n).map(|j| norm(&w.column(j))).collect();
    let order = descending(&lengths);
    let mut sigma: Vec<f64> = order.iter().map(|&i| lengths[i]).collect();
    let (w, mut v) = (reorder_columns(&w, &order), reorder_columns(&v, &order));
    let zero = 16.0 * f64::EPSILON * sigma[0];
    let mut u = Matrix::zeros(n, n);
    let mut rank = 0;
    for (j, stretch) in sigma.iter_mut().enumerate() {
        if *stretch > zero {
            u.set_column(j, &w.column(j).iter().map(|x| x / *stretch).collect::<Vec<_>>());
            rank += 1;
        } else {
            *stretch = 0.0;
            let e = complement(&u, j);
            u.set_column(j, &e);
        }
    }
    // Readable signs, then make `V` a rotation: a flipped pair leaves the product unchanged.
    let flip = |m: &mut Matrix, col: usize| {
        let negated: Vec<f64> = m.column(col).iter().map(|x| -x).collect();
        m.set_column(col, &negated);
    };
    for j in 0..n {
        if orient_column(&mut v, j) {
            flip(&mut u, j);
        }
    }
    if determinant(&v) < 0.0 {
        flip(&mut v, n - 1);
        flip(&mut u, n - 1);
    }
    // A collapsed direction has no preferred sign, so choose the one that keeps U a rotation.
    if rank < n && determinant(&u) < 0.0 {
        flip(&mut u, n - 1);
    }
    let u_reflects = determinant(&u) < 0.0;
    let vt = v.transpose();
    let stretch = Matrix::diagonal(&sigma);
    let residual = a.distance(&u.product(&stretch).product(&vt), n);
    let list: Vec<String> = sigma.iter().map(|x| num(*x)).collect();
    record(
        &mut steps,
        "Column lengths are the stretches",
        format!("σ = {}. Dividing each column of W by its σ gives U.", list.join(", ")),
        vec![named("U", &u), named("Σ", &stretch), named("Vᵀ", &vt)],
        residual,
    );

    let turn = |m: &Matrix| num(m.get(1, 0).atan2(m.get(0, 0)).to_degrees());
    let action = if n == 2 {
        [
            format!("Rotate by {}°", turn(&vt)),
            format!("Stretch by {} across and {} up", num(sigma[0]), num(sigma[1])),
            if u_reflects {
                format!("Flip, then rotate by {}°", turn(&u))
            } else {
                format!("Rotate by {}°", turn(&u))
            },
        ]
    } else {
        [
            "Rotate the input directions onto the axes".to_string(),
            format!("Stretch the axes by {}", list.join(", ")),
            if u_reflects { "Rotate and flip into place" } else { "Rotate into place" }.to_string(),
        ]
    };
    record(
        &mut steps,
        "Rotate, stretch, rotate",
        format!("{}. {}. {}.", action[0], action[1], action[2]),
        vec![named("U", &u), named("Σ", &stretch), named("Vᵀ", &vt)],
        residual,
    );
    Ok(Svd { u, sigma, v, vt, u_reflects, action, residual, steps })
}

/* ---- Cholesky ---- */

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Cholesky {
    /// Lower triangular with a positive diagonal; `A = L Lᵀ`.
    pub l: Matrix,
    /// `||A - L Lᵀ||_F`.
    pub residual: f64,
    pub steps: Vec<StepTrace>,
}

pub fn cholesky(a: &Matrix) -> Result<Cholesky, LinalgError> {
    let n = a.require_symmetric()?;
    let tol = n as f64 * f64::EPSILON * a.max_abs();
    let mut l = Matrix::zeros(n, n);
    let mut steps = Vec::new();
    for j in 0..n {
        let pivot = a.get(j, j) - (0..j).map(|k| l.get(j, k).powi(2)).sum::<f64>();
        if pivot <= tol {
            return Err(LinalgError::NotPositiveDefinite { column: j + 1, pivot });
        }
        l.set(j, j, pivot.sqrt());
        for i in j + 1..n {
            let above: f64 = (0..j).map(|k| l.get(i, k) * l.get(j, k)).sum();
            l.set(i, j, (a.get(i, j) - above) / l.get(j, j));
        }
        let why = format!(
            "The pivot {} is positive, so L({1}, {1}) = √{0} = {2}; the entries below follow by division.",
            num(pivot),
            j + 1,
            num(l.get(j, j))
        );
        let residual = a.distance(&l.product(&l.transpose()), j + 1);
        record(&mut steps, format!("Fill column {} of L", j + 1), why, vec![named("L", &l)], residual);
    }
    let residual = a.distance(&l.product(&l.transpose()), n);
    Ok(Cholesky { l, residual, steps })
}

/* ---- The geometry of a 2×2 linear map ---- */

/// Real eigenvalues with their directions, or a conjugate pair that turns every direction.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Eigen2 {
    /// `vectors` holds two lines, one when the matrix is defective, and both axes when every
    /// direction is an eigenvector.
    Real { values: [f64; 2], vectors: Vec<[f64; 2]>, every_direction: bool },
    Complex { re: f64, im: f64 },
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Geometry2 {
    pub det: f64,
    /// `|det|`: how much every area is multiplied.
    pub area_scale: f64,
    /// Where `e1` and `e2` land.
    pub e1: [f64; 2],
    pub e2: [f64; 2],
    /// Longest and shortest stretch of a unit vector.
    pub singular_values: [f64; 2],
    /// Unit inputs that are stretched that much, and the unit outputs they land along.
    pub input_directions: [[f64; 2]; 2],
    pub output_directions: [[f64; 2]; 2],
    pub eigen: Eigen2,
    /// The unit circle and the ellipse it maps to, point for point.
    pub circle: Vec<[f64; 2]>,
    pub ellipse: Vec<[f64; 2]>,
}

const CIRCLE_POINTS: usize = 64;

fn eigen_2x2(m: [f64; 4]) -> Eigen2 {
    let [a, b, c, d] = m;
    let scale = m.iter().fold(0.0_f64, |s, x| s.max(x.abs()));
    let trace = a + d;
    let mut disc = (a - d).powi(2) + 4.0 * b * c;
    if disc.abs() <= 1e-14 * scale * scale {
        disc = 0.0;
    }
    if disc < 0.0 {
        return Eigen2::Complex { re: trace / 2.0, im: (-disc).sqrt() / 2.0 };
    }
    let root = disc.sqrt();
    let values = [(trace + root) / 2.0, (trace - root) / 2.0];
    // The line `A - λI` sends to zero is at right angles to its longer row.
    let direction = |lambda: f64| -> Option<[f64; 2]> {
        let rows = [[a - lambda, b], [c, d - lambda]];
        let [x, y] = if norm(&rows[0]) >= norm(&rows[1]) { rows[0] } else { rows[1] };
        let length = x.hypot(y);
        if length <= 1e-7 * scale {
            return None;
        }
        let (mut vx, mut vy) = (-y / length, x / length);
        if vx < -1e-12 || (vx.abs() <= 1e-12 && vy < 0.0) {
            (vx, vy) = (-vx, -vy);
        }
        Some([vx + 0.0, vy + 0.0])
    };
    match direction(values[0]) {
        None => Eigen2::Real { values, vectors: vec![[1.0, 0.0], [0.0, 1.0]], every_direction: true },
        Some(first) => {
            let mut vectors = vec![first];
            if root > 0.0 {
                vectors.extend(direction(values[1]));
            }
            Eigen2::Real { values, vectors, every_direction: false }
        }
    }
}

pub fn transform_geometry(a: &Matrix) -> Result<Geometry2, LinalgError> {
    if a.rows != 2 || a.cols != 2 {
        return Err(LinalgError::UnsupportedSize { wanted: "2×2", rows: a.rows, cols: a.cols });
    }
    let m = [a.get(0, 0), a.get(0, 1), a.get(1, 0), a.get(1, 1)];
    let mut det = determinant(a);
    if det.abs() <= 4.0 * f64::EPSILON * ((m[0] * m[3]).abs() + (m[1] * m[2]).abs()) {
        det = 0.0;
    }
    let factors = svd(a)?;
    let pair = |matrix: &Matrix| [[matrix.get(0, 0), matrix.get(1, 0)], [matrix.get(0, 1), matrix.get(1, 1)]];
    let circle: Vec<[f64; 2]> = (0..CIRCLE_POINTS)
        .map(|i| {
            let t = std::f64::consts::TAU * i as f64 / CIRCLE_POINTS as f64;
            [t.cos(), t.sin()]
        })
        .collect();
    let ellipse = circle.iter().map(|[x, y]| [m[0] * x + m[1] * y, m[2] * x + m[3] * y]).collect();
    Ok(Geometry2 {
        det,
        area_scale: det.abs(),
        e1: [m[0], m[2]],
        e2: [m[1], m[3]],
        singular_values: [factors.sigma[0], factors.sigma[1]],
        input_directions: pair(&factors.v),
        output_directions: pair(&factors.u),
        eigen: eigen_2x2(m),
        circle,
        ellipse,
    })
}
