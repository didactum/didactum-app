//! The invariants every number in a math lab rests on.

use truth::calc_lab::{
    fundamental_theorem, gradient_descent, newton, riemann, secant, CalcError, DescentStatus, RootStatus, Rule,
};
use truth::linalg::*;

/// Deterministic entries in `[-10, 10]`.
fn scrambled(rows: usize, cols: usize, seed: u64) -> Matrix {
    let mut s = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
    let data = (0..rows * cols)
        .map(|_| {
            s ^= s << 13;
            s ^= s >> 7;
            s ^= s << 17;
            (s % 2001) as f64 / 100.0 - 10.0
        })
        .collect();
    Matrix::new(rows, cols, data).unwrap()
}

fn hilbert(n: usize) -> Matrix {
    Matrix::new(n, n, (0..n * n).map(|i| 1.0 / ((i / n + i % n + 1) as f64)).collect()).unwrap()
}

/// Square inputs: random at every size, ill-conditioned, identity, zero, rank one, negative.
fn squares() -> Vec<Matrix> {
    let mut all: Vec<Matrix> = (1..=8).flat_map(|n| (0..6).map(move |s| scrambled(n, n, s * 31 + n as u64))).collect();
    all.extend([hilbert(8), Matrix::identity(3).unwrap(), Matrix::new(3, 3, vec![0.0; 9]).unwrap()]);
    all.push(Matrix::from_rows(&[[1.0, 2.0], [2.0, 4.0]]).unwrap());
    all.push(Matrix::from_rows(&[[-3.0, 0.0], [0.0, -5.0]]).unwrap());
    all.push(Matrix::from_rows(&[[1.0, 2.0, 3.0], [4.0, 5.0, 6.0], [7.0, 8.0, 9.0]]).unwrap());
    all.push(Matrix::from_rows(&[[0.0, 1.0], [1.0, 0.0]]).unwrap());
    all.push(Matrix::from_rows(&[[1.0, 1.0], [1.0, 1.0 + 1e-13]]).unwrap());
    all
}

fn symmetrised(a: &Matrix) -> Matrix {
    let t = a.transpose();
    let data = (0..a.rows() * a.cols()).map(|i| (i / a.cols(), i % a.cols()));
    Matrix::new(a.rows(), a.cols(), data.map(|(r, c)| 0.5 * (a.get(r, c) + t.get(r, c))).collect()).unwrap()
}

fn gap(a: &Matrix, b: &Matrix) -> f64 {
    let mut sum = 0.0;
    for r in 0..a.rows() {
        for c in 0..a.cols() {
            sum += (a.get(r, c) - b.get(r, c)).powi(2);
        }
    }
    sum.sqrt()
}

fn finite(steps: &[StepTrace]) {
    assert!(!steps.is_empty());
    for (i, step) in steps.iter().enumerate() {
        assert_eq!(step.step_index, i);
        assert!(step.residual_error.is_finite() && !step.explanation.contains("NaN"), "{step:?}");
        for m in &step.matrix_snapshots {
            assert!((0..m.matrix.rows()).all(|r| (0..m.matrix.cols()).all(|c| m.matrix.get(r, c).is_finite())));
        }
    }
}

#[test]
fn plu_reconstructs_every_square_matrix_step_by_step() {
    for a in squares() {
        let f = lu(&a).unwrap();
        let n = a.rows();
        assert!(gap(&f.p.mul(&a).unwrap(), &f.l.mul(&f.u).unwrap()) < 1e-10, "{a:?}");
        assert!(f.residual < 1e-10 && f.steps.iter().all(|s| s.residual_error < 1e-10), "{a:?}");
        for r in 0..n {
            for c in 0..n {
                assert!(r <= c || f.u.get(r, c) == 0.0);
                assert!(r > c || f.l.get(r, c) == f64::from(u8::from(r == c)));
                assert!(f.l.get(r, c).abs() <= 1.0 + 1e-12, "partial pivoting keeps multipliers small");
            }
        }
        finite(&f.steps);
    }
    let singular = lu(&Matrix::from_rows(&[[1.0, 2.0], [2.0, 4.0]]).unwrap()).unwrap();
    assert!(singular.singular && singular.det == 0.0);
    let swapped = lu(&Matrix::from_rows(&[[0.0, 1.0], [1.0, 0.0]]).unwrap()).unwrap();
    assert_eq!((swapped.swaps, swapped.det), (1, -1.0));
}

