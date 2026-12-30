//! Interval enclosures against exact integer arithmetic, which shares no code with them.

use num_bigint::BigInt;
use num_rational::BigRational as Q;
use num_traits::{One, Zero};
use truth::sym::{eval_ball, parse_expr, Ball, BallError, SymError};

fn q(x: f64) -> Q {
    Q::from_float(x).unwrap()
}

fn point(x: f64) -> Ball {
    Ball::point(x).unwrap()
}

fn ball(lo: f64, hi: f64) -> Ball {
    Ball::new(lo, hi).unwrap()
}

/// Repeatable floats in `[lo, hi)`.
fn samples(n: u64, lo: f64, hi: f64) -> impl Iterator<Item = f64> {
    let mut state = 0x9e37_79b9_7f4a_7c15u64;
    (0..n).map(move |_| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        lo + (hi - lo) * (state >> 11) as f64 / (1u64 << 53) as f64
    })
}

/// `x` in units of 2^-200, which holds every float used here exactly.
fn fixed(x: f64) -> BigInt {
    let scaled = q(x) * Q::from_integer(BigInt::one() << 200);
    assert!(scaled.is_integer(), "{x}");
    scaled.to_integer()
}

/// Bounds on the Taylor sum of `x^k/k!` over `k = first, first + step, …`, in units of 2^-200.
/// For `|x| ≤ 6` both the tail past 90 terms and the truncated divisions stay far below 2^-160.
fn taylor(x: f64, first: usize, step: usize, alternate: bool) -> (BigInt, BigInt) {
    let x = fixed(x);
    let (mut term, mut sum): (BigInt, BigInt) = (BigInt::one() << 200, BigInt::zero());
    for k in 0..90 {
        if k >= first && (k - first).is_multiple_of(step) {
            let minus = alternate && ((k - first) / step) % 2 == 1;
            sum += if minus { -&term } else { term.clone() };
        }
        term = ((term * &x) >> 200) / (k + 1);
    }
    let slack = BigInt::one() << 40;
    (&sum - &slack, sum + slack)
}

fn encloses(b: Ball, (lo, hi): (BigInt, BigInt), what: &str) {
    assert!(fixed(b.lo()) <= hi && lo <= fixed(b.hi()), "{what}: {b}");
    assert!(b.width() <= 2e-14 * b.magnitude().max(1.0), "{what} is too wide: {b}");
}

#[test]
fn arithmetic_contains_the_exact_result() {
    let xs: Vec<f64> = samples(60, -1e3, 1e3).chain([1e-300, -1e-160, 5e-324, 0.1, 3.0, 0.0]).collect();
    for (&x, &y) in xs.iter().zip(xs.iter().rev()).chain(xs.iter().zip(&xs[1..])) {
        let (a, b) = (point(x), point(y));
        assert!(a.add(b).unwrap().contains_rational(&(q(x) + q(y))), "{x} + {y}");
        assert!(a.sub(b).unwrap().contains_rational(&(q(x) - q(y))), "{x} - {y}");
        assert!(a.mul(b).unwrap().contains_rational(&(q(x) * q(y))), "{x} * {y}");
        if y != 0.0 {
            if let Ok(d) = a.div(b) {
                assert!(d.contains_rational(&(q(x) / q(y))), "{x} / {y}");
            }
        }
        assert!(a.powi(3).unwrap().contains_rational(&(q(x) * q(x) * q(x))), "{x}^3");
        let root = a.abs().sqrt().unwrap();
        assert!(q(root.lo()) * q(root.lo()) <= q(x.abs()) && q(x.abs()) <= q(root.hi()) * q(root.hi()), "√{x}");
    }
    // Rounding that is known to be exact costs no width; rounding that is not must cost some.
    assert_eq!(point(0.5).add(point(0.25)).unwrap(), point(0.75));
    assert_eq!(point(2.25).sqrt().unwrap(), point(1.5));
    assert!(!point(0.1).add(point(0.2)).unwrap().is_point());
    let third = Ball::from_rational(&Q::new(1.into(), 3.into())).unwrap();
    assert!(third.contains_rational(&Q::new(1.into(), 3.into())) && third.width() < 1e-16);
}

