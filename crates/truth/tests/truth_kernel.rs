use std::f64::consts::{PI, TAU};
use truth::{
    balance_equation, check_dimension_match, classify_line, convert_quantity, diff, eval,
    eval_simplify, expand, factor, find_extrema, find_roots, find_steepest_points, parse_formula,
    parse_quantity, parse_smiles_formula, sample_2d_field, sample_curve, taylor, to_latex, vars,
    verify_batch, verify_charge_conservation, verify_derivation_step, verify_energy_conservation,
    verify_equation_balance, verify_equation_units, verify_equivalence, verify_formula_match,
    verify_math_lie, verify_momentum_conservation, verify_vector_momentum_conservation,
    DefaultTruthKernel, Dim, ExtremumKind, NumericEngine, SymbolicEngine, TruthClass, TruthVerdict,
    Value, DEPICTION_2D_NOTE,
};

// =========================================================================
// 1. Symbolic CAS & Trait Isolation
// =========================================================================

#[test]
fn cas_core_operations_and_trait_isolation() {
    let kernel = DefaultTruthKernel::new();
    let sym: &dyn SymbolicEngine = &kernel.cas;
    let num: &dyn NumericEngine = &kernel.numeric;

    let expanded = sym.expand("(x + 1)^3 - x^3 - 1").unwrap();
    assert!(
        verify_equivalence(&expanded.plain, "3*x^2 + 3*x").is_verified(),
        "unexpected expand: {}",
        expanded.plain
    );

    let factored = sym.factor("3*x^2 + 3*x").unwrap();
    assert!(
        verify_equivalence(&factored.plain, "3*x*(x + 1)").is_verified(),
        "unexpected factor: {}",
        factored.plain
    );

    let deriv = sym.diff("sin(x^2) + x^3", "x").unwrap();
    assert!(
        verify_equivalence(&deriv.plain, "2*x*cos(x^2) + 3*x^2").is_verified(),
        "unexpected diff: {}",
        deriv.plain
    );
    assert!(!deriv.latex.is_empty());

    let series = sym.taylor("sin(x)", "x", 0, 5).unwrap();
    assert!(
        verify_equivalence(&series.plain, "x - x^3/6 + x^5/120").is_verified(),
        "unexpected taylor: {}",
        series.plain
    );

    let simp = eval_simplify("1/2 + 1/3").unwrap();
    assert_eq!(simp.exact_rational, Some((5, 6)));
    assert_eq!(simp.plain, "5/6");

    let tex = to_latex("(x + 1)^2 / 2").unwrap();
    assert!(tex.contains("x"));

    // Trait-isolated numeric check
    let discovered = num.vars("sin(k * x - w * t) + 0.5 * x^2").unwrap();
    assert_eq!(discovered, vec!["k", "t", "w", "x"]);
    let val = num
        .eval("2*x + 3", &[("x", 4.0)])
        .expect("numeric eval via trait");
    assert!((val - 11.0).abs() < 1e-12);
}

#[test]
fn cas_equivalence_exact_and_transcendental() {
    // Polynomial / rational exact
    assert!(verify_equivalence("(x + 2)*(x - 2)", "x^2 - 4").is_verified());
    assert!(verify_equivalence("(x^2 - 1)/(x - 1)", "x + 1").is_verified());
    assert!(verify_equivalence("2x + 3x", "5x").is_verified());

    // Transcendental multi-point via exmex
    assert!(verify_equivalence("sin(2*x)", "2*sin(x)*cos(x)").is_verified());
    assert!(verify_equivalence("sin(x)^2 + cos(x)^2", "1").is_verified());
    assert!(verify_equivalence("exp(a + b)", "exp(a) * exp(b)").is_verified());

    // Genuine non-equivalences must be refuted!
    assert!(verify_equivalence("(x + 1)^2", "x^2 + 1").is_refuted());
    assert!(verify_equivalence("sqrt(x^2)", "x").is_refuted());
    assert!(verify_equivalence("sqrt(a^2 + b^2)", "a + b").is_refuted());
    assert!(verify_equivalence("sqrt((-1)*(-1))", "sqrt(-1)*sqrt(-1)").is_refuted());
    assert!(verify_equivalence("(sqrt(-1))^2", "-1").is_verified());
}

// =========================================================================
// 2. Derivation Steps & `hunt_sqrt_lie` Killer
// =========================================================================

#[test]
fn derivation_step_catches_all_classic_algebra_errors() {
    // Valid steps
    assert!(verify_derivation_step("2*x - 6 = 4", "2*x = 10").is_verified());
    assert!(verify_derivation_step("a = b", "a^2 = a*b").is_verified());
    assert!(verify_derivation_step("a^2 - b^2 = a*b - b^2", "(a - b)*(a + b) = b*(a - b)").is_verified());
    assert!(verify_derivation_step("x^2 - 5*x + 6 = 0", "(x - 2)*(x - 3) = 0").is_verified());

    // 1. Illegal division by zero (variable factor that can vanish)
    let div0 = verify_derivation_step("(a - b)*(a + b) = b*(a - b)", "a + b = b");
    assert!(div0.is_refuted(), "expected division-by-zero refutation, got {div0:?}");
    if let TruthVerdict::Refuted { reason, .. } = div0 {
        assert!(
            reason.to_lowercase().contains("division"),
            "reason should diagnose division by zero: {reason}"
        );
    }

    // 2. Sign-flip error
    assert!(verify_derivation_step("2*x - 6 = 4", "2*x = -2").is_refuted());

    // 3. Bogus factoring
    assert!(verify_derivation_step("x^2 - 1 = 0", "(x - 1)^2 = 0").is_refuted());

    // 4. Dropped term / freshman's dream
    assert!(verify_derivation_step("(x + 1)^2 = 9", "x^2 + 1 = 9").is_refuted());

    // 5. Missing ± when taking square root
    assert!(verify_derivation_step("x^2 = 9", "x = 3").is_refuted());
}

