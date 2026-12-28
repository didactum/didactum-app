//! `@math.lab`: a four-stage lab (derive, step-trace, visualise, check) over `truth::linalg` and
//! `truth::calc_lab`. The script names a problem; every number the learner reads, including the
//! frame behind each slider stop, is computed here.

use crate::form::{Block, FormCard, RendererKind, Senses};
use crate::ir::{Ir, KitTag, Op};
use serde_json::{json, Value};
use truth::calc_lab::{self, Rule};
use truth::linalg::{self, format_number as num, Eigen2, Matrix, StepTrace};

/// Largest side of a lab matrix: beyond this a learner cannot follow the rows.
const MAX_SIDE: usize = 4;
/// Largest `N` of a Riemann lab, which also bounds what the page carries.
const MAX_STRIPS: usize = 64;
/// How far a matrix slider moves either side of the written entry.
const OFFSETS: [f64; 5] = [-2.0, -1.0, 0.0, 1.0, 2.0];
const DESCENT_STEPS: usize = 60;

struct Lab {
    title: String,
    derive: Vec<String>,
    steps: Vec<StepTrace>,
    view: Value,
    ask: String,
    answer: f64,
    why: String,
}

/// Six significant digits keep the page small; `-0` never survives.
fn round(v: f64) -> f64 {
    if v == 0.0 || !v.is_finite() {
        return 0.0;
    }
    format!("{v:.5e}").parse().unwrap_or(v)
}

fn lines(text: &[&str]) -> Vec<String> {
    text.iter().map(|s| s.to_string()).collect()
}

fn scalar(token: &str) -> Result<f64, String> {
    truth::numeric::eval(token, &[]).map_err(|_| format!("\"{token}\" is not a number"))
}

/// `2 1; 1 2` or `[[2, 1], [1, 2]]`.
fn matrix(text: &str) -> Result<Matrix, String> {
    let flat = text.replace("],", ";").replace(['[', ']'], " ");
    let rows = flat
        .split(';')
        .filter(|row| !row.trim().is_empty())
        .map(|row| row.split([' ', ',', '\t']).filter(|t| !t.is_empty()).map(scalar).collect())
        .collect::<Result<Vec<Vec<f64>>, _>>()?;
    let a = Matrix::from_rows(&rows).map_err(|e| e.to_string())?;
    if a.rows() > MAX_SIDE || a.cols() > MAX_SIDE {
        return Err(format!("a lab matrix is at most {MAX_SIDE}×{MAX_SIDE}"));
    }
    Ok(a)
}

fn flat2(a: &Matrix) -> Value {
    json!([round(a.get(0, 0)), round(a.get(0, 1)), round(a.get(1, 0)), round(a.get(1, 1))])
}

/// How a 2×2 matrix is built from its factors, as maps the canvas moves through.
fn chain(maps: &[(&str, &Matrix)]) -> Value {
    if maps.iter().any(|(_, m)| m.rows() != 2 || m.cols() != 2) {
        return json!({ "kind": "heat" });
    }
    let mut all = vec![json!({ "label": "Start", "m": [1, 0, 0, 1] })];
    all.extend(maps.iter().map(|(label, m)| json!({ "label": label, "m": flat2(m) })));
    json!({ "kind": "chain", "maps": all })
}

fn angle(v: [f64; 2]) -> f64 {
    round(v[1].atan2(v[0]).to_degrees())
}

