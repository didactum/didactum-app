//! Hold-back line classification (`ClassA` vs `ClassB`) and line-numbered batch verification.

use crate::cas::{self, split_equation};
use crate::chem;
use crate::numeric;
use crate::physics::{self, ConservationLaw};
use crate::types::{BatchReport, LineCheck, TruthClass, TruthVerdict, Value};
use crate::units;

/// Strip an optional trailing or leading `@anchor` cue marker (e.g., `@beat1` or `at:@beat1`).
fn strip_cue_anchor(line: &str) -> &str {
    let trimmed = line.trim();
    if let Some(idx) = trimmed.rfind(" @") {
        let candidate = &trimmed[idx + 2..];
        if !candidate.is_empty()
            && !candidate.contains(' ')
            && !candidate.contains('"')
            && candidate
                .chars()
                .all(|c| c.is_alphanumeric() || c == '_' || c == '-' || c == '.')
        {
            return trimmed[..idx].trim_end();
        }
    }
    trimmed
}

/// Tokenize a DSL line respecting `"..."` quoted strings.
fn tokenize_dsl(line: &str) -> Vec<String> {
    let mut toks = Vec::new();
    let chars: Vec<char> = line.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        while i < chars.len() && chars[i].is_whitespace() {
            i += 1;
        }
        if i >= chars.len() {
            break;
        }
        if chars[i] == '"' {
            i += 1;
            let mut s = String::new();
            while i < chars.len() && chars[i] != '"' {
                if chars[i] == '\\' && i + 1 < chars.len() {
                    i += 1;
                }
                s.push(chars[i]);
                i += 1;
            }
            if i < chars.len() && chars[i] == '"' {
                i += 1;
            }
            toks.push(s);
        } else {
            let start = i;
            let mut in_quotes = false;
            while i < chars.len() {
                if chars[i] == '"' {
                    in_quotes = !in_quotes;
                    i += 1;
                } else if chars[i].is_whitespace() && !in_quotes {
                    break;
                } else {
                    i += 1;
                }
            }
            toks.push(chars[start..i].iter().collect());
        }
    }
    toks
}