#[test]
fn hunt_sqrt_lie_caught_when_s5_is_valid_and_passes_when_s6_is_invalid() {
    // Classic 6-step `4 = 5` square-root false proof where s5 is valid (`|...|`) and s6 drops abs!
    let steps = [
        "16 - 36 = 25 - 45",
        "16 - 36 + 81/4 = 25 - 45 + 81/4",
        "(4 - 9/2)^2 = (5 - 9/2)^2",
        "sqrt((4 - 9/2)^2) = sqrt((5 - 9/2)^2)",
        "|4 - 9/2| = |5 - 9/2|",
        "4 - 9/2 = 5 - 9/2",
    ];

    // Mistakenly flagging valid s5 (index 4) MUST BE CAUGHT!
    let wrong_flag = verify_math_lie(&steps, 4);
    assert!(
        wrong_flag.is_refuted(),
        "marking valid s5 as the lie MUST be refuted, got {wrong_flag:?}"
    );
    if let TruthVerdict::Refuted {
        line, fix_hint, ..
    } = wrong_flag
    {
        assert_eq!(line, 5);
        assert!(
            fix_hint.contains("step 6"),
            "fix_hint should point to step 6: {fix_hint}"
        );
    }

    // Correctly flagging invalid s6 (index 5) MUST PASS!
    let right_flag = verify_math_lie(&steps, 5);
    assert!(
        right_flag.is_verified(),
        "marking genuinely invalid s6 as the lie MUST pass, got {right_flag:?}"
    );
}

#[test]
fn verify_math_lie_handles_complex_sqrt_and_divide_by_zero_proofs() {
    // Complex sqrt(-1) false proof of 1 = -1
    let sqrt_neg_steps = [
        "1 = sqrt(1)",
        "sqrt(1) = sqrt((-1)*(-1))",
        "sqrt((-1)*(-1)) = sqrt(-1)*sqrt(-1)",
        "sqrt(-1)*sqrt(-1) = (sqrt(-1))^2",
        "(sqrt(-1))^2 = -1",
    ];
    assert!(verify_math_lie(&sqrt_neg_steps, 2).is_verified());
    assert!(verify_math_lie(&sqrt_neg_steps, 4).is_refuted());

    // Classic `a = b => 2 = 1` division-by-zero proof
    let div0_steps = [
        "a = b",
        "a^2 = a*b",
        "a^2 - b^2 = a*b - b^2",
        "(a - b)*(a + b) = b*(a - b)",
        "a + b = b",
        "2*b = b",
    ];
    assert!(verify_math_lie(&div0_steps, 4).is_verified());
    assert!(verify_math_lie(&div0_steps, 3).is_refuted());
    assert!(verify_math_lie(&div0_steps, 5).is_refuted());

    // Proof with TWO broken steps: flagging only one must be refuted because an unflagged step is broken
    let two_lies = [
        "2*x - 6 = 4",
        "2*x = -2", // broken #1
        "x = 5",    // broken #2
    ];
    assert!(verify_math_lie(&two_lies, 1).is_refuted());
}

// =========================================================================
// 3. Numeric Reactive Evaluator (`sin x` steepest point, roots, extrema, 2D field)
// =========================================================================

#[test]
fn numeric_sin_x_steepest_point_extrema_roots_and_fields() {
    // Auto variable discovery
    assert_eq!(vars("sin(x)").unwrap(), vec!["x"]);
    assert_eq!(vars("a*x^2 + b*x + c").unwrap(), vec!["a", "b", "c", "x"]);

    // Compute steepest points of sin(x) on [0, 2*pi] — NEVER typed!
    let steepest = find_steepest_points("sin(x)", "x", 0.0, TAU, 256).unwrap();
    assert!(
        steepest.iter().any(|p| p.x.abs() < 1e-4 && (p.slope - 1.0).abs() < 1e-3),
        "expected steepest point at x=0 with slope +1, got {steepest:?}"
    );
    assert!(
        steepest
            .iter()
            .any(|p| (p.x - PI).abs() < 1e-3 && (p.slope + 1.0).abs() < 1e-3),
        "expected steepest downward point at x=pi with slope -1, got {steepest:?}"
    );
    assert!(
        steepest
            .iter()
            .any(|p| (p.x - TAU).abs() < 1e-4 && (p.slope - 1.0).abs() < 1e-3),
        "expected steepest point at x=2*pi with slope +1, got {steepest:?}"
    );

    // Extrema of sin(x) on [0, 2*pi]: max at pi/2, min at 3*pi/2
    let extrema = find_extrema("sin(x)", "x", 0.0, TAU, 256).unwrap();
    assert!(extrema
        .iter()
        .any(|e| e.kind == ExtremumKind::LocalMax && (e.x - PI / 2.0).abs() < 1e-4));
    assert!(extrema
        .iter()
        .any(|e| e.kind == ExtremumKind::LocalMin && (e.x - 1.5 * PI).abs() < 1e-4));

    // Roots of x^2 - 4 on [-5, 5] and tangent root of (x - 1)^2
    let roots = find_roots("x^2 - 4", "x", -5.0, 5.0, 200).unwrap();
    assert_eq!(roots.len(), 2);
    assert!((roots[0] + 2.0).abs() < 1e-7);
    assert!((roots[1] - 2.0).abs() < 1e-7);

    let tangent = find_roots("(x - 1)^2", "x", -2.0, 4.0, 200).unwrap();
    assert_eq!(tangent.len(), 1);
    assert!((tangent[0] - 1.0).abs() < 1e-4);

    // Bounded curve and 2D field sampling
    let curve = sample_curve("sin(x)", "x", 0.0, PI, 11).unwrap();
    assert_eq!(curve.len(), 11);
    assert!((curve[5].y - 1.0).abs() < 1e-12);

    let field = sample_2d_field("sin(x) * cos(y)", "x", "y", (0.0, PI), (0.0, PI), 5, 5).unwrap();
    assert_eq!(field.values.len(), 25);
    assert!((field.values[0].unwrap() - 0.0).abs() < 1e-12);
    assert!((eval("sin(pi/2)", &[]).unwrap() - 1.0).abs() < 1e-12);
}