/// One slider stop: `[det, σ1, σ2, out°, in°, eigen kind, λ1|re, λ2|im, φ1, φ2]`.
/// Kinds: 0 complex pair, 1 one eigen line, 2 two eigen lines, 3 every direction.
fn frame(entries: [f64; 4]) -> Result<Value, String> {
    let [a, b, c, d] = entries;
    let m = Matrix::from_rows(&[[a, b], [c, d]]).map_err(|e| e.to_string())?;
    let g = linalg::transform_geometry(&m).map_err(|e| e.to_string())?;
    let (kind, p, q, phi1, phi2) = match &g.eigen {
        Eigen2::Complex { re, im } => (0, *re, *im, 0.0, 0.0),
        Eigen2::Real { values, vectors, every_direction } => (
            if *every_direction { 3 } else { vectors.len() },
            values[0],
            values[1],
            vectors.first().map_or(0.0, |v| angle(*v)),
            vectors.get(1).map_or(0.0, |v| angle(*v)),
        ),
    };
    Ok(json!([
        round(g.det),
        round(g.singular_values[0]),
        round(g.singular_values[1]),
        angle(g.output_directions[0]),
        angle(g.input_directions[0]),
        kind,
        round(p),
        round(q),
        phi1,
        phi2
    ]))
}

fn transform(a: &Matrix) -> Result<Lab, String> {
    if a.rows() != 2 || a.cols() != 2 {
        return Err("transform takes a 2×2 matrix".to_string());
    }
    let base = [a.get(0, 0), a.get(0, 1), a.get(1, 0), a.get(1, 1)];
    let [p, q, r, s] = base;
    let g = linalg::transform_geometry(a).map_err(|e| e.to_string())?;
    let factors = linalg::svd(a).map_err(|e| e.to_string())?;
    let eigen = match &g.eigen {
        Eigen2::Complex { re, im } => format!(
            "λ = {} ± {}i: no real direction keeps its line, so A turns every vector.",
            num(*re),
            num(*im)
        ),
        Eigen2::Real { values, every_direction: true, .. } => {
            format!("Every direction keeps its line and is scaled by λ = {}.", num(values[0]))
        }
        Eigen2::Real { values, vectors, .. } => {
            let along: Vec<String> = vectors.iter().map(|v| format!("({}, {})", num(v[0]), num(v[1]))).collect();
            format!("λ = {} and {}; A keeps the lines along {}.", num(values[0]), num(values[1]), along.join(" and "))
        }
    };
    let area = format!("det A = ({})({}) − ({})({}) = {}", num(p), num(s), num(q), num(r), num(g.det));
    let mut steps = Vec::new();
    let mut say = |op: &str, why: String| {
        steps.push(StepTrace {
            step_index: steps.len(),
            operation: op.to_string(),
            explanation: why,
            matrix_snapshots: vec![linalg::NamedMatrix { name: "A".to_string(), matrix: a.clone() }],
            residual_error: factors.residual,
        });
    };
    say(
        "Read the columns",
        format!("e₁ lands on ({}, {}) and e₂ lands on ({}, {}).", num(p), num(r), num(q), num(s)),
    );
    say("Measure the area", format!("{area}, so every area is multiplied by {}.", num(g.area_scale)));
    say("Find the lines that stay", eigen);
    say(
        "Find the longest and shortest stretch",
        format!("σ₁ = {} and σ₂ = {}.", num(g.singular_values[0]), num(g.singular_values[1])),
    );

    let mut frames = Vec::with_capacity(OFFSETS.len().pow(4));
    for da in OFFSETS {
        for db in OFFSETS {
            for dc in OFFSETS {
                for dd in OFFSETS {
                    frames.push(frame([p + da, q + db, r + dc, s + dd])?);
                }
            }
        }
    }
    Ok(Lab {
        title: "A linear map of the plane".to_string(),
        derive: vec![
            "The columns of A are where the unit vectors e₁ and e₂ land.".to_string(),
            format!("Areas scale by |det A|. Here {area}."),
            "det A < 0 flips the plane; det A = 0 flattens it onto a line.".to_string(),
            "A direction that keeps its line satisfies Av = λv.".to_string(),
        ],
        steps,
        view: json!({ "kind": "grid", "base": flat2(a), "offsets": OFFSETS, "frames": frames }),
        ask: "What number is every area multiplied by?".to_string(),
        answer: g.area_scale,
        why: format!("{area}; the area scale is its size, {}.", num(g.area_scale)),
    })
}