/// Classify a single Living Sheet DSL line into [`TruthClass::ClassA`] (safe for provisional
/// streaming) or [`TruthClass::ClassB`] (truth-bearing — MUST be held back until verified).
pub fn classify_line(line: &str) -> TruthClass {
    let clean = strip_cue_anchor(line).trim();
    if clean.is_empty() || clean.starts_with('#') || clean.starts_with("//") {
        return TruthClass::ClassA;
    }

    let toks = tokenize_dsl(clean);
    let Some(first) = toks.first() else {
        return TruthClass::ClassA;
    };
    let verb = first.to_ascii_lowercase();

    // Explicit `mark <id> lie` or `mark lie ...` is ALWAYS Class B!
    if verb == "mark" {
        if toks
            .iter()
            .skip(1)
            .take(2)
            .any(|t| t.eq_ignore_ascii_case("lie"))
        {
            return TruthClass::ClassB;
        }
        return TruthClass::ClassA;
    }

    // Explicitly truth-bearing verbs (always Class B)
    if matches!(
        verb.as_str(),
        "lie"
            | "step"
            | "derive"
            | "eq"
            | "math"
            | "prove"
            | "simplify"
            | "expand"
            | "factor"
            | "diff"
            | "taylor"
            | "assert"
            | "verify"
            | "check"
            | "chem"
            | "rxn"
            | "reaction"
            | "balance"
            | "formula"
            | "mol"
            | "molecule"
            | "smiles"
            | "atom"
            | "bond"
            | "valence"
            | "unit"
            | "units"
            | "convert"
            | "dim"
            | "conserve"
            | "conservation"
            | "physics"
            | "energy"
            | "momentum"
            | "charge"
            | "plot"
            | "curve"
            | "field"
            | "sample"
            | "root"
            | "roots"
            | "extrema"
            | "steepest"
            | "bet"
            | "truth"
            | "readout"
            | "compute"
            | "eval"
            | "bound"
    ) {
        return TruthClass::ClassB;
    }

    // Pure non-truth staging / audio / camera / sketch / rhythm verbs (always Class A)
    if matches!(
        verb.as_str(),
        "camera"
            | "pan"
            | "zoom"
            | "focus"
            | "frame"
            | "layout"
            | "place"
            | "move"
            | "group"
            | "sketch"
            | "draw"
            | "ink"
            | "stroke"
            | "erase"
            | "clear"
            | "voice"
            | "say"
            | "speak"
            | "narrate"
            | "caption"
            | "rhythm"
            | "sound"
            | "audio"
            | "beat"
            | "pulse"
            | "haptic"
            | "feel"
            | "pause"
            | "wait"
            | "beat_mark"
            | "style"
            | "theme"
            | "color"
            | "highlight"
            | "spotlight"
            | "fade"
            | "hide"
            | "show"
            | "link"
    ) {
        return TruthClass::ClassA;
    }

    // `write <id> "<text>"`: Class B if content carries an equation, chemical arrow, or formula claim;
    // Class A if plain explanatory prose/caption!
    if verb == "write" {
        let body = toks.get(2).map(String::as_str).unwrap_or("");
        return if looks_truth_bearing_text(body) {
            TruthClass::ClassB
        } else {
            TruthClass::ClassA
        };
    }

    // `put` / `slider` / `set`: Class B if carrying computed truth/formula/expr/bound attributes
    if matches!(verb.as_str(), "put" | "slider" | "set") {
        let has_truth_attr = toks.iter().skip(1).any(|t| {
            let low = t.to_ascii_lowercase();
            low.starts_with("truth:")
                || low.starts_with("answer:")
                || low.starts_with("expr:")
                || low.starts_with("fn:")
                || low.starts_with("formula:")
                || low.starts_with("smiles:")
                || low.starts_with("unit:")
                || low.starts_with("bound:")
        });
        return if has_truth_attr {
            TruthClass::ClassB
        } else {
            TruthClass::ClassA
        };
    }

    // Fallback for bare lines: fail-closed to Class B if containing math/chem operators
    if looks_truth_bearing_text(clean) {
        TruthClass::ClassB
    } else {
        TruthClass::ClassA
    }
}

fn looks_truth_bearing_text(text: &str) -> bool {
    let t = text.trim();
    if t.is_empty() {
        return false;
    }
    t.contains('=')
        || t.contains("->")
        || t.contains('→')
        || t.contains('⇌')
        || t.contains("\\ce{")
        || t.contains("\\frac")
        || t.contains("sqrt(")
        || t.contains('√')
}

/// Extract `key:value` (with optional quotes stripped) from DSL tokens.
fn extract_kv<'a>(toks: &'a [String], key: &str) -> Option<&'a str> {
    let prefix = format!("{key}:");
    for tok in toks {
        if let Some(rest) = tok.strip_prefix(&prefix) {
            return Some(rest.trim_matches('"'));
        }
    }
    None
}

