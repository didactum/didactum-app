//! The symbolic algebra and the calculus labs built on it.

use truth::calc_lab::{
    check_antiderivative, check_step, exact_derivative, exact_integral, fundamental_theorem, gradient_descent, newton,
    CalcError, RootStatus,
};
use truth::sym::{
    diff, equivalent, eval_ball, integrate, nth_diff, parse_equation, parse_expr, simplify, solve, solve_equation,
    verify_antiderivative, Ball, BallError, Equivalence, Expr, Solutions, SymError,
};

fn p(source: &str) -> Expr {
    parse_expr(source).unwrap_or_else(|e| panic!("{source}: {e}"))
}

fn same(a: &str, b: &str) -> Equivalence {
    equivalent(&p(a), &p(b))
}

fn proved(a: &str, b: &str) {
    assert_eq!(same(a, b), Equivalence::Proved, "{a} = {b}");
}

fn value(e: &Expr, x: f64) -> f64 {
    eval_ball(e, &[("x", Ball::point(x).unwrap())]).unwrap().midpoint()
}

#[test]
fn textbook_and_latex_notation_mean_the_same() {
    for (written, meant) in [
        ("2x(x+1)", "2*x*(x+1)"),
        ("3 sin 2x", "3*sin(2*x)"),
        ("sin^2(x)", "(sin(x))^2"),
        ("-x^2", "-(x^2)"),
        ("2^3^2", "2^9"),
        ("x y / 2", "(x*y)/2"),
        ("|x - 1|", "abs(x-1)"),
        ("1.25x", "5*x/4"),
        (r"\frac{1}{2} x^{10}", "x^10/2"),
        (r"\frac{x+1}{x-1}", "(x+1)/(x-1)"),
        (r"\sqrt[3]{x} \cdot \sqrt{2}", "x^(1/3)*2^(1/2)"),
        (r"\left(\sin x\right)^2 + \cos^{2} x", "(sin(x))^2 + (cos(x))^2"),
        (r"\left|2x + \left|x\right|\right|", "abs(2*x + abs(x))"),
        (r"\log_{2} x", "ln(x)/ln(2)"),
        (r"e^{-x} \ln\left(x\right)", "exp(-x)*ln(x)"),
        (r"\pi r^2", "pi*r*r"),
    ] {
        assert_eq!(simplify(&p(written)), simplify(&p(meant)), "{written}");
    }
    let (lhs, rhs) = parse_equation("x^2 = 2x").unwrap();
    assert_eq!((lhs, rhs), (p("x^2"), p("2x")));
    for broken in ["", "2 +", "(x", "x)", r"\frac{1}", "sin", "1..2", "x = 2", &"(".repeat(10_000)] {
        assert!(parse_expr(broken).is_err(), "{broken:.20}");
    }
}

#[test]
fn simplified_forms_are_canonical_and_read_back() {
    for (source, wanted) in [
        ("x + x", "2*x"),
        ("0.1 + 0.2 - 0.3", "0"),
        ("(x^2 - 1)/(x - 1)", "x + 1"),
        ("(x^3 - y^3)/(x - y)", "x*y + x^2 + y^2"),
        ("1/(x-1) - 1/(x+1)", "2/(x^2 - 1)"),
        ("sin(x)^2 + cos(x)^2", "1"),
        ("sqrt(12)", "2*sqrt(3)"),
        ("8^(2/3)", "4"),
        ("sqrt(x^2)", "abs(x)"),
        ("e^(2 ln x)", "x^2"),
        ("cos(pi/3)", "1/2"),
        ("sin(-x)", "-sin(x)"),
    ] {
        assert_eq!(simplify(&p(source)), simplify(&p(wanted)), "{source}");
        assert_eq!(simplify(&p(source)).to_string(), p(wanted).to_string(), "{source}");
    }
    // Each of these once came back in a different form, or never came back.
    for source in [
        "(4/(3x))^(e + 1/3)",
        "pi^x*sqrt(2pi)/(1/2)^(3/2)",
        "tan(-atan(3))*(x + sqrt(4pi*x/3))",
        "tan(pi + asin(x))",
        "abs(-pi - 1/x^2)",
        "((2x - 1/2)*x^2)^(3/2)^(2/3)",
        "1 - 1/(x*sin(pi))",
        "abs(x + e)*(1*x*x)^3/(x + x + pi)^2 + (-x)^(atan(x) + 2^e + ln(2)) + exp(-3/2)",
        "((-x*x)/acos(acos(-1/2)))*((pi/(x + e + pi))*(2*(pi + pi + 2))*(pi^e*(pi*(-3/2))))/(pi*x*x/(pi*pi))^2",
    ] {
        let once = simplify(&p(source));
        assert_eq!(simplify(&once), once, "{source}");
        assert_eq!(simplify(&p(&once.to_string())), once, "{once}");
        assert_eq!(simplify(&p(&once.to_latex())), once, "{}", once.to_latex());
    }
}