#[test]
fn elementary_functions_contain_the_exact_result() {
    for x in samples(40, -6.0, 6.0).chain([1e-9, -1e-9, 0.5, 1.0, -3.0, std::f64::consts::PI]) {
        let b = point(x);
        encloses(b.exp().unwrap(), taylor(x, 0, 1, false), &format!("exp {x}"));
        encloses(b.sin().unwrap(), taylor(x, 1, 2, true), &format!("sin {x}"));
        encloses(b.cos().unwrap(), taylor(x, 0, 2, true), &format!("cos {x}"));

        // Inverse functions: mapping the ends forward exactly must land on either side of x.
        let size = x.abs();
        let ln = point(size).ln().unwrap();
        if ln.lo() > -6.0 {
            let (below, above) = (taylor(ln.lo(), 0, 1, false).0, taylor(ln.hi(), 0, 1, false).1);
            assert!(below <= fixed(size) && fixed(size) <= above, "ln {size}: {ln}");
        }
        let atan = b.atan().unwrap().abs();
        let (sin, cos) = (|t| taylor(t, 1, 2, true), |t| taylor(t, 0, 2, true));
        assert!(sin(atan.lo()).0 << 200 <= fixed(size) * cos(atan.lo()).1, "atan {size}: {atan}");
        assert!(sin(atan.hi()).1 << 200 >= fixed(size) * cos(atan.hi()).0, "atan {size}: {atan}");
        let unit = x / 6.0;
        let asin = point(unit).asin().unwrap();
        assert!(sin(asin.lo()).0 <= fixed(unit) && fixed(unit) <= sin(asin.hi()).1, "asin {unit}");
        assert!(ln.width() < 1e-14 && atan.width() < 1e-14 && asin.width() < 1e-14);
    }
    // Far from zero, where argument reduction does the work.
    for x in samples(40, -7e5, 7e5) {
        let (s, c) = (point(x).sin().unwrap(), point(x).cos().unwrap());
        assert!(s.powi(2).unwrap().add(c.powi(2).unwrap()).unwrap().contains(1.0), "{x}");
        let double = s.mul(c).unwrap().mul(point(2.0)).unwrap();
        assert!(point(2.0 * x).sin().unwrap().overlaps(double) && s.width() < 1e-9, "{x}");
    }
    for x in samples(20, -700.0, 700.0) {
        let half = point(x / 2.0).exp().unwrap();
        let whole = point(x).exp().unwrap();
        assert!(whole.overlaps(half.mul(half).unwrap()) && whole.ln().unwrap().contains(x), "{x}");
    }
    let sum = |a: &str, b: &str| {
        let e = parse_expr(&format!("{a} - ({b})")).unwrap();
        eval_ball(&e, &[]).unwrap()
    };
    assert!(sum("pi", "16*atan(1/5) - 4*atan(1/239)").contains(0.0));
    assert!(point(1e300).sin().unwrap().contains_ball(ball(-1.0, 1.0)), "an unreduced angle claims nothing");
}

#[test]
fn intervals_contain_every_image() {
    let functions: [(&str, f64, f64); 12] = [
        ("x^2", -2.0, 3.0),
        ("x^3 - x", -2.0, 2.0),
        ("sin(x)", -9.0, 9.0),
        ("cos(3x)", -9.0, 9.0),
        ("exp(x)/x", 0.1, 4.0),
        ("ln(x)", 0.01, 9.0),
        ("sqrt(x)*x", 0.0, 9.0),
        ("x^(2/3)", 0.0, 9.0),
        ("tan(x)", -1.5, 1.5),
        ("abs(x - 1)", -3.0, 3.0),
        ("asin(x)*acos(x)", -1.0, 1.0),
        ("2^x - atan(x)", -5.0, 5.0),
    ];
    for (source, lo, hi) in functions {
        let e = parse_expr(source).unwrap();
        for (a, b) in samples(12, lo, hi).zip(samples(24, lo, hi).skip(12)) {
            let (a, b) = (a.min(b), a.max(b));
            let whole = eval_ball(&e, &[("x", ball(a, b))]).unwrap();
            for t in [0.0, 0.1, 0.37, 0.5, 0.8, 1.0] {
                let at = eval_ball(&e, &[("x", point((a + (b - a) * t).min(b)))]).unwrap();
                assert!(whole.overlaps(at) && whole.lo() <= at.hi() && at.lo() <= whole.hi(), "{source} [{a}, {b}]");
                assert!(at.midpoint() >= whole.lo() - at.radius() && at.midpoint() <= whole.hi() + at.radius());
            }
        }
    }
    assert_eq!(ball(-1.0, 2.0).powi(2).unwrap(), ball(0.0, 4.0));
    let everything = ball(-f64::MAX, f64::MAX);
    assert_eq!((everything.sin(), everything.cos()), (Ok(ball(-1.0, 1.0)), Ok(ball(-1.0, 1.0))));
    let hump = ball(1.0, 2.0).sin().unwrap();
    assert!(hump.hi() == 1.0 && hump.lo() < 0.8415 && hump.lo() > 0.8414, "the crest lies inside: {hump}");
}

#[test]
fn undefined_and_overflowing_results_are_errors() {
    let zero = ball(-1.0, 1.0);
    assert_eq!(Ball::ONE.div(zero), Err(BallError::DivisionByZero));
    assert_eq!(zero.recip(), Err(BallError::DivisionByZero));
    assert_eq!(ball(0.0, 1.0).powi(-2), Err(BallError::DivisionByZero));
    assert_eq!(ball(1.0, 2.0).tan(), Err(BallError::DivisionByZero), "the pole at π/2");
    for undefined in [zero.sqrt(), zero.ln(), Ball::ZERO.ln(), ball(0.0, 1.1).asin(), ball(-2.0, 0.0).acos()] {
        assert!(matches!(undefined, Err(BallError::Domain(_))));
    }
    assert_eq!(point(1e308).add(point(1e308)), Err(BallError::Overflow));
    assert_eq!(point(1e200).mul(point(1e200)), Err(BallError::Overflow));
    assert_eq!(point(710.0).exp(), Err(BallError::Overflow));
    let tiny = point(-800.0).exp().unwrap();
    assert!(tiny.lo() == 0.0 && tiny.hi() > 0.0 && tiny.hi() < 1e-300);
    assert_eq!((Ball::new(1.0, 0.0), Ball::point(f64::NAN), Ball::new(0.0, f64::INFINITY)), (None, None, None));

    let at = |s: &str| eval_ball(&parse_expr(s).unwrap(), &[("x", point(0.0))]);
    assert_eq!(at("1/x"), Err(SymError::Ball(BallError::DivisionByZero)));
    assert_eq!(at("y"), Err(SymError::Unbound("y".into())));
    assert_eq!(at("i*x"), Err(SymError::NotReal));
}