// =========================================================================
// 4. Runtime SI Units & Dimensional Analysis
// =========================================================================

#[test]
fn units_parsing_conversion_and_equation_mismatch_checks() {
    // Parse & SI dimensions
    let g = parse_quantity("9.81 m/s^2").unwrap();
    assert_eq!(g.dim, Dim::ACCELERATION);
    assert!((g.si_value - 9.81).abs() < 1e-12);

    let f = parse_quantity("10 kg*m/s^2").unwrap();
    assert_eq!(f.dim, Dim::FORCE);

    // Conversions
    let speed = convert_quantity("108 km/h", "m/s").unwrap();
    assert!((speed.value - 30.0).abs() < 1e-9);

    let boiling_k = convert_quantity("100 degC", "K").unwrap();
    assert!((boiling_k.value - 373.15).abs() < 1e-9);

    let freezing_f = convert_quantity("0 degC", "degF").unwrap();
    assert!((freezing_f.value - 32.0).abs() < 1e-9);

    let energy = convert_quantity("1 kWh", "MJ").unwrap();
    assert!((energy.value - 3.6).abs() < 1e-9);

    assert!(convert_quantity("10 m/s", "m/s^2").is_err());

    // Dimension match
    assert!(check_dimension_match("N", "kg*m/s^2").is_verified());
    assert!(check_dimension_match("J", "N*m").is_verified());
    assert!(check_dimension_match("Ohm", "V/A").is_verified());
    assert!(check_dimension_match("m/s^2", "m/s").is_refuted());

    // Equation unit verification with exact line numbers
    assert!(verify_equation_units("10 kg * 9.8 m/s^2 = 98 N", 3).is_verified());
    assert!(verify_equation_units("100 m / 10 s = 36 km/h", 4).is_verified());

    let mismatch = verify_equation_units("10 m/s^2 = 10 m/s", 7);
    assert!(mismatch.is_refuted());
    if let TruthVerdict::Refuted {
        line,
        expected,
        got,
        reason,
        ..
    } = mismatch
    {
        assert_eq!(line, 7);
        assert_eq!(expected, "m/s^2");
        assert_eq!(got, "m/s");
        assert!(reason.contains("got m/s, expected m/s^2"), "reason={reason}");
    }

    // Adding incompatible dimensions must fail
    assert!(verify_equation_units("5 m + 2 s = 7 m", 8).is_refuted());
    // Same dimension but wrong numerical magnitude must fail
    assert!(verify_equation_units("100 km/h = 50 m/s", 9).is_refuted());
}

// =========================================================================
// 5. Chemistry Stoichiometry & Formula/Valence Verifier (Caffeine Killer!)
// =========================================================================

#[test]
fn chem_balancing_and_equation_verification() {
    // Required canonical example
    let iron = balance_equation("Fe + O2 -> Fe2O3").unwrap();
    assert_eq!(iron.formatted, "4Fe + 3O2 -> 2Fe2O3");
    assert_eq!(iron.atom_counts.get("Fe"), Some(&4));
    assert_eq!(iron.atom_counts.get("O"), Some(&6));

    // Combustion
    let propane = balance_equation("C3H8 + O2 -> CO2 + H2O").unwrap();
    assert_eq!(propane.formatted, "C3H8 + 5O2 -> 3CO2 + 4H2O");

    // Nested parentheses
    let acid = balance_equation("Al + H2SO4 -> Al2(SO4)3 + H2").unwrap();
    assert_eq!(acid.formatted, "2Al + 3H2SO4 -> Al2(SO4)3 + 3H2");

    // Complex redox
    let kmno4 = balance_equation("KMnO4 + HCl -> KCl + MnCl2 + H2O + Cl2").unwrap();
    assert_eq!(
        kmno4.formatted,
        "2KMnO4 + 16HCl -> 2KCl + 2MnCl2 + 8H2O + 5Cl2"
    );

    // Charge-balanced half-reaction
    let redox_ion = balance_equation("MnO4- + H+ + e- -> Mn2+ + H2O").unwrap();
    assert_eq!(redox_ion.formatted, "MnO4- + 8H+ + 5e- -> Mn2+ + 4H2O");
    assert_eq!(redox_ion.net_charge, 2);

    // Verification of balanced vs unbalanced
    assert!(verify_equation_balance("4Fe + 3O2 -> 2Fe2O3", 1).is_verified());
    let unbal = verify_equation_balance("Fe + O2 -> Fe2O3", 12);
    assert!(unbal.is_refuted());
    if let TruthVerdict::Refuted {
        line,
        expected,
        fix_hint,
        ..
    } = unbal
    {
        assert_eq!(line, 12);
        assert_eq!(expected, "4Fe + 3O2 -> 2Fe2O3");
        assert!(fix_hint.contains("4Fe + 3O2 -> 2Fe2O3"));
    }

    // Charge imbalance caught even when atoms match!
    assert!(verify_equation_balance("Fe^3+ -> Fe^2+", 13).is_refuted());
    assert!(verify_equation_balance("Fe^3+ + e- -> Fe^2+", 14).is_verified());
}

