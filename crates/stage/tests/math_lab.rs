use stage::ir::KitTag;
use stage::{Op, Severity, Session};

/// The lab's payload, or what the author was told instead.
fn lab(problem: &str) -> Result<serde_json::Value, String> {
    let mut s = Session::new("lab");
    s.feed(&format!("@math.lab\n{problem}\n@end\n"));
    s.finish();
    if let Some(f) = s.findings().iter().find(|f| f.severity == Severity::Error) {
        return Err(f.message.clone());
    }
    s.scene()
        .iter()
        .find_map(|(_, op)| match op {
            Op::Embed { tag: KitTag::DidactumMathLab, json, .. } => Some(json.clone()),
            _ => None,
        })
        .ok_or_else(|| "no lab".to_string())
}

#[test]
fn every_problem_line_becomes_a_computed_lab_and_bad_input_is_refused() {
    // (problem line, the answer the learner is checked against)
    for (problem, answer) in [
        ("transform 2 1; 1 2", 3.0),
        ("lu 4 3; 6 3", -6.0),
        ("qr 3 1; 4 2", 5.0),
        ("eigen 2 1 0; 1 2 1; 0 1 2", 2.0 + 2.0_f64.sqrt()),
        ("svd 3 0; 0 -2", 3.0),
        ("cholesky [[4, 2], [2, 3]]", 8.0),
        ("riemann x^2 from 0 to 2 n 8 rule left\nantiderivative x^3/3", 8.0 / 3.0),
        ("newton x^2 - 2 from 1", 2.0_f64.sqrt()),
        ("secant x^2 - 2 from 1 2", 2.0_f64.sqrt()),
        ("descent (x-1)^2 + 3*(y+1)^2 + 2 from -2 1.5 lr 0.15", 2.0),
    ] {
        let value = lab(problem).unwrap_or_else(|e| panic!("{problem}: {e}"));
        let got = value["check"]["answer"].as_f64().unwrap();
        assert!((got - answer).abs() < 1e-4, "{problem}: {got} != {answer}");
        assert!(!value["steps"].as_array().unwrap().is_empty(), "{problem}: no steps");
        assert!(value.to_string().len() < 90_000, "{problem}: {} bytes", value.to_string().len());
    }
    for problem in [
        "cholesky 1 2; 2 1",
        "eigen 1 2; 3 4",
        "svd 1 2 3 4",
        "lu 1 1 1 1 1; 1 1 1 1 1; 1 1 1 1 1; 1 1 1 1 1; 1 1 1 1 1",
        "transform 1/0 1; 1 1",
        "riemann 1/x from -1 to 1",
        "riemann x from 0 to 1 n 9999",
        "newton y + 1 from 0",
        "descent x^2 + y^2 from 1 1",
    ] {
        assert!(lab(problem).is_err(), "{problem} should be refused");
    }
}