#[test]
fn operand_order_does_not_change_the_canonical_string() {
    for spellings in [
        &["x + 1", "1 + x"][..],
        &["a*b", "b*a", "b \\cdot a"],
        &["c + a*b + sin(y + x)", "sin(x + y) + b*a + c"],
        &["(y + 2)*(x + 1)", "(1 + x)*(2 + y)"],
        &["x - y", "-y + x"],
    ] {
        let canonical = p(spellings[0]).to_canonical_string();
        for spelling in spellings {
            assert_eq!(p(spelling).to_canonical_string(), canonical, "{spelling}");
        }
        assert_eq!(p(&canonical).to_canonical_string(), canonical, "reads back as itself");
    }
    for (left, right) in [("x - y", "y - x"), ("a / b", "b / a"), ("(a - b) - c", "a - (b - c)")] {
        assert_ne!(p(left).to_canonical_string(), p(right).to_canonical_string(), "{left}");
    }
}

#[test]
fn simplifying_keeps_what_is_undefined_or_unsigned() {
    // 0^x is a value for positive x; only 0 to a negative power swallows what it meets.
    let shown = |s: &str| simplify(&p(s)).to_string();
    assert_eq!((shown("0^x + 1"), shown("5*0^x")), ("1 + 0^x".into(), "5*0^x".into()));
    assert_eq!(diff(&p("0^x + x"), "x").unwrap(), p("1"));
    assert_eq!((shown("abs(x^n)"), shown("abs(sqrt(1 - pi))")), ("abs(x^n)".into(), "abs(sqrt(1 - pi))".into()));
    assert_eq!((shown("abs(x^(3/2))"), shown("abs(x^4)")), ("x^(3/2)".into(), "x^4".into()));

    // The logarithm of a negative number is no real number, before and after.
    for log in ["ln(-1)", "ln(-e)", "ln(-e^x)", "ln(-x^2 - 1)", "ln(-2) - ln(2)", "ln(-x) - ln(x)", "ln(-3x^2 - 6) + x"] {
        for x in [-2.5, 0.75, 3.0] {
            let at = eval_ball(&simplify(&p(log)), &[("x", Ball::point(x).unwrap())]);
            assert!(matches!(at, Err(SymError::Ball(BallError::Domain(_)))), "{log} became {}", simplify(&p(log)));
        }
    }
    assert_eq!((shown("ln(6) - ln(2)"), shown("ln(x^2 + 2x + 1)")), ("ln(3)".into(), "2*ln(abs(x + 1))".into()));
}

#[test]
fn identities_are_proved_and_near_misses_refuted() {
    for (a, b) in [
        ("sin(2x)", "2 sin(x) cos(x)"),
        ("cos(3x)", "4cos(x)^3 - 3cos(x)"),
        ("sin(x + y)", "sin(x)cos(y) + cos(x)sin(y)"),
        ("tan(x)^2 + 1", "1/cos(x)^2"),
        ("(1 - cos(x))/sin(x)", "sin(x)/(1 + cos(x))"),
        ("ln(x^2 y)", "2 ln(x) + ln(y)"),
        ("ln(3x + 3)", "ln(3) + ln(x + 1)"),
        ("log_{2}(8x)", "3 + ln(x)/ln(2)"),
        ("(e^x + e^(-x))^2 - (e^x - e^(-x))^2", "4"),
        ("asin(x) + acos(x)", "pi/2"),
        ("sqrt(5 + 2sqrt(6))", "sqrt(2) + sqrt(3)"),
        ("1/(sqrt(x+1) + sqrt(x))", "sqrt(x+1) - sqrt(x)"),
        ("(x + y)^5 - (x - y)^5", "10x^4 y + 20x^2 y^3 + 2y^5"),
    ] {
        proved(a, b);
    }
    for (a, b) in [
        ("(x + 1)^2", "x^2 + 1"),
        ("x^2", "x^2 + 0.00000000000000000001"),
        ("sqrt(x^2)", "x"),
        ("sin(2x)", "2 sin(x)"),
        ("ln(x + y)", "ln(x) + ln(y)"),
        ("ln(x^2)", "ln(x)^2"),
    ] {
        assert!(same(a, b).is_refuted(), "{a} is not {b}");
    }
    assert_eq!(same("ln(x - x)", "ln(x - x)"), Equivalence::Undecided, "nothing to compare where nothing is defined");
}