fn decomposition(topic: &str, a: &Matrix) -> Result<Lab, String> {
    let fail = |e: linalg::LinalgError| e.to_string();
    Ok(match topic {
        "lu" => {
            let f = linalg::lu(a).map_err(fail)?;
            let lu = f.l.mul(&f.u).map_err(fail)?;
            let back = f.p.transpose().mul(&lu).map_err(fail)?;
            Lab {
                title: "LU decomposition".to_string(),
                derive: lines(&[
                    "Each elimination step subtracts a multiple of one row from a row below it.",
                    "Keeping the multipliers in L and the row order in P gives PA = LU.",
                    "Then det A is the product of the diagonal of U, with one sign change per swap.",
                ]),
                view: chain(&[("U", &f.u), ("L·U", &lu), ("Pᵀ·L·U = A", &back)]),
                ask: "What is det A?".to_string(),
                answer: f.det,
                why: format!("The diagonal of U with {} swap(s) gives det A = {}.", f.swaps, num(f.det)),
                steps: f.steps,
            }
        }
        "qr" => {
            let f = linalg::qr(a).map_err(fail)?;
            let qr = f.q.mul(&f.r).map_err(fail)?;
            Lab {
                title: "QR by Gram-Schmidt".to_string(),
                derive: lines(&[
                    "Take the columns of A one at a time.",
                    "Subtract each shadow (qᵢ·v)qᵢ on the directions already built, then scale to length 1.",
                    "The shadows and lengths fill R, so A = QR with QᵀQ = I.",
                ]),
                view: chain(&[("R", &f.r), ("Q·R = A", &qr)]),
                ask: "How long is the first column of A?".to_string(),
                answer: f.r.get(0, 0),
                why: format!("That length is r₁₁ = {}.", num(f.r.get(0, 0))),
                steps: f.steps,
            }
        }
        "eigen" => {
            let f = linalg::symmetric_eigen(a).map_err(fail)?;
            let n = f.values.len();
            let diagonal = (0..n * n).map(|i| if i / n == i % n { f.values[i / n] } else { 0.0 }).collect();
            let d = Matrix::new(n, n, diagonal).map_err(fail)?;
            let vt = f.vectors.transpose();
            let dvt = d.mul(&vt).map_err(fail)?;
            let back = f.vectors.mul(&dvt).map_err(fail)?;
            Lab {
                title: "Eigenvalues by Jacobi rotations".to_string(),
                derive: lines(&[
                    "A symmetric A has right-angled directions that it only stretches: Av = λv.",
                    "A rotation J in one plane can zero one off-diagonal entry of JᵀAJ.",
                    "Repeating this leaves A = V D Vᵀ.",
                ]),
                view: chain(&[("Vᵀ", &vt), ("D·Vᵀ", &dvt), ("V·D·Vᵀ = A", &back)]),
                ask: "What is the largest eigenvalue?".to_string(),
                answer: f.values[0],
                why: format!("The diagonal of D, largest first, starts at {}.", num(f.values[0])),
                steps: f.steps,
            }
        }
        "svd" => {
            let f = linalg::svd(a).map_err(fail)?;
            let n = f.sigma.len();
            let diagonal = (0..n * n).map(|i| if i / n == i % n { f.sigma[i / n] } else { 0.0 }).collect();
            let stretched = Matrix::new(n, n, diagonal).and_then(|s| s.mul(&f.vt)).map_err(fail)?;
            let back = f.u.mul(&stretched).map_err(fail)?;
            Lab {
                title: "Singular value decomposition".to_string(),
                derive: lines(&[
                    "AᵀA is symmetric, so some right-angled inputs stay right-angled after A.",
                    "The lengths of their images are the singular values σ.",
                    "So A = U Σ Vᵀ: rotate, stretch, rotate (or flip).",
                ]),
                view: chain(&[("Vᵀ", &f.vt), ("Σ·Vᵀ", &stretched), ("U·Σ·Vᵀ = A", &back)]),
                ask: "What is the most A stretches a unit vector?".to_string(),
                answer: f.sigma[0],
                why: format!("The largest singular value is σ₁ = {}.", num(f.sigma[0])),
                steps: f.steps,
            }
        }
        _ => {
            let f = linalg::cholesky(a).map_err(fail)?;
            let lt = f.l.transpose();
            let back = f.l.mul(&lt).map_err(fail)?;
            let det = (0..a.rows()).map(|i| f.l.get(i, i)).product::<f64>().powi(2);
            Lab {
                title: "Cholesky factorisation".to_string(),
                derive: lines(&[
                    "A symmetric positive definite matrix is a square: A = L Lᵀ.",
                    "Matching entries column by column gives L(j,j) = √(a(j,j) − Σ L(j,k)²).",
                    "A pivot that is not positive shows A is not positive definite.",
                ]),
                view: chain(&[("Lᵀ", &lt), ("L·Lᵀ = A", &back)]),
                ask: "What is det A?".to_string(),
                answer: det,
                why: format!("det A is the product of the diagonal of L, squared: {}.", num(det)),
                steps: f.steps,
            }
        }
    })
}