#[test]
fn qr_stays_orthogonal_even_when_columns_are_nearly_parallel() {
    let mut inputs = vec![hilbert(8), Matrix::identity(4).unwrap(), scrambled(8, 3, 5), scrambled(5, 5, 9)];
    inputs.push(Matrix::from_rows(&[[1.0, 1.0], [1e-7, 0.0], [0.0, 1e-7]]).unwrap());
    for a in inputs {
        let f = qr(&a).unwrap();
        assert!(gap(&a, &f.q.mul(&f.r).unwrap()) < 1e-10, "{a:?}");
        assert!(f.orthogonality < 1e-10, "{}: {a:?}", f.orthogonality);
        assert!((0..a.cols()).all(|j| f.r.get(j, j) > 0.0));
        finite(&f.steps);
    }
    let dependent = Matrix::from_rows(&[[1.0, 2.0, 0.0], [2.0, 4.0, 1.0], [3.0, 6.0, 0.0]]).unwrap();
    assert_eq!(qr(&dependent), Err(LinalgError::RankDeficient { column: 2 }));
    assert_eq!(qr(&scrambled(2, 3, 1)), Err(LinalgError::TooFewRows { rows: 2, cols: 3 }));
}

#[test]
fn jacobi_eigen_and_svd_reconstruct_their_matrix() {
    for a in squares() {
        let s = symmetrised(&a);
        let f = symmetric_eigen(&s).unwrap();
        let n = s.rows();
        let d = (0..n * n).map(|i| if i / n == i % n { f.values[i / n] } else { 0.0 }).collect();
        let back = f.vectors.mul(&Matrix::new(n, n, d).unwrap()).unwrap().mul(&f.vectors.transpose()).unwrap();
        assert!(gap(&s, &back) < 1e-9 && f.residual < 1e-9, "{s:?}");
        assert!(f.values.windows(2).all(|w| w[0] >= w[1]));
        finite(&f.steps);

        if !(2..=3).contains(&n) {
            continue;
        }
        let f = svd(&a).unwrap();
        let sigma = (0..n * n).map(|i| if i / n == i % n { f.sigma[i / n] } else { 0.0 }).collect();
        let back = f.u.mul(&Matrix::new(n, n, sigma).unwrap()).unwrap().mul(&f.vt).unwrap();
        assert!(gap(&a, &back) < 1e-9 && f.residual < 1e-9, "{a:?}");
        let orthonormal = |m: &Matrix| gap(&m.transpose().mul(m).unwrap(), &Matrix::identity(n).unwrap()) < 1e-9;
        assert!(orthonormal(&f.u) && orthonormal(&f.v), "{a:?}");
        assert!(f.sigma.windows(2).all(|w| w[0] >= w[1] && w[1] >= 0.0));
        finite(&f.steps);
    }
    let not_symmetric = Matrix::from_rows(&[[1.0, 2.0], [0.0, 1.0]]).unwrap();
    assert_eq!(symmetric_eigen(&not_symmetric), Err(LinalgError::NotSymmetric { row: 1, col: 2 }));
}

#[test]
fn cholesky_factors_spd_matrices_and_names_the_failing_pivot() {
    for n in 1..=8 {
        let b = scrambled(n, n, 77 + n as u64);
        let gram = b.transpose().mul(&b).unwrap();
        let spd = (0..n * n).map(|i| gram.get(i / n, i % n) + f64::from(u8::from(i / n == i % n))).collect();
        let a = Matrix::new(n, n, spd).unwrap();
        let f = cholesky(&a).unwrap();
        assert!(gap(&a, &f.l.mul(&f.l.transpose()).unwrap()) < 1e-10 && f.residual < 1e-10, "n = {n}");
        finite(&f.steps);
    }
    assert!(cholesky(&hilbert(6)).unwrap().residual < 1e-10);
    let indefinite = Matrix::from_rows(&[[1.0, 2.0], [2.0, 1.0]]).unwrap();
    assert_eq!(cholesky(&indefinite), Err(LinalgError::NotPositiveDefinite { column: 2, pivot: -3.0 }));
    let semidefinite = Matrix::from_rows(&[[1.0, 1.0], [1.0, 1.0]]).unwrap();
    assert!(matches!(cholesky(&semidefinite), Err(LinalgError::NotPositiveDefinite { column: 2, .. })));
}