#[test]
fn derivatives_match_the_rules_of_calculus() {
    for (f, slope) in [
        ("x^3 - 2x", "3x^2 - 2"),
        ("x^2 sin(x)", "2x sin(x) + x^2 cos(x)"),
        ("(x + 1)/(x - 1)", "-2/(x - 1)^2"),
        ("e^(x^2)", "2x e^(x^2)"),
        ("ln(cos(x))", "-tan(x)"),
        ("atan(sqrt(x))", "1/(2 sqrt(x) (1 + x))"),
        ("asin(x/2)", "1/sqrt(4 - x^2)"),
        ("x^x", "x^x (ln(x) + 1)"),
        ("|x|", "x/|x|"),
        ("a x^2 + b", "2 a x"),
    ] {
        assert_eq!(equivalent(&diff(&p(f), "x").unwrap(), &p(slope)), Equivalence::Proved, "{f}");
    }
    // Without a cap on polynomial work this one runs for over a minute.
    let tangled = p("atan((x/e)*(pi/e)*(x + x + 2))/ln(x*x - 1 + pi^e)");
    assert!(verify_antiderivative(&diff(&tangled, "x").unwrap(), &tangled, "x").unwrap().verdict.holds());
    assert_eq!(nth_diff(&p("x^5"), "x", 3).unwrap(), simplify(&p("60x^2")));
    proved(&nth_diff(&p("sin(2x)"), "x", 4).unwrap().to_string(), "16 sin(2x)");
}

#[test]
fn every_integral_differentiates_back() {
    for f in [
        "3x^2 + 2x + 1",
        "1/x",
        "x e^x",
        "x^2 sin(x)",
        "e^x cos(x)",
        "ln(x)",
        "x^2 atan(x)",
        "ln(x^2 + 1)",
        "1/(x^2 + 4)",
        "(x + 3)/(x^2 - 1)",
        "1/(x^3 + 1)",
        "x/(x^2 + 1)^2",
        "sin(x)^2 cos(x)^3",
        "tan(x)",
        "1/(2 + cos(x))",
        "x sqrt(x + 1)",
        "sqrt(4 - x^2)",
        "2x e^(x^2)",
        "ln(3x + 3)(3x + 1)",
        "a x + b",
        "1/(x^2 + 2a x + a^2)",
        "x/(x^2 + 2a x + a^2)^2",
        "1/(x^2 - a^2)",
        "(x + 1)/(x^2 - a^2)^2",
    ] {
        let f = p(f);
        let big = integrate(&f, "x").unwrap_or_else(|e| panic!("∫ {f}: {e}"));
        assert!(verify_antiderivative(&f, &big, "x").unwrap().is_proved(), "∫ {f} = {big}");
    }
    for f in ["e^(-x^2)", "sin(x)/x", "x^x", "1/ln(x)", "1/sqrt(-x^2 - 1)", "(-x^2 - a^2)^(-3/2)", "ln(-1)"] {
        assert!(matches!(integrate(&p(f), "x"), Err(SymError::NoClosedForm(_))), "{f} has no elementary integral");
    }
    let wrong = verify_antiderivative(&p("x cos(x)"), &p("x sin(x)"), "x").unwrap();
    assert!(wrong.verdict.is_refuted() && !wrong.is_proved());
    let integral = |f: &str| integrate(&p(f), "x").unwrap();
    assert_eq!(integral("1/(x^2 + 2a x + a^2)"), simplify(&p("-1/(x + a)")));
    proved(&integral("1/(x^2 - a^2)").to_string(), "ln|(x - a)/(x + a)|/(2a)");
}