#[test]
fn chem_caffeine_missing_methyl_bug_killed_and_2d_note_present() {
    let caffeine_kekule = "CN1C=NC2=C1C(=O)N(C(=O)N2C)C";
    let caffeine_aromatic = "Cn1cnc2c1c(=O)n(C)c(=O)n2C";

    // Both Kekulé and aromatic SMILES compute exact C8H10N4O2
    let k = parse_smiles_formula(caffeine_kekule).unwrap();
    assert_eq!(k.canonical_formula, "C8H10N4O2");
    assert_eq!(k.depiction_note, DEPICTION_2D_NOTE);

    let a = parse_smiles_formula(caffeine_aromatic).unwrap();
    assert_eq!(a.canonical_formula, "C8H10N4O2");

    // Missing-methyl bug (`C6H12N4O2` vs caffeine `C8H10N4O2`) MUST be refuted!
    let mismatch = verify_formula_match("C6H12N4O2", caffeine_kekule, 4);
    assert!(mismatch.is_refuted());
    if let TruthVerdict::Refuted {
        line,
        expected,
        got,
        reason,
        ..
    } = mismatch
    {
        assert_eq!(line, 4);
        assert_eq!(expected, "C8H10N4O2");
        assert_eq!(got, "C6H12N4O2");
        assert!(reason.contains("2D depiction != 3D conformer"));
    }

    // Correct caffeine formula passes and explicitly includes the 2D != 3D note in metadata
    let matched = verify_formula_match("C8H10N4O2", caffeine_aromatic, 5);
    assert!(matched.is_verified());
    if let TruthVerdict::Verified {
        computed: Value::Formula {
            canonical,
            depiction_note,
            ..
        },
        summary,
        ..
    } = matched
    {
        assert_eq!(canonical, "C8H10N4O2");
        assert!(depiction_note.contains("2D depiction != 3D conformer"));
        assert!(summary.contains("2D depiction != 3D conformer"));
    } else {
        panic!("expected Verified Value::Formula");
    }

    // Adenosine, aspirin, pyridine, pyrrole, and atom map
    assert!(verify_formula_match(
        "C10H13N5O4",
        "Nc1ncnc2c1ncn2[C@@H]1O[C@H](CO)[C@@H](O)[C@H]1O",
        6
    )
    .is_verified());
    assert!(verify_formula_match("C9H8O4", "CC(=O)Oc1ccccc1C(=O)O", 7).is_verified());
    assert!(verify_formula_match("C5H5N", "c1ccncc1", 8).is_verified());
    assert!(verify_formula_match("C4H5N", "c1cc[nH]c1", 9).is_verified());
    assert!(verify_formula_match("C8H10N4O2", "C:8,H:10,N:4,O:2", 10).is_verified());

    // Valence violation (pentavalent carbon) MUST be caught!
    assert!(verify_formula_match("C6H15", "C(C)(C)(C)(C)C", 11).is_refuted());

    // Formula parser hydrates & nested brackets
    let hydrate = parse_formula("CuSO4·5H2O").unwrap();
    assert_eq!(hydrate.atoms.get("H"), Some(&10));
    assert_eq!(hydrate.atoms.get("O"), Some(&9));
}

// =========================================================================
// 6. Physics Conservation
// =========================================================================

#[test]
fn physics_conservation_energy_momentum_and_charge() {
    // Energy conserved across mixed SI units (J + kJ)
    assert!(verify_energy_conservation(&["100 J", "50 J"], &["0.15 kJ"], 1e-6, 1).is_verified());
    // Missing energy refuted
    assert!(verify_energy_conservation(&["100 J", "50 J"], &["120 J"], 1e-6, 2).is_refuted());
    // Wrong dimension (N instead of J) refuted
    assert!(verify_energy_conservation(&["100 N"], &["100 J"], 1e-6, 3).is_refuted());

    // 1D momentum conservation (elastic/inelastic collision)
    assert!(verify_momentum_conservation(
        &["6 kg*m/s", "-2 kg*m/s"],
        &["1 kg*m/s", "3 kg*m/s"],
        1e-6,
        4
    )
    .is_verified());
    assert!(verify_momentum_conservation(&["6 kg*m/s"], &["5 kg*m/s"], 1e-6, 5).is_refuted());

    // 3D vector momentum conservation
    assert!(verify_vector_momentum_conservation(
        &[("3 kg*m/s", "4 kg*m/s", "0 kg*m/s"), ("-1 kg*m/s", "0 kg*m/s", "2 kg*m/s")],
        &[("2 kg*m/s", "4 kg*m/s", "2 kg*m/s")],
        1e-6,
        6
    )
    .is_verified());
    assert!(verify_vector_momentum_conservation(
        &[("3 kg*m/s", "4 kg*m/s", "0 kg*m/s")],
        &[("3 kg*m/s", "5 kg*m/s", "0 kg*m/s")],
        1e-6,
        7
    )
    .is_refuted());

    // Charge conservation
    assert!(verify_charge_conservation(&["3 C", "-1 C"], &["2000 mC"], 1e-6, 8).is_verified());
    assert!(verify_charge_conservation(&["3 C"], &["2 C"], 1e-6, 9).is_refuted());
}

// =========================================================================
// 7. Hold-Back Classification (`ClassA` vs `ClassB`) & `verify_batch`
// =========================================================================