/// Words after `keyword` up to the next keyword, for `from A to B n 8 rule left`.
fn after<'a>(words: &[&'a str], keyword: &str) -> Option<&'a str> {
    words.iter().position(|w| w.eq_ignore_ascii_case(keyword)).and_then(|i| words.get(i + 1)).copied()
}

/// `EXPR from …` split into the expression and the words after `from`.
fn from_clause(rest: &str) -> Result<(&str, Vec<&str>), String> {
    let (expr, tail) = rest.split_once(" from ").ok_or("write EXPR from START")?;
    Ok((expr.trim(), tail.split_whitespace().collect()))
}

fn curve(expr: &str, lo: f64, hi: f64) -> Value {
    let pad = (hi - lo) * 0.08;
    let (lo, hi) = (lo - pad, hi + pad);
    let points = truth::numeric::sample_curve(expr, "x", lo, hi, 121).unwrap_or_default();
    json!(points.iter().filter(|p| p.y.abs() < 1e9).map(|p| [round(p.x), round(p.y)]).collect::<Vec<_>>())
}

fn riemann(rest: &str, antiderivative: Option<&str>) -> Result<Lab, String> {
    let (expr, words) = from_clause(rest)?;
    let a = scalar(words.first().ok_or("write from A to B")?)?;
    let b = scalar(after(&words, "to").ok_or("write from A to B")?)?;
    let rule = match after(&words, "rule") {
        Some(name) => Rule::parse(name).ok_or("rule is left, right, midpoint, trapezoid or simpson")?,
        None => Rule::Midpoint,
    };
    let n = match after(&words, "n") {
        Some(text) => text.parse::<usize>().map_err(|_| "n is a whole number".to_string())?,
        None => 8,
    };
    if n > MAX_STRIPS {
        return Err(format!("a lab uses at most n = {MAX_STRIPS}"));
    }
    let fail = |e: calc_lab::CalcError| e.to_string();
    let main = calc_lab::riemann(expr, a, b, n, rule).map_err(fail)?;
    let exact = antiderivative.map(|big| calc_lab::fundamental_theorem(expr, big, a, b)).transpose().map_err(fail)?;

    let mut stops: Vec<usize> = vec![1, 2, 3, 4, 6, 8, 12, 16, 24, 32, 48, MAX_STRIPS, n];
    stops.retain(|k| rule != Rule::Simpson || k % 2 == 0);
    stops.sort_unstable();
    stops.dedup();
    let frames: Vec<Value> = stops
        .iter()
        .filter_map(|&k| calc_lab::riemann(expr, a, b, k, rule).ok())
        .map(|r| {
            let strips: Vec<[f64; 5]> =
                r.strips.iter().map(|s| [s.x0, s.x1, s.y0, s.ym, s.y1].map(round)).collect();
            json!({ "n": r.n, "sum": round(r.sum), "error": round(r.error), "strips": strips })
        })
        .collect();
    let start = frames.iter().position(|f| f["n"] == json!(n)).unwrap_or(0);

    let height = match rule {
        Rule::Left => "Each strip is as tall as f at its left edge.",
        Rule::Right => "Each strip is as tall as f at its right edge.",
        Rule::Midpoint => "Each strip is as tall as f at its middle.",
        Rule::Trapezoid => "Each strip has a slanted top joining f at its two edges.",
        Rule::Simpson => "Each pair of strips is capped by the parabola through three points of f.",
    };
    let mut derive = vec![
        format!("Cut [{}, {}] into N strips of width h = (b − a)/N.", num(a), num(b)),
        height.to_string(),
        "The integral is the limit of the sum of the strips as h → 0.".to_string(),
    ];
    derive.push(match (antiderivative, exact) {
        (Some(big), Some(value)) => format!("F(x) = {big} has F′ = f, so the area is F(b) − F(a) = {}.", num(value)),
        _ => "If F′ = f, the area is F(b) − F(a).".to_string(),
    });
    let (lo, hi) = (a.min(b), a.max(b));
    Ok(Lab {
        title: format!("Area under {expr}"),
        derive,
        view: json!({
            "kind": "riemann", "rule": rule.name(), "curve": curve(expr, lo, hi), "frames": frames,
            "start": start, "reference": round(main.reference)
        }),
        ask: "What number do the sums approach?".to_string(),
        answer: main.reference,
        why: format!("Thinner strips close in on {}.", num(main.reference)),
        steps: main.steps,
    })
}