#[test]
fn solutions_are_exact_and_complete() {
    let roots = |equation: &str| {
        let (lhs, rhs) = parse_equation(equation).unwrap();
        let found = solve_equation(&lhs, &rhs, "x").unwrap_or_else(|e| panic!("{equation}: {e}"));
        found.roots().iter().map(|r| (r.value.to_string(), r.multiplicity)).collect::<Vec<_>>()
    };
    for (equation, wanted) in [
        ("3x + 4 = 10", vec![("2", 1)]),
        ("x^2 - 5x + 6 = 0", vec![("2", 1), ("3", 1)]),
        ("x^2 = 2", vec![("-sqrt(2)", 1), ("sqrt(2)", 1)]),
        ("(x - 1)^2 (x + 2)^3 = 0", vec![("-2", 3), ("1", 2)]),
        ("x^3 - 6x^2 + 11x - 6 = 0", vec![("1", 1), ("2", 1), ("3", 1)]),
        ("(x^2 - 1)/(x - 1) = 0", vec![("-1", 1)]),
        ("sqrt(x + 2) = x", vec![("2", 1)]),
        ("|x - 1| = 3", vec![("-2", 1), ("4", 1)]),
        ("2^x = 8", vec![("3", 1)]),
        ("e^(2x) - 3e^x + 2 = 0", vec![("0", 1), ("ln(2)", 1)]),
        ("sqrt(x) = -1", vec![]),
    ] {
        let mut wanted: Vec<_> = wanted.into_iter().map(|(v, m)| (v.to_string(), m)).collect();
        let mut found = roots(equation);
        wanted.sort();
        found.sort();
        assert_eq!(found, wanted, "{equation}");
    }

    let symbolic = solve(&p("a x^2 + b x + c"), "x").unwrap();
    assert_eq!(symbolic.roots().len(), 2);
    for r in symbolic.roots() {
        let back = p("a x^2 + b x + c").substitute("x", &r.value);
        assert_eq!(equivalent(&back, &p("0")), Equivalence::Proved, "{}", r.value);
    }
    let complex = solve(&p("x^2 + x + 1"), "x").unwrap();
    assert_eq!(complex.roots().len(), 2);
    assert!(complex.roots().iter().all(|r| eval_ball(&r.value, &[]).is_err()), "both roots leave the real line");
    let shifted = solve(&p("x^2 + a^2 + 1"), "x").unwrap();
    let shifted: Vec<String> = shifted.roots().iter().map(|r| r.value.to_string()).collect();
    assert_eq!(shifted, ["-i*sqrt(a^2 + 1)", "i*sqrt(a^2 + 1)"]);

    let waves = solve(&p("sin(2x) - 1/2"), "x").unwrap();
    assert!(!waves.roots().is_empty());
    for r in waves.roots() {
        let turn = value(r.period.as_ref().expect("a repeating root"), 0.0);
        for k in [-3.0, 0.0, 5.0] {
            assert!(((2.0 * (value(&r.value, 0.0) + k * turn)).sin() - 0.5).abs() < 1e-12, "{}", r.value);
        }
    }
    // Half of sin(x) = 0 lies where ln(x) is undefined, so no periodic family is an answer.
    assert!(matches!(solve(&p("sin(x) ln(x)"), "x"), Err(SymError::Unsolved(_))));
    // A family is a solution for every integer or not at all. √x stops at zero, and 29·2π is where
    // sin(x/29) first vanishes again.
    for broken in ["sin(x)/cos(sqrt(x))", "sin(x)/sin(x/29)", "sin(x + sqrt(x) - sqrt(x))", "sin(x) cos(x^2)"] {
        assert!(matches!(solve(&p(broken), "x"), Err(SymError::Unsolved(_))), "{broken}");
    }
    let families = |s: &str| {
        let found = solve(&p(s), "x").unwrap();
        let shown = |r: &truth::sym::Root| format!("{} + {}k", r.value, r.period.as_ref().unwrap());
        found.roots().iter().map(shown).collect::<Vec<_>>()
    };
    assert_eq!(families("sin(x) + cos(x)"), ["-pi/4 + pik"]);
    assert_eq!(families("sin(x)/sin(x/3)"), ["pi + 6*pik", "2*pi + 6*pik", "4*pi + 6*pik", "5*pi + 6*pik"]);
    // The quotient under the bar would cancel to 1, but it has no value where cos(x) = 0.
    assert_eq!(solve(&p("cos(x)/(tan(x)/tan(x))"), "x").unwrap(), Solutions::Roots(Vec::new()));
    // Every x ≥ 0 solves this one, which no list of roots says.
    assert!(matches!(solve(&p("|x| - x"), "x"), Err(SymError::Unsolved(_))));
    assert_eq!(solve(&p("2(x + 1) - 2x - 2"), "x").unwrap(), Solutions::All);
    assert!(matches!(solve(&p("x^5 - x - 1"), "x"), Err(SymError::Unsolved(_))));
}

