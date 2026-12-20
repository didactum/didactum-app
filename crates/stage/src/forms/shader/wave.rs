use crate::form::{Block, FormCard, RendererKind, Senses};
use crate::ir::{Ir, Op};

crate::form!(
    Wave,
    FormCard {
        id: "shader.wave",
        senses: Senses::VISUAL.and(Senses::MOTION).and(Senses::INTERACTIVE),
        renderer: RendererKind::Field,
        when_to_use: "Show a field that varies over space and time: interference, standing waves, diffusion, potential.",
        keywords: &["wave", "interference", "field", "ripple", "standing wave", "diffraction"],
        syntax_hint: "field EXPR over x, y, t and your parameters · NAME = VALUE defines a parameter the learner can drag",
        example: "k = 6\nw = 2\nfield sin(k*x - w*t) + sin(k*y - w*t)",
    },
    fn compile_to_ir(&self, block: &Block<'_>, ir: &mut Ir) {
        let mut params = Vec::new();
        for (n, line) in block.lines() {
            if let Some(expr) = line.strip_prefix("field ") {
                ir.push(Op::Field {
                    id: ir.id("field"),
                    expr: expr.trim().to_string(),
                    params: params.clone(),
                });
            } else if let Some((name, value)) = line.split_once('=') {
                match value.trim().parse::<f64>() {
                    Ok(value) => params.push((name.trim().to_string(), value)),
                    Err(_) => ir.error(n, format!("\"{}\" is not a number.", value.trim())),
                }
            } else {
                ir.warn(n, format!("Skipped \"{line}\". Write NAME = VALUE or field EXPR."));
            }
        }
    }
);