fn root(secant: bool, rest: &str) -> Result<Lab, String> {
    let (expr, words) = from_clause(rest)?;
    let x0 = scalar(words.first().ok_or("write from START")?)?;
    let x1 = if secant { Some(scalar(words.get(1).ok_or("secant needs two starts")?)?) } else { None };
    let solve = |start: f64| match x1 {
        Some(x1) => calc_lab::secant(expr, start, x1),
        None => calc_lab::newton(expr, start),
    };
    let main = solve(x0).map_err(|e| e.to_string())?;

    let mut starts = Vec::new();
    let mut runs = Vec::new();
    let (mut lo, mut hi) = (x0, x0);
    for step in -4..=4 {
        let start = x0 + f64::from(step) * 0.5;
        let Ok(trace) = solve(start) else { continue };
        let points: Vec<[f64; 4]> =
            trace.iterations.iter().take(16).map(|i| [i.x, i.fx, i.slope, i.next_x].map(round)).collect();
        starts.push(round(start));
        runs.push(json!({ "status": trace.status, "root": trace.root.map(round), "points": points }));
    }
    for i in &main.iterations {
        (lo, hi) = (lo.min(i.x).min(i.next_x), hi.max(i.x).max(i.next_x));
    }
    if let Some(x1) = x1 {
        (lo, hi) = (lo.min(x1), hi.max(x1));
    }
    // A run that shot far away must not flatten the part worth seeing.
    (lo, hi) = (lo.max(x0 - 8.0), hi.min(x0 + 8.0));
    if hi - lo < 2.0 {
        (lo, hi) = (lo - 1.0, hi + 1.0);
    }
    let at_start = truth::numeric::eval(expr, &[("x", x0)]).map_err(|e| e.to_string())?;
    let (ask, answer, why) = match main.root {
        Some(r) => ("Where does f cross zero?".to_string(), r, format!("The steps settle at x = {}.", num(r))),
        None => (
            format!("What is f at the start, x = {}?", num(x0)),
            at_start,
            format!("f({}) = {}; this start never settles on a root.", num(x0), num(at_start)),
        ),
    };
    let derive = if secant {
        lines(&[
            "The line through the last two points stands in for the tangent.",
            "Follow it to zero: x₂ = x₁ − f(x₁)(x₁ − x₀)/(f(x₁) − f(x₀)).",
            "Drop the oldest point and repeat.",
        ])
    } else {
        lines(&[
            "Near x, f(x + Δ) ≈ f(x) + f′(x)·Δ.",
            "Setting that to zero gives Δ = −f(x)/f′(x).",
            "Near a simple root the number of correct digits about doubles each step.",
        ])
    };
    Ok(Lab {
        title: format!("{} on {expr}", if secant { "The secant method" } else { "Newton's method" }),
        derive,
        view: json!({
            "kind": "root", "curve": curve(expr, lo, hi), "starts": starts, "runs": runs,
            "start": starts.iter().position(|s| *s == round(x0)).unwrap_or(0)
        }),
        ask,
        answer,
        why,
        steps: main.steps,
    })
}

