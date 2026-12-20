//! LaTeX math & chemical equation form backed by `render::math` (RaTeX outlined `<path>` SVG).
use crate::form::{Block, FormCard, RendererKind, Senses};
use crate::ir::{Ir, Op, Place, Rel};
use crate::script::split_cue_anchor;

fn looks_like_stage_directive(line: &str) -> bool {
    let mut parts = line.split_whitespace();
    let Some(verb) = parts.next() else {
        return false;
    };
    let rest = line[verb.len()..].trim_start();
    match verb {
        "say" => rest.starts_with('"'),
        "sound" => matches!(rest.split_whitespace().next(), Some("rise" | "fall")),
        "mark" | "put" | "link" | "write" | "drop" => !rest.is_empty(),
        "set" => rest.contains(':'),
        _ => false,
    }
}

fn strip_math_delimiters(raw: &str) -> &str {
    let s = raw.trim();
    if let Some(inner) = s.strip_prefix("$$").and_then(|t| t.strip_suffix("$$")) {
        return inner.trim();
    }
    if let Some(inner) = s.strip_prefix("\\[").and_then(|t| t.strip_suffix("\\]")) {
        return inner.trim();
    }
    if let Some(inner) = s.strip_prefix("\\(").and_then(|t| t.strip_suffix("\\)")) {
        return inner.trim();
    }
    if s.len() >= 2 && s.starts_with('$') && s.ends_with('$') {
        let inner = &s[1..s.len() - 1];
        if !inner.contains('$') {
            return inner.trim();
        }
    }
    s
}

crate::form!(
    Math,
    FormCard {
        id: "math",
        senses: Senses::VISUAL,
        renderer: RendererKind::Scene,
        when_to_use: "Typeset a derivation, formula, or chemical equation line by line using LaTeX math.",
        keywords: &[
            "math",
            "latex",
            "equation",
            "formula",
            "derivation",
            "algebra",
            "calculus",
            "proof",
            "fraction",
            "integral",
        ],
        syntax_hint: "One LaTeX equation per line (e.g. `x^2 - 4 = 0`, `\\frac{a}{b}`, `\\ce{H2O}`); optional trailing `@anchor`.",
        example: "x^2 - 4 = 0\n(x - 2)(x + 2) = 0\nx = \\pm 2",
    },
    fn compile_to_ir(&self, block: &Block<'_>, ir: &mut Ir) {
        let mut prev_id: Option<String> = None;
        let mut eq_idx: u32 = 0;

        for (n, raw_line) in block.lines() {
            if raw_line.starts_with('%') {
                continue;
            }
            if looks_like_stage_directive(raw_line) {
                ir.warn(
                    n,
                    format!(
                        "Skipped \"{raw_line}\". Math lines contain LaTeX expressions (e.g. x^2 - 4 = 0)."
                    ),
                );
                continue;
            }

            let (expr_part, at) = split_cue_anchor(raw_line);
            let cleaned = strip_math_delimiters(expr_part);
            if cleaned.is_empty() {
                continue;
            }

            match render::math::render_latex(cleaned) {
                Ok(asset) => {
                    eq_idx += 1;
                    let id = ir.id(&format!("eq{eq_idx}"));
                    // Stack up to 5 equations vertically per column, then start a new auto column
                    // so long derivations stay within stage bounds without clipping.
                    let place = match prev_id.as_ref() {
                        Some(prev) if !(eq_idx - 1).is_multiple_of(5) => {
                            Place::Rel { rel: Rel::Below, of: prev.clone() }
                        }
                        _ => Place::Auto,
                    };
                    let width = if asset.width > 0.0 { asset.width as f32 } else { 180.0 };
                    let height = if asset.height > 0.0 { asset.height as f32 } else { 48.0 };
                    ir.push(
                        Op::Svg {
                            id: id.clone(),
                            label: cleaned.to_string(),
                            svg: asset.svg,
                            width,
                            height,
                            place,
                            at: None,
                        }
                        .with_anchor(at),
                    );
                    prev_id = Some(id);
                }
                Err(err) => {
                    ir.error(
                        n,
                        format!("Line {n}: invalid LaTeX math \"{cleaned}\": {err}"),
                    );
                }
            }
        }
    }
);