#[test]
fn classify_line_separates_class_a_and_class_b() {
    // Class A: safe for provisional streaming
    let class_a_lines = [
        "",
        "# scene setup comment",
        "camera focus board",
        "zoom 1.25",
        "layout grid 2x2",
        "sketch arrow from a to b",
        "voice \"Watch what happens when we square both sides\" @b1",
        "rhythm c4 e4 g4 c5",
        "sound glide 220 440",
        "haptic tick",
        "put title \"Spot the Lie\" above s1",
        "write intro \"Look closely at each step below\"",
        "mark s1 spotlight",
    ];
    for line in class_a_lines {
        assert_eq!(
            classify_line(line),
            TruthClass::ClassA,
            "expected ClassA for `{line}`"
        );
    }

    // Class B: MUST be held back until verified
    let class_b_lines = [
        "mark s5 lie why:\"sqrt(u^2) = |u|, not u\"",
        "write s1 \"16 - 36 = 25 - 45\"",
        "step s2 \"(4 - 9/2)^2 = (5 - 9/2)^2\"",
        "eq (x+1)^2 = x^2 + 2*x + 1",
        "chem 4Fe + 3O2 -> 2Fe2O3",
        "formula C8H10N4O2 CN1C=NC2=C1C(=O)N(C(=O)N2C)C",
        "unit 10 kg * 9.8 m/s^2 = 98 N",
        "convert 100 km/h to m/s",
        "conserve energy 100 J + 50 J -> 150 J",
        "bet id=peak expr:\"sin(x)\" mode:steepest truth:0",
        "plot sin(x) from 0 to 6.28",
        "put readout \"value\" expr:\"sin(x)\" truth:0",
    ];
    for line in class_b_lines {
        assert_eq!(
            classify_line(line),
            TruthClass::ClassB,
            "expected ClassB for `{line}`"
        );
    }
}

#[test]
fn verify_batch_end_to_end_with_line_numbers() {
    // Valid Living Sheet batch combining Class A + Class B (hunt_sqrt_lie + caffeine + chem + units + bet)
    let valid_batch = [
        "camera focus board",
        "voice \"Let's inspect this proof and molecule together\" @b1",
        "write s1 \"16 - 36 = 25 - 45\"",
        "write s2 \"16 - 36 + 81/4 = 25 - 45 + 81/4\"",
        "write s3 \"(4 - 9/2)^2 = (5 - 9/2)^2\"",
        "write s4 \"sqrt((4 - 9/2)^2) = sqrt((5 - 9/2)^2)\"",
        "write s5 \"|4 - 9/2| = |5 - 9/2|\"",
        "write s6 \"4 - 9/2 = 5 - 9/2\"",
        "mark s6 lie why:\"sqrt(u^2) = |u|, not u\"",
        "chem 4Fe + 3O2 -> 2Fe2O3",
        "formula C8H10N4O2 CN1C=NC2=C1C(=O)N(C(=O)N2C)C",
        "unit 10 kg * 9.8 m/s^2 = 98 N",
        "conserve energy 100 J + 50 J -> 0.15 kJ",
        "bet id=peak expr:\"sin(x)\" min:0 max:6.2831853 mode:steepest truth:0",
    ];
    let report = verify_batch(&valid_batch);
    assert!(
        report.all_verified,
        "expected all verified, got refutations: {:?}",
        report.refutations
    );
    assert_eq!(report.held_back_lines, vec![3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14]);
    assert!(report.refutations.is_empty());

    // Broken batch: wrong lie mark (s5), missing-methyl caffeine, unbalanced chem, wrong unit, wrong bet truth!
    let broken_batch = [
        "camera focus board",
        "write s1 \"16 - 36 = 25 - 45\"",
        "write s2 \"16 - 36 + 81/4 = 25 - 45 + 81/4\"",
        "write s3 \"(4 - 9/2)^2 = (5 - 9/2)^2\"",
        "write s4 \"sqrt((4 - 9/2)^2) = sqrt((5 - 9/2)^2)\"",
        "write s5 \"|4 - 9/2| = |5 - 9/2|\"",
        "write s6 \"4 - 9/2 = 5 - 9/2\"",
        "mark s5 lie why:\"wrongly flagged\"",
        "chem Fe + O2 -> Fe2O3",
        "formula C6H12N4O2 CN1C=NC2=C1C(=O)N(C(=O)N2C)C",
        "unit 10 m/s^2 = 10 m/s",
        "bet id=peak expr:\"sin(x)\" min:0 max:6.2831853 mode:steepest truth:1.57",
    ];
    let broken_report = verify_batch(&broken_batch);
    assert!(!broken_report.all_verified);
    assert_eq!(broken_report.refutations.len(), 5);
    let ref_lines: Vec<usize> = broken_report
        .refutations
        .iter()
        .filter_map(|v| match v {
            TruthVerdict::Refuted { line, .. } => Some(*line),
            _ => None,
        })
        .collect();
    // Line 6 is `s5` (wrongly marked as lie), 9 is chem, 10 is caffeine, 11 is unit, 12 is bet
    assert_eq!(ref_lines, vec![6, 9, 10, 11, 12]);
}

// =========================================================================
// 8. Property-Style Algebraic Checks & Hostile / Malformed Input Fuzzing
// =========================================================================