#[test]
fn labs_answer_exactly() {
    let slope = exact_derivative("x^2 e^x").unwrap();
    proved(&slope.plain, "x e^x (x + 2)");
    proved(&slope.latex, &slope.plain);
    assert!(check_antiderivative("cos(x)", "sin(x) + 7").unwrap().is_proved());
    assert!(check_step("(x+1)^2", "x^2 + 2x + 1").unwrap().is_proved());
    assert!(check_step("(x+1)^2", "x^2 + 1").unwrap().is_refuted());

    let third = exact_integral("x^2", 0.0, 1.0).unwrap();
    assert!(third.lo <= 1.0 / 3.0 && 1.0 / 3.0 <= third.hi && third.hi - third.lo < 1e-14);
    assert!(matches!(exact_integral("1/x^2", -1.0, 2.0), Err(CalcError::Broken(_))));
    let refused = |f: &str| match exact_integral(f, -1.0, 1.0) {
        Err(CalcError::Symbolic(e)) => e,
        other => panic!("∫ {f}: {other:?}"),
    };
    assert_eq!(refused("a*x"), SymError::Unbound("a".into()));
    assert_eq!(refused("i*x"), SymError::NotReal);
    for undefined in ["ln(-1)", "sqrt(x)", "sqrt(-x^2 - 1)"] {
        assert!(matches!(refused(undefined), SymError::Ball(BallError::Domain(_))), "{undefined}");
    }
    assert!(exact_integral("i*i*x", 0.0, 1.0).is_ok(), "i² is real");

    // -1/x differentiates to 1/x², yet jumps at 0: it says nothing about the area across it.
    assert!(matches!(fundamental_theorem("1/x^2", "-1/x", -1.0, 2.0), Err(CalcError::Broken(_))));
    assert!((fundamental_theorem("1/sqrt(x)", "2*sqrt(x)", 1.0, 4.0).unwrap() - 2.0).abs() < 1e-12);
    // Too small for a tolerance, and zero at every evenly spaced sample.
    for wrong in ["x^3/3 + 1e-8*x", "x^3/3 + 0.00000001*x", "x^3/3 + sin(17*pi*x)"] {
        assert!(matches!(fundamental_theorem("x^2", wrong, 0.0, 1.0), Err(CalcError::NotAntiderivative(_))), "{wrong}");
    }
    // x and |x| part ways only below zero.
    assert!((fundamental_theorem("abs(x)", "x^2/2", 0.0, 1.0).unwrap() - 0.5).abs() < 1e-15);
    assert!(matches!(fundamental_theorem("abs(x)", "x^2/2", -1.0, 1.0), Err(CalcError::NotAntiderivative(_))));

    let root = newton("x^3 - 2", 1.0).unwrap();
    assert_eq!(root.status, RootStatus::Converged);
    assert!((root.root.unwrap() - 2f64.cbrt()).abs() < 1e-12);
    // The numeric engine reads -x^2 as (-x)^2; its slope has to follow the curve it draws.
    let downhill = gradient_descent("-x^2 + y^2", [1.0, 1.0], 0.1, 0.0, 50).unwrap();
    assert!(downhill.path.last().unwrap().x.abs() < 1e-3);
}