/// Classify and verify a batch of Living Sheet DSL lines, producing 1-indexed verdicts
/// and hold-back lists.
pub fn verify_batch(lines: &[&str]) -> BatchReport {
    #[derive(Debug, Clone)]
    struct RecordedStep {
        line: usize,
        id: String,
        expr: String,
    }

    // Pre-scan to see if the batch contains any `mark <id> lie` directive
    let has_lie_directive = lines.iter().any(|l| {
        let toks = tokenize_dsl(strip_cue_anchor(l));
        toks.first().is_some_and(|v| v.eq_ignore_ascii_case("mark"))
            && toks
                .iter()
                .skip(1)
                .take(2)
                .any(|t| t.eq_ignore_ascii_case("lie"))
    });

    let mut recorded_steps: Vec<RecordedStep> = Vec::new();
    let mut non_math_nodes: Vec<String> = Vec::new();
    let mut results: Vec<LineCheck> = Vec::with_capacity(lines.len());
    let mut held_back_lines: Vec<usize> = Vec::new();
    let mut refutations: Vec<TruthVerdict> = Vec::new();

    for (idx, &raw) in lines.iter().enumerate() {
        let line_no = idx + 1;
        let class = classify_line(raw);
        if class == TruthClass::ClassA {
            if has_lie_directive {
                let clean = strip_cue_anchor(raw);
                let toks = tokenize_dsl(clean);
                if let Some(verb) = toks.first() {
                    if matches!(
                        verb.to_ascii_lowercase().as_str(),
                        "write" | "step" | "put"
                    ) && toks.len() >= 2
                    {
                        non_math_nodes.push(toks[1].clone());
                    }
                }
            }
            results.push(LineCheck {
                line: line_no,
                raw: raw.to_string(),
                class,
                verdict: None,
            });
            continue;
        }

        held_back_lines.push(line_no);
        let clean = strip_cue_anchor(raw);
        let toks = tokenize_dsl(clean);
        let verb = toks
            .first()
            .map(|s| s.to_ascii_lowercase())
            .unwrap_or_default();

        let verdict = match verb.as_str() {
            // 1. Derivation steps (`write s1 "16 - 36 = 25 - 45"` or `step s1 "..."`)
            "write" | "step" if toks.len() >= 3 => {
                let id = toks[1].clone();
                let expr = toks[2].clone();
                let v = if has_lie_directive {
                    // Deferred to `mark <id> lie` so the intentional lie is judged holistically
                    TruthVerdict::Verified {
                        computed: Value::Expression(expr.clone()),
                        latex: None,
                        summary: format!("Recorded derivation step `{id}` for lie verification"),
                    }
                } else if let Some(prev) = recorded_steps.last() {
                    cas::verify_derivation_step(&prev.expr, &expr).with_line(line_no)
                } else if let Some((l, r)) = split_equation(&expr) {
                    if numeric::vars(l).is_ok_and(|v| v.is_empty())
                        && numeric::vars(r).is_ok_and(|v| v.is_empty())
                    {
                        cas::verify_equivalence(l, r).with_line(line_no)
                    } else {
                        TruthVerdict::Verified {
                            computed: Value::Expression(expr.clone()),
                            latex: None,
                            summary: format!("Initial premise `{id}` recorded"),
                        }
                    }
                } else {
                    TruthVerdict::Verified {
                        computed: Value::Expression(expr.clone()),
                        latex: None,
                        summary: format!("Recorded step `{id}`"),
                    }
                };
                recorded_steps.push(RecordedStep {
                    line: line_no,
                    id,
                    expr,
                });
                v
            }

            // 2. `mark <id> lie ...` or `mark lie <id> ...`
            "mark" => {
                let target_id = if toks.get(1).is_some_and(|t| t.eq_ignore_ascii_case("lie")) {
                    toks.get(2).cloned()
                } else {
                    toks.get(1).cloned()
                };
                match target_id {
                    Some(tid) => {
                        if let Some(pos) = recorded_steps.iter().position(|s| s.id == tid) {
                            if !non_math_nodes.is_empty() && recorded_steps.len() < 2 {
                                TruthVerdict::Unverified {
                                    reason: format!(
                                        "`mark {tid} lie` is part of a non-mathematical board; leaving undecided"
                                    ),
                                }
                            } else {
                                let step_refs: Vec<&str> =
                                    recorded_steps.iter().map(|s| s.expr.as_str()).collect();
                                let raw_v = cas::verify_math_lie(&step_refs, pos);
                                // Map step index line back to actual batch line number
                                match raw_v {
                                    TruthVerdict::Refuted {
                                        line: step_1idx,
                                        reason,
                                        expected,
                                        got,
                                        fix_hint,
                                    } => {
                                        let mapped_line = step_1idx
                                            .checked_sub(1)
                                            .and_then(|i| recorded_steps.get(i))
                                            .map_or(line_no, |s| s.line);
                                        TruthVerdict::Refuted {
                                            line: mapped_line,
                                            reason,
                                            expected,
                                            got,
                                            fix_hint,
                                        }
                                    }
                                    other => other,
                                }
                            }
                        } else if non_math_nodes.iter().any(|id| id == &tid) {
                            TruthVerdict::Unverified {
                                reason: format!(
                                    "`mark {tid} lie` targets a non-mathematical claim; leaving undecided"
                                ),
                            }
                        } else {
                            TruthVerdict::Refuted {
                                line: line_no,
                                reason: format!("`mark lie` references unknown step `{tid}`"),
                                expected: "existing derivation step ID".into(),
                                got: tid,
                                fix_hint: "Ensure the step is defined via `write <id> \"...\"` or `step <id> \"...\"` before `mark <id> lie`.".into(),
                            }
                        }
                    }
                    None => TruthVerdict::Refuted {
                        line: line_no,
                        reason: "`mark lie` missing target step ID".into(),
                        expected: "`mark <step_id> lie why:\"...\"`".into(),
                        got: raw.to_string(),
                        fix_hint: "Specify which step ID is the lie.".into(),
                    },
                }
            }

            // 3. Equivalence assertions (`eq lhs = rhs`, `assert lhs = rhs`, `verify lhs = rhs`)
            "eq" | "assert" | "verify" | "check" => {
                let rest = clean[verb.len()..].trim().trim_matches('"');
                if let Some((lhs, rhs)) = split_equation(rest) {
                    cas::verify_equivalence(lhs, rhs).with_line(line_no)
                } else {
                    TruthVerdict::Refuted {
                        line: line_no,
                        reason: format!("`{verb}` requires an equation `LHS = RHS`"),
                        expected: "LHS = RHS".into(),
                        got: rest.to_string(),
                        fix_hint: "Write both sides separated by `=`.".into(),
                    }
                }
            }

            // 4. Chemical equations (`chem ...`, `rxn ...`, `reaction ...`, `balance ...`)
            "chem" | "rxn" | "reaction" | "balance" => {
                let rest = clean[verb.len()..].trim().trim_matches('"');
                chem::verify_equation_balance(rest, line_no)
            }

            // 5. Molecular formula vs SMILES/atoms (`formula C8H10N4O2 CN1C=NC2=...` or `molecule caffeine formula:C8H10N4O2 smiles:...`)
            "formula" | "mol" | "molecule" | "smiles" => {
                if let (Some(f), Some(s)) =
                    (extract_kv(&toks, "formula"), extract_kv(&toks, "smiles"))
                {
                    chem::verify_formula_match(f, s, line_no)
                } else if toks.len() >= 3 {
                    chem::verify_formula_match(&toks[1], &toks[2], line_no)
                } else {
                    TruthVerdict::Refuted {
                        line: line_no,
                        reason: format!("`{verb}` requires a formula label and SMILES or atom map"),
                        expected: "`formula <FORMULA> <SMILES>` or `molecule <id> formula:<F> smiles:<S>`".into(),
                        got: raw.to_string(),
                        fix_hint: "Provide both the formula label and SMILES string to cross-verify.".into(),
                    }
                }
            }

            // 6. Unit equations (`unit 10 kg * 9.8 m/s^2 = 98 N`)
            "unit" | "units" | "dim" => {
                let rest = clean[verb.len()..].trim().trim_matches('"');
                units::verify_equation_units(rest, line_no)
            }

            // 7. Unit conversion (`convert "100 km/h" to "m/s"` or `convert 100 km/h -> m/s`)
            "convert" => {
                let rest = clean[verb.len()..].trim();
                let split = rest
                    .split_once("->")
                    .or_else(|| rest.split_once(" to "))
                    .or_else(|| rest.split_once(" TO "));
                match split {
                    Some((src, dst)) => {
                        match units::convert_quantity(
                            src.trim().trim_matches('"'),
                            dst.trim().trim_matches('"'),
                        ) {
                            Ok(q) => TruthVerdict::Verified {
                                computed: q.to_value(),
                                latex: None,
                                summary: format!("Converted `{}` = {:.6} {}", src.trim(), q.value, q.unit),
                            },
                            Err(e) => TruthVerdict::Refuted {
                                line: line_no,
                                reason: format!("unit conversion failed: {e}"),
                                expected: format!("unit compatible with `{}`", dst.trim()),
                                got: src.trim().to_string(),
                                fix_hint: "Ensure source and target units share identical SI dimensions.".into(),
                            },
                        }
                    }
                    None => TruthVerdict::Refuted {
                        line: line_no,
                        reason: "`convert` missing `to` or `->` separator".into(),
                        expected: "`convert <quantity> to <target_unit>`".into(),
                        got: raw.to_string(),
                        fix_hint: "Example: `convert 100 km/h to m/s`.".into(),
                    },
                }
            }

            // 8. Conservation (`conserve energy 100 J + 50 J -> 120 J + 30 J`)
            "conserve" | "conservation" => {
                let rest = clean[verb.len()..].trim();
                let mut parts = rest.splitn(2, char::is_whitespace);
                let law_name = parts.next().unwrap_or("").to_ascii_lowercase();
                let expr_part = parts.next().unwrap_or("").trim();
                let law = match law_name.as_str() {
                    "energy" => Some(ConservationLaw::Energy),
                    "momentum" => Some(ConservationLaw::Momentum),
                    "charge" => Some(ConservationLaw::Charge),
                    "mass" => Some(ConservationLaw::Mass),
                    _ => None,
                };
                match (law, expr_part.split_once("->")) {
                    (Some(law), Some((before_s, after_s))) => {
                        let before: Vec<&str> = before_s
                            .split('+')
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .collect();
                        let after: Vec<&str> = after_s
                            .split('+')
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .collect();
                        physics::verify_conservation(law, &before, &after, 1e-3, 1e-9, line_no)
                    }
                    _ => TruthVerdict::Refuted {
                        line: line_no,
                        reason: "malformed `conserve` directive".into(),
                        expected: "`conserve <energy|momentum|charge|mass> <before> -> <after>`".into(),
                        got: raw.to_string(),
                        fix_hint: "Example: `conserve energy 100 J + 50 J -> 120 J + 30 J`.".into(),
                    },
                }
            }

            // 9. Bet / numeric truth readout (`bet id=peak expr:"sin(x)" var:x min:0 max:6.2831853 mode:steepest truth:0`)
            "bet" | "compute" | "readout" | "steepest" => verify_numeric_bet_line(&toks, line_no),

            // 10. Other Class B lines (e.g. bare equation or symbolic op): check if equation, else Unverified
            _ => {
                if let Some((lhs, rhs)) = split_equation(clean) {
                    cas::verify_equivalence(lhs, rhs).with_line(line_no)
                } else if clean.contains("->") || clean.contains('→') {
                    chem::verify_equation_balance(clean, line_no)
                } else {
                    TruthVerdict::Unverified {
                        reason: format!(
                            "line {line_no} classified as Class B (`{verb}`) and held back pending domain verifier"
                        ),
                    }
                }
            }
        };

        if verdict.is_refuted() {
            refutations.push(verdict.clone());
        }
        results.push(LineCheck {
            line: line_no,
            raw: raw.to_string(),
            class,
            verdict: Some(verdict),
        });
    }

    let all_verified = refutations.is_empty();
    BatchReport {
        lines: results,
        all_verified,
        held_back_lines,
        refutations,
    }
}