#[test]
fn transform_geometry_reads_area_orientation_and_eigen_directions() {
    let geometry = |r: [[f64; 2]; 2]| transform_geometry(&Matrix::from_rows(&r).unwrap()).unwrap();
    let g = geometry([[2.0, 1.0], [1.0, 2.0]]);
    assert_eq!((g.det, g.e1, g.e2), (3.0, [2.0, 1.0], [1.0, 2.0]));
    assert!((g.singular_values[0] - 3.0).abs() < 1e-12 && (g.singular_values[1] - 1.0).abs() < 1e-12);
    let Eigen2::Real { values, vectors, .. } = g.eigen else { panic!("symmetric has real eigenvalues") };
    assert_eq!((values, vectors.len()), ([3.0, 1.0], 2));
    assert!(matches!(geometry([[0.0, -1.0], [1.0, 0.0]]).eigen, Eigen2::Complex { im, .. } if (im - 1.0).abs() < 1e-12));
    assert!(matches!(geometry([[1.0, 1.0], [0.0, 1.0]]).eigen, Eigen2::Real { ref vectors, .. } if vectors.len() == 1));
    assert!(matches!(geometry([[2.0, 0.0], [0.0, 2.0]]).eigen, Eigen2::Real { every_direction: true, .. }));
    assert_eq!(geometry([[1.0, 2.0], [2.0, 4.0]]).det, 0.0);
    assert!(geometry([[1.0, 0.0], [0.0, -1.0]]).det < 0.0);
    for (input, image) in g.circle.iter().zip(&g.ellipse) {
        assert!((image[0] - (2.0 * input[0] + input[1])).abs() < 1e-12);
    }
}

#[test]
fn bad_input_is_refused_and_extreme_input_stays_finite() {
    assert_eq!(Matrix::new(0, 0, vec![]), Err(LinalgError::Empty));
    assert_eq!(Matrix::from_rows::<[f64; 0]>(&[]), Err(LinalgError::Empty));
    assert_eq!(Matrix::new(9, 9, vec![1.0; 81]), Err(LinalgError::TooLarge));
    assert_eq!(Matrix::from_rows(&[vec![1.0, 2.0], vec![3.0]]), Err(LinalgError::Ragged));
    assert_eq!(Matrix::new(1, 1, vec![f64::NAN]), Err(LinalgError::NonFinite));
    assert_eq!(Matrix::new(1, 1, vec![f64::INFINITY]), Err(LinalgError::NonFinite));
    assert_eq!(Matrix::new(1, 1, vec![1e13]), Err(LinalgError::OutOfRange));
    let wide = scrambled(2, 3, 4);
    for refused in [lu(&wide).is_err(), symmetric_eigen(&wide).is_err(), cholesky(&wide).is_err(), svd(&wide).is_err()] {
        assert!(refused);
    }
    assert!(svd(&scrambled(4, 4, 1)).is_err() && transform_geometry(&scrambled(3, 3, 1)).is_err());
    for data in [vec![1e12, -1e12, 1e-99, 1e12], vec![1e-99, 0.0, 0.0, 1e-99], vec![1e12, 1e-99, 1e-99, -1e-99]] {
        let a = Matrix::new(2, 2, data).unwrap();
        finite(&lu(&a).unwrap().steps);
        finite(&svd(&a).unwrap().steps);
        finite(&symmetric_eigen(&symmetrised(&a)).unwrap().steps);
        assert!(transform_geometry(&a).unwrap().singular_values.iter().all(|s| s.is_finite()));
    }
}