fn descent(rest: &str) -> Result<Lab, String> {
    let (expr, words) = from_clause(rest)?;
    let x = scalar(words.first().ok_or("write from X Y")?)?;
    let y = scalar(words.get(1).ok_or("write from X Y")?)?;
    let lr = scalar(after(&words, "lr").ok_or("add lr STEP")?)?;
    let momentum = after(&words, "momentum").map(scalar).transpose()?.unwrap_or(0.0);
    let fail = |e: calc_lab::CalcError| e.to_string();
    let solve = |rate: f64| calc_lab::gradient_descent(expr, [x, y], rate, momentum, DESCENT_STEPS);
    let main = solve(lr).map_err(fail)?;

    // The window holds the written run and the point it heads for.
    let (mut xmin, mut xmax, mut ymin, mut ymax) = (x.min(0.0), x.max(0.0), y.min(0.0), y.max(0.0));
    if main.status != calc_lab::DescentStatus::Diverged {
        for p in &main.path {
            (xmin, xmax, ymin, ymax) = (xmin.min(p.x), xmax.max(p.x), ymin.min(p.y), ymax.max(p.y));
        }
    }
    let half = 0.65 * (xmax - xmin).max(ymax - ymin).max(2.0);
    let (cx, cy) = (0.5 * (xmin + xmax), 0.5 * (ymin + ymax));
    let field = truth::numeric::sample_2d_field(expr, "x", "y", (cx - half, cx + half), (cy - half, cy + half), 33, 33)
        .map_err(|e| e.to_string())?;

    let mut rates: Vec<f64> = [0.1, 0.25, 0.5, 0.75, 1.0, 1.5, 2.0, 3.0, 5.0, 10.0].map(|k| round(lr * k)).to_vec();
    rates.retain(|r| *r > 0.0 && *r <= 1000.0);
    let mut runs = Vec::new();
    let mut offered = Vec::new();
    for rate in rates {
        let Ok(trace) = solve(rate) else { continue };
        let path: Vec<[f64; 4]> = trace.path.iter().map(|p| [p.x, p.y, p.f, p.grad_norm].map(round)).collect();
        offered.push(rate);
        runs.push(json!({ "status": trace.status, "path": path }));
    }
    let last = main.path[main.path.len() - 1];
    let (ask, answer, why) = if main.status == calc_lab::DescentStatus::Converged {
        (
            "What is the lowest value of f it reaches?".to_string(),
            last.f,
            format!("It stops at ({}, {}), where f = {}.", num(last.x), num(last.y), num(last.f)),
        )
    } else {
        let first = main.path[0].grad_norm;
        ("How steep is f at the start, |∇f|?".to_string(), first, format!("|∇f| = {} at the start.", num(first)))
    };
    Ok(Lab {
        title: format!("Gradient descent on {expr}"),
        derive: lines(&[
            "∇f points uphill, so each step goes against it.",
            if momentum > 0.0 {
                "With momentum: v ← β·v − lr·∇f, then p ← p + v."
            } else {
                "Plain descent: p ← p − lr·∇f."
            },
            "Too large a step size overshoots the valley and runs away.",
        ]),
        view: json!({
            "kind": "descent",
            "x": [round(cx - half), round(cx + half)], "y": [round(cy - half), round(cy + half)],
            "side": field.nx, "z": field.values.iter().map(|v| v.map(round)).collect::<Vec<_>>(),
            "rates": offered, "runs": runs,
            "start": offered.iter().position(|r| *r == round(lr)).unwrap_or(0)
        }),
        ask,
        answer,
        why,
        steps: main.steps,
    })
}