fn verify_numeric_bet_line(toks: &[String], line: usize) -> TruthVerdict {
    let Some(expr) = extract_kv(toks, "expr").or_else(|| extract_kv(toks, "fn")) else {
        return TruthVerdict::Unverified {
            reason: "numeric readout/bet missing `expr:...` for automated computation".into(),
        };
    };
    let var = extract_kv(toks, "var").unwrap_or("x");
    let min = extract_kv(toks, "min")
        .and_then(|s| s.parse::<f64>().ok())
        .unwrap_or(0.0);
    let max = extract_kv(toks, "max")
        .and_then(|s| s.parse::<f64>().ok())
        .unwrap_or(std::f64::consts::TAU);
    let mode = extract_kv(toks, "mode").unwrap_or("steepest");
    let claimed_truth = extract_kv(toks, "truth").and_then(|s| s.parse::<f64>().ok());

    match mode {
        "steepest" => match numeric::find_steepest_points(expr, var, min, max, 256) {
            Ok(pts) if !pts.is_empty() => {
                if let Some(claimed) = claimed_truth {
                    let matched = pts.iter().any(|p| (p.x - claimed).abs() <= 1e-2);
                    if !matched {
                        let expected_xs = pts
                            .iter()
                            .map(|p| format!("{:.4}", p.x))
                            .collect::<Vec<_>>()
                            .join(", ");
                        return TruthVerdict::Refuted {
                            line,
                            reason: format!(
                                "claimed steepest point x={claimed} does not match computed steepest point(s) [{expected_xs}] for `{expr}`"
                            ),
                            expected: expected_xs,
                            got: format!("{claimed}"),
                            fix_hint: "Use the Truth Kernel's computed steepest x value instead of typing it manually.".into(),
                        };
                    }
                }
                TruthVerdict::Verified {
                    computed: Value::Points(pts.iter().map(|p| (p.x, p.slope)).collect()),
                    latex: None,
                    summary: format!(
                        "Computed {} steepest point(s) for `{expr}` on [{min:.3}, {max:.3}]",
                        pts.len()
                    ),
                }
            }
            Ok(_) => TruthVerdict::Unverified {
                reason: format!("no steepest points found for `{expr}`"),
            },
            Err(e) => TruthVerdict::Refuted {
                line,
                reason: format!("failed to evaluate `{expr}`: {e}"),
                expected: "valid 1D numeric expression".into(),
                got: expr.into(),
                fix_hint: "Check expression syntax and variable name.".into(),
            },
        },
        "root" | "roots" => match numeric::find_roots(expr, var, min, max, 256) {
            Ok(roots) => {
                if let Some(claimed) = claimed_truth {
                    let matched = roots.iter().any(|&r| (r - claimed).abs() <= 1e-2);
                    if !matched {
                        let expected_xs = roots
                            .iter()
                            .map(|r| format!("{r:.4}"))
                            .collect::<Vec<_>>()
                            .join(", ");
                        return TruthVerdict::Refuted {
                            line,
                            reason: format!(
                                "claimed root x={claimed} does not match computed roots [{expected_xs}]"
                            ),
                            expected: expected_xs,
                            got: format!("{claimed}"),
                            fix_hint: "Use a root computed by `truth::numeric::find_roots`.".into(),
                        };
                    }
                }
                TruthVerdict::Verified {
                    computed: Value::Points(roots.into_iter().map(|r| (r, 0.0)).collect()),
                    latex: None,
                    summary: format!("Computed roots for `{expr}` on [{min:.3}, {max:.3}]"),
                }
            }
            Err(e) => TruthVerdict::Refuted {
                line,
                reason: format!("failed to evaluate `{expr}`: {e}"),
                expected: "valid 1D numeric expression".into(),
                got: expr.into(),
                fix_hint: "Check expression syntax and variable name.".into(),
            },
        },
        _ => TruthVerdict::Unverified {
            reason: format!("unsupported numeric bet mode `{mode}`"),
        },
    }
}