#[test]
fn riemann_sums_converge_and_the_fundamental_theorem_agrees() {
    let sum = |rule, n| riemann("x^2", 0.0, 3.0, n, rule).unwrap();
    assert!((sum(Rule::Simpson, 2).sum - 9.0).abs() < 1e-12, "Simpson is exact on a quadratic");
    assert!(sum(Rule::Left, 30).sum < 9.0 && sum(Rule::Right, 30).sum > 9.0);
    for (rule, factor) in [(Rule::Left, 2.0), (Rule::Midpoint, 4.0), (Rule::Trapezoid, 4.0)] {
        let ratio = sum(rule, 50).error / sum(rule, 100).error;
        assert!((ratio - factor).abs() < 0.1, "{rule:?}: {ratio}");
    }
    let wave = riemann("sin(x)", 0.0, std::f64::consts::PI, 20, Rule::Simpson).unwrap();
    assert!((wave.reference - 2.0).abs() < 1e-10 && wave.error.abs() < 1e-4);
    assert!((wave.strips.last().unwrap().cumulative - wave.sum).abs() < 1e-15);
    finite(&wave.steps);
    assert!((fundamental_theorem("x^2", "x^3/3", 0.0, 3.0).unwrap() - 9.0).abs() < 1e-12);
    assert!(matches!(fundamental_theorem("x^2", "x^3", 0.0, 3.0), Err(CalcError::NotAntiderivative(_))));

    // A pole inside the interval, on or between sample points, is never reported as an area.
    for expr in ["1/x", "1/(x - 0.3)", "1/(x - 0.3)^2"] {
        assert!(riemann(expr, -1.0, 1.0, 8, Rule::Midpoint).is_err(), "{expr}");
    }
    assert_eq!(riemann("x", 0.0, 1.0, 3, Rule::Simpson), Err(CalcError::OddSimpson));
    assert_eq!(riemann("x", 0.0, 1.0, 0, Rule::Left), Err(CalcError::Partitions));
    assert_eq!(riemann("x", 1.0, 1.0, 4, Rule::Left), Err(CalcError::Interval));
    assert!(riemann("x*y", 0.0, 1.0, 4, Rule::Left).is_err());
    assert!(riemann("ln(x)", -2.0, -1.0, 4, Rule::Left).is_err());
}

#[test]
fn newton_is_quadratic_and_stops_safely() {
    let t = newton("x^2 - 2", 1.0).unwrap();
    assert_eq!(t.status, RootStatus::Converged);
    assert!((t.root.unwrap() - std::f64::consts::SQRT_2).abs() < 1e-12);
    let errors: Vec<f64> = t.iterations.iter().map(|i| (i.x - std::f64::consts::SQRT_2).abs()).collect();
    assert!(errors.windows(2).all(|w| w[1] <= w[0] * w[0] + 1e-9), "{errors:?}");
    finite(&t.steps);
    let s = secant("x^2 - 2", 1.0, 2.0).unwrap();
    assert!((s.root.unwrap() - std::f64::consts::SQRT_2).abs() < 1e-10);
    assert_eq!(s.iterations[0].x, 2.0, "the second start is the newest point");

    assert_eq!(newton("x^2 - 2", 0.0).unwrap().status, RootStatus::ZeroSlope);
    for (expr, x0) in [("x^2 + 1", 0.7), ("atan(x)", 30.0), ("exp(x)", 0.0), ("ln(x)", 3.0), ("abs(x) + 1", 2.0)] {
        let t = newton(expr, x0).unwrap();
        assert!(t.iterations.iter().all(|i| [i.x, i.fx, i.slope, i.next_x].iter().all(|v| v.is_finite())), "{expr}");
        assert_eq!(t.root.is_some(), t.status == RootStatus::Converged, "{expr}");
    }
    assert!((newton("ln(x)", 3.0).unwrap().root.unwrap() - 1.0).abs() < 1e-9, "damping keeps ln in its domain");
    assert!(newton("1/x", 0.0).is_err() && newton("x", f64::NAN).is_err() && secant("x", 1.0, 1.0).is_err());
}

#[test]
fn descent_finds_the_bowl_and_a_step_too_large_is_stopped() {
    let run = |lr, momentum| gradient_descent("x^2 + 3*y^2", [-2.0, 1.5], lr, momentum, 500).unwrap();
    for t in [run(0.1, 0.0), run(0.05, 0.8)] {
        let last = t.path.last().unwrap();
        assert_eq!(t.status, DescentStatus::Converged);
        assert!(last.x.abs() < 1e-6 && last.y.abs() < 1e-6);
        finite(&t.steps);
    }
    let wild = run(0.6, 0.0);
    assert_eq!(wild.status, DescentStatus::Diverged);
    assert!(wild.path.iter().all(|p| p.f.is_finite() && p.grad_norm.is_finite()) && wild.path.len() < 40);
    for bad in [
        gradient_descent("x^2", [0.0, 0.0], 0.0, 0.0, 10),
        gradient_descent("x^2", [0.0, 0.0], 0.1, 1.0, 10),
        gradient_descent("x^2", [f64::NAN, 0.0], 0.1, 0.0, 10),
        gradient_descent("ln(x)", [-1.0, 0.0], 0.1, 0.0, 10),
        gradient_descent("x^2 + z", [0.0, 0.0], 0.1, 0.0, 10),
    ] {
        assert!(bad.is_err());
    }
}