fn build(topic: &str, rest: &str, antiderivative: Option<&str>) -> Result<Lab, String> {
    match topic {
        "transform" => matrix(rest).and_then(|a| transform(&a)),
        "lu" | "qr" | "eigen" | "svd" | "cholesky" => matrix(rest).and_then(|a| decomposition(topic, &a)),
        "riemann" => riemann(rest, antiderivative),
        "newton" => root(false, rest),
        "secant" => root(true, rest),
        _ => descent(rest),
    }
}

const TOPICS: [&str; 10] =
    ["transform", "lu", "qr", "eigen", "svd", "cholesky", "riemann", "newton", "secant", "descent"];

crate::form!(
    MathLab,
    FormCard {
        id: "math.lab",
        senses: Senses::VISUAL.and(Senses::INTERACTIVE),
        renderer: RendererKind::Kit,
        when_to_use: "Work a matrix factorisation, 2×2 map, Riemann sum, root finder or gradient descent step by step, all computed.",
        keywords: &[
            "matrix", "eigenvalue", "eigenvalues", "eigenvector", "decomposition", "determinant", "svd",
            "cholesky", "riemann", "integral", "newton", "gradient", "descent",
        ],
        syntax_hint: "transform|lu|qr|eigen|svd|cholesky 2 1; 1 2 · riemann EXPR from A to B n N rule left|right|midpoint|trapezoid|simpson (+ antiderivative F) · newton EXPR from X0 · secant EXPR from X0 X1 · descent EXPR from X Y lr L momentum M · title TEXT",
        example: "transform 2 1; 1 2",
    },
    fn compile_to_ir(&self, block: &Block<'_>, ir: &mut Ir) {
        let mut problem: Option<(u32, &str, &str)> = None;
        let (mut title, mut antiderivative) = (None, None);
        for (n, line) in block.lines() {
            let (word, rest) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
            let word = word.to_ascii_lowercase();
            if word == "title" {
                title = Some(rest.trim().trim_matches('"').chars().take(80).collect::<String>());
            } else if word == "antiderivative" {
                antiderivative = Some(rest.trim());
            } else if let Some(topic) = TOPICS.iter().find(|t| **t == word) {
                match problem {
                    None => problem = Some((n, topic, rest.trim())),
                    Some(_) => ir.warn(n, format!("Skipped \"{line}\". One lab per @math.lab block.")),
                }
            } else {
                ir.warn(n, format!("Skipped \"{line}\". A line starts with title or one of: {}.", TOPICS.join(", ")));
            }
        }
        let Some((n, topic, rest)) = problem else {
            return;
        };
        match build(topic, rest, antiderivative) {
            Ok(lab) => {
                let steps: Vec<StepTrace> = lab.steps;
                ir.push(Op::Embed {
                    id: ir.id("lab"),
                    tag: KitTag::DidactumMathLab,
                    json: json!({
                        "topic": topic,
                        "title": title.filter(|t| !t.is_empty()).unwrap_or(lab.title),
                        "derive": lab.derive,
                        "steps": steps,
                        "view": lab.view,
                        "check": {
                            "ask": lab.ask,
                            "answer": round(lab.answer),
                            "tolerance": round(0.01 + 0.001 * lab.answer.abs()),
                            "why": lab.why,
                        },
                    }),
                });
            }
            Err(message) => ir.error(n, format!("{topic}: {message}.")),
        }
    }
);