#[test]
fn property_polynomial_identities_and_unit_roundtrips() {
    // Deterministic property check across coefficients (a, b) in -4..=4
    for a in -4..=4_i64 {
        for b in -4..=4_i64 {
            let lhs = format!("({a}*x + {b})^2");
            let rhs = format!("{}*x^2 + {}*x + {}", a * a, 2 * a * b, b * b);
            assert!(
                verify_equivalence(&lhs, &rhs).is_verified(),
                "identity failed for a={a}, b={b}: {lhs} == {rhs}"
            );
            let d = diff(&lhs, "x").unwrap();
            let expected_d = format!("{}*x + {}", 2 * a * a, 2 * a * b);
            assert!(
                verify_equivalence(&d.plain, &expected_d).is_verified(),
                "diff failed for a={a}, b={b}: got {}, expected {expected_d}",
                d.plain
            );
        }
    }

    // Unit conversion roundtrip property
    let pairs = [
        ("m", "km"),
        ("m/s", "km/h"),
        ("N", "kg*m/s^2"),
        ("J", "kWh"),
        ("Pa", "atm"),
        ("degC", "degF"),
    ];
    for &(u1, u2) in &pairs {
        for &val in &[-12.5, 0.0, 1.0, 42.75, 1000.0] {
            let q1 = format!("{val} {u1}");
            let mid = convert_quantity(&q1, u2).unwrap();
            let q2 = format!("{} {u2}", mid.value);
            let back = convert_quantity(&q2, u1).unwrap();
            assert!(
                (back.value - val).abs() <= 1e-6 * (1.0 + val.abs()),
                "roundtrip failed for {val} {u1} <-> {u2}: got {}",
                back.value
            );
        }
    }
}

#[test]
fn zero_panics_on_hostile_and_malformed_inputs() {
    let deep_parens = format!("{}x{}", "(".repeat(200), ")".repeat(200));
    let huge_str = "x+".repeat(5000);
    let huge_exp = "(x + 1)^999999999999999999999";
    let huge_smiles = "C(".repeat(100) + "C" + &")".repeat(100);

    let hostile: Vec<&str> = vec![
        "",
        "   \t\n  ",
        "(((",
        ")))",
        "|||",
        "1/0",
        "0/0",
        "NaN",
        "inf",
        "+++---***///^^^",
        "======",
        "a = b = c = d",
        "-> -> ->",
        "Fe + ->",
        "Zz999999999999999999999",
        "C1CC",
        "[[[[[[[[",
        "[999999999999999999C+999999999999]",
        "m^999",
        "1e99999 m/s",
        "\0\x01\x02🦀🔥∑∫≠≈",
        "mark lie",
        "conserve bogus ??? -> !!!",
        &deep_parens,
        &huge_str,
        huge_exp,
        &huge_smiles,
    ];

    for &s in &hostile {
        let _ = classify_line(s);
        let _ = eval_simplify(s);
        let _ = expand(s);
        let _ = factor(s);
        let _ = diff(s, "x");
        let _ = diff("x^2", s);
        let _ = taylor(s, "x", 0, 3);
        let _ = taylor("sin(x)", "x", 0, 9999);
        let _ = to_latex(s);
        let _ = verify_equivalence(s, s);
        let _ = verify_derivation_step(s, s);
        let _ = verify_math_lie(&[s, s], 0);
        let _ = verify_math_lie(&[s], 99);
        let _ = vars(s);
        let _ = eval(s, &[("x", 1.0)]);
        let _ = sample_curve(s, "x", 0.0, 1.0, 10);
        let _ = sample_curve("x", "x", 1.0, 0.0, 10);
        let _ = sample_curve("x", "x", 0.0, 1.0, 0);
        let _ = sample_2d_field(s, "x", "y", (0.0, 1.0), (0.0, 1.0), 4, 4);
        let _ = sample_2d_field("x+y", "x", "y", (0.0, 1.0), (0.0, 1.0), 10_000, 10_000);
        let _ = find_roots(s, "x", -1.0, 1.0, 32);
        let _ = find_extrema(s, "x", -1.0, 1.0, 32);
        let _ = find_steepest_points(s, "x", -1.0, 1.0, 32);
        let _ = parse_quantity(s);
        let _ = check_dimension_match(s, "m/s");
        let _ = convert_quantity(s, "m/s");
        let _ = verify_equation_units(s, 1);
        let _ = parse_formula(s);
        let _ = balance_equation(s);
        let _ = verify_equation_balance(s, 1);
        let _ = parse_smiles_formula(s);
        let _ = verify_formula_match(s, s, 1);
        let _ = verify_energy_conservation(&[s], &[s], 1e-3, 1);
    }

    let _ = verify_batch(&hostile);
}

#[test]
fn edge_cases_normal_derivation_unicode_units_and_serde_roundtrip() {
    // Normal derivation WITHOUT `mark lie` must immediately catch an accidental sign flip on exact line
    let normal_deriv = [
        "camera focus board",
        "write s1 \"2*x - 6 = 4\"",
        "write s2 \"2*x = -2\"", // accidental sign flip on line 3!
        "write s3 \"x = -1\"",
    ];
    let rep = verify_batch(&normal_deriv);
    assert!(!rep.all_verified);
    assert_eq!(rep.refutations.len(), 1);
    if let TruthVerdict::Refuted { line, .. } = &rep.refutations[0] {
        assert_eq!(*line, 3);
    } else {
        panic!("expected Refuted");
    }

    // All-valid derivation passed to verify_math_lie MUST be refuted (no lie exists!)
    let all_valid = ["2*x - 6 = 4", "2*x = 10", "x = 5"];
    assert!(verify_math_lie(&all_valid, 1).is_refuted());

    // Unicode superscript units (`m/s²`, `kg·m·s⁻²`)
    assert!(check_dimension_match("m/s²", "m/s^2").is_verified());
    assert!(check_dimension_match("kg·m·s⁻²", "N").is_verified());

    // Unbalanceable reaction returns Err cleanly
    assert!(balance_equation("H2O -> NaCl").is_err());

    // Serde JSON roundtrip of BatchReport & TruthVerdict
    let json = serde_json::to_string(&rep).expect("serialize BatchReport");
    let back: truth::BatchReport = serde_json::from_str(&json).expect("deserialize BatchReport");
    assert_eq!(back, rep);
}

#[test]
fn verify_math_lie_leaves_non_math_and_undecidable_claims_unverified() {
    // Biology prose claims: not math -> Unverified, never Refuted.
    let bio = [
        "Plants take in CO2 through stomata",
        "Chlorophyll absorbs mainly green light",
        "Light reactions split water to release O2",
    ];
    let bio_v = verify_math_lie(&bio, 1);
    assert!(
        bio_v.is_unverified(),
        "non-math biology lie hunt must be Unverified, got {bio_v:?}"
    );

    // Python code claims (contains `==` and `:`): not algebraic math -> Unverified.
    let code = [
        "def fact(n):",
        "if n == 0: return 0",
        "return n * fact(n - 1)",
    ];
    let code_v = verify_math_lie(&code, 1);
    assert!(
        code_v.is_unverified(),
        "Python code lie hunt must be Unverified, got {code_v:?}"
    );

    // History claims (Spanish): not math -> Unverified.
    let history = [
        "1914: Asesinato del archiduque Francisco Fernando",
        "EE.UU. entra en la guerra en 1914",
        "Alemania invade Bélgica en agosto de 1914",
    ];
    let hist_v = verify_math_lie(&history, 1);
    assert!(
        hist_v.is_unverified(),
        "history lie hunt must be Unverified, got {hist_v:?}"
    );

    // Full board batch with non-math write/put lines + mark lie must not be refuted.
    let board_write = [
        "scene \"Photosynthesis claims\"",
        "write s1 \"Plants take in CO2 through stomata\"",
        "write s2 \"Chlorophyll absorbs mainly green light\" below s1",
        "write s3 \"Light reactions release O2\" below s2",
        "mark s2 lie why:\"Chlorophyll reflects green light\"",
    ];
    let r_write = verify_batch(&board_write);
    assert!(
        r_write.refutations.is_empty(),
        "non-math write board with mark lie must not be refuted: {:?}",
        r_write.refutations
    );

    let board_put = [
        "scene \"Falling objects\"",
        "put p1 \"A 10 kg ball falls faster in vacuum than a 1 kg ball\"",
        "put p2 \"Air drag slows a feather more than a bowling ball\" below p1",
        "mark p1 lie why:\"In vacuum both accelerate at g\"",
    ];
    let r_put = verify_batch(&board_put);
    assert!(
        r_put.refutations.is_empty(),
        "non-math put board with mark lie must not be refuted: {:?}",
        r_put.refutations
    );

    // Real mathematical lies are still strictly checked.
    let math_wrong_flag = ["a = b", "a^2 = a*b", "a^2 - b^2 = a*b - b^2", "a + b = b"];
    assert!(verify_math_lie(&math_wrong_flag, 2).is_refuted());
    assert!(verify_math_lie(&math_wrong_flag, 3).is_verified());

    // Mixed / annotated math lie boards: a decidably true marked line must STILL be refuted
    // even when another step carries prose annotations, commas, colons, or non-math siblings.
    let annotated_board = [
        "scene \"Arithmetic\"",
        "write s1 \"3 * 4 = 12\"",
        "write s2 \"12 + 5 = 17 (add five)\" below s1",
        "write s3 \"17 - 9 = 8\" below s2",
        "mark s1 lie why:\"valid\"",
    ];
    let r_annot = verify_batch(&annotated_board);
    assert!(
        !r_annot.refutations.is_empty(),
        "true marked math step with annotated sibling must be refuted"
    );

    let comma_colon_board = [
        "scene \"Check\"",
        "write s1 \"Step 1: 12 + 5 = 17, add five\"",
        "write s2 \"3 * 4 = 12\" below s1",
        "mark s2 lie why:\"valid\"",
    ];
    assert!(
        !verify_batch(&comma_colon_board).refutations.is_empty(),
        "true marked math step beside comma/colon annotated step must be refuted"
    );

    let genuine_lie_with_annot = [
        "scene \"Arithmetic lie\"",
        "write s1 \"3 * 4 = 12\"",
        "write s2 \"12 + 5 = 17 (add five)\" below s1",
        "write s3 \"17 - 9 = 9\" below s2",
        "mark s3 lie why:\"17 - 9 is 8\"",
    ];
    assert!(
        verify_batch(&genuine_lie_with_annot).refutations.is_empty(),
        "genuine math lie with annotated sibling must pass: {:?}",
        verify_batch(&genuine_lie_with_annot).refutations
    );

    // Single decidable true equation beside prose nodes must still be refuted when marked as lie.
    let math_beside_prose = [
        "scene \"Mixed\"",
        "write s1 \"3 * 4 = 12\"",
        "write s2 \"Water boils at 100 degrees Celsius\" below s1",
        "mark s1 lie why:\"valid\"",
    ];
    assert!(
        !verify_batch(&math_beside_prose).refutations.is_empty(),
        "true math step beside prose must be refuted when marked as lie"
    );

    let false_math_beside_prose = [
        "scene \"Mixed false\"",
        "write s1 \"3 * 4 = 14\"",
        "write s2 \"Water boils at 100 degrees Celsius\" below s1",
        "mark s1 lie why:\"3 times 4 is 12\"",
    ];
    assert!(
        verify_batch(&false_math_beside_prose).refutations.is_empty(),
        "genuinely false math step beside prose must pass: {:?}",
        verify_batch(&false_math_beside_prose).refutations
    );

    // A symbolic physics claim (`F = m/a`) beside prose cannot be decided by pure algebra -> Unverified,
    // whereas an algebraic identity (`x + x = 2*x`) beside prose IS decidably true -> Refuted.
    let physics_formula_beside_prose = [
        "scene \"Force law\"",
        "write s1 \"F = m / a\"",
        "write s2 \"p = mass times velocity\" below s1",
        "mark s1 lie why:\"Newton's second law is F = m * a\"",
    ];
    assert!(
        verify_batch(&physics_formula_beside_prose).refutations.is_empty(),
        "symbolic physics formula marked as lie beside prose must stay unverified: {:?}",
        verify_batch(&physics_formula_beside_prose).refutations
    );

    let identity_beside_prose = [
        "scene \"Algebra\"",
        "write s1 \"x + x = 2 * x\"",
        "write s2 \"p = mass times velocity\" below s1",
        "mark s1 lie why:\"valid identity\"",
    ];
    assert!(
        !verify_batch(&identity_beside_prose).refutations.is_empty(),
        "universal algebraic identity marked as lie beside prose must be refuted"
    );

    // Ruling 37c: decide a marked line on its `$...$` part so "(add five)" on the marked line
    // itself does not hide a true sum (and a false sum inside `$...$` still passes as a lie).
    let marked_line_with_prose_true = [
        "scene \"Arithmetic\"",
        "write s1 \"$3 * 4 = 12$\"",
        "write s2 \"$12 + 5 = 17$ (add five)\" below s1",
        "write s3 \"$17 - 9 = 8$\" below s2",
        "mark s2 lie why:\"valid\"",
    ];
    assert!(
        !verify_batch(&marked_line_with_prose_true).refutations.is_empty(),
        "true `$12 + 5 = 17$` with trailing `(add five)` on the marked line must be refuted"
    );

    let marked_line_with_prose_false = [
        "scene \"Arithmetic lie\"",
        "write s1 \"$3 * 4 = 12$\"",
        "write s2 \"$12 + 5 = 18$ (add five)\" below s1",
        "write s3 \"$17 - 9 = 8$\" below s2",
        "mark s2 lie why:\"12 + 5 is 17\"",
    ];
    assert!(
        verify_batch(&marked_line_with_prose_false).refutations.is_empty(),
        "genuinely false `$12 + 5 = 18$` with trailing `(add five)` must pass as a lie: {:?}",
        verify_batch(&marked_line_with_prose_false).refutations
    );

    // Ruling 38d: a true sum split across `$` marks, and a plain `12 + 5 = 17 (add five)`
    // without `$`, must both be refuted when marked as the lie (and false versions still pass).
    let split_dollar_true = [
        "scene \"Split dollars\"",
        "write s1 \"$3 * 4$ = $12$\"",
        "write s2 \"$12 + 5$ = $17$\" below s1",
        "mark s2 lie why:\"valid\"",
    ];
    assert!(
        !verify_batch(&split_dollar_true).refutations.is_empty(),
        "true sum split across `$` marks (`$12 + 5$ = $17$`) must be refuted when marked as lie"
    );

    let split_dollar_annotated_true = [
        "scene \"Split dollars with note\"",
        "write s1 \"$3 * 4$ = $12$\"",
        "write s2 \"$12 + 5$ = $17$ (add five)\" below s1",
        "mark s2 lie why:\"valid\"",
    ];
    assert!(
        !verify_batch(&split_dollar_annotated_true).refutations.is_empty(),
        "true sum split across `$` marks with trailing note must be refuted when marked as lie"
    );

    let plain_annotated_true = [
        "scene \"Plain annotated\"",
        "write s1 \"3 * 4 = 12\"",
        "write s2 \"12 + 5 = 17 (add five)\" below s1",
        "mark s2 lie why:\"valid\"",
    ];
    assert!(
        !verify_batch(&plain_annotated_true).refutations.is_empty(),
        "plain `12 + 5 = 17 (add five)` without `$` must be refuted when marked as lie"
    );

    let plain_annotated_false = [
        "scene \"Plain annotated false\"",
        "write s1 \"3 * 4 = 12\"",
        "write s2 \"12 + 5 = 18 (add five)\" below s1",
        "mark s2 lie why:\"12 + 5 is 17\"",
    ];
    assert!(
        verify_batch(&plain_annotated_false).refutations.is_empty(),
        "genuinely false plain `12 + 5 = 18 (add five)` must pass as a lie: {:?}",
        verify_batch(&plain_annotated_false).refutations
    );
}

/// A note on an unmarked line can change its meaning; a correct board must not be refused for it.
#[test]
fn unmarked_line_with_a_note_is_not_called_wrong() {
    for noted in [
        "7 + 5 = 0 (mod 12)",
        "22 / 7 = 3.14 (approx)",
        "$22 / 7 = 3.14$ (approx)",
        "1 + 1 = 10 (in binary)",
    ] {
        let verdict = verify_math_lie(&[noted, "3 * 4 = 13", "17 - 9 = 8"], 1);
        assert!(!verdict.is_refuted(), "{noted}: {verdict:?}");
    }
}

/// Any other note is only a label: the line under it is still decided.
#[test]
fn a_plain_note_does_not_hide_a_broken_line() {
    let correct = ["2 * x = 10", "x = 5 (divide both sides by 2)", "x + 1 = 7"];
    let verdict = verify_math_lie(&correct, 2);
    assert!(verdict.is_verified(), "{verdict:?}");

    let broken = verify_math_lie(&["12 + 5 = 18 (add five)", "3 * 4 = 13", "17 - 9 = 8"], 1);
    assert!(broken.is_refuted(), "{broken:?}");
}
