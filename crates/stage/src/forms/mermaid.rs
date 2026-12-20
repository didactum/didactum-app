//! Mermaid diagram form backed by `render::diagram::render_mermaid` (`merman`).
use crate::form::{Block, FormCard, RendererKind, Senses};
use crate::ir::{Ir, Op, Place};

fn looks_like_stage_directive(line: &str) -> bool {
    let mut parts = line.split_whitespace();
    let Some(verb) = parts.next() else {
        return false;
    };
    let rest = line[verb.len()..].trim_start();
    // Never mistake Mermaid edges (`put --> B`, `link --> C`) for stage verbs.
    if rest.contains("-->")
        || rest.contains("---")
        || rest.contains("-.->")
        || rest.contains("==>")
        || rest.contains("->>")
    {
        return false;
    }
    match verb {
        "say" => rest.starts_with('"'),
        "sound" => matches!(rest.split_whitespace().next(), Some("rise" | "fall")),
        "mark" | "put" | "write" | "drop" => !rest.is_empty(),
        "link" => rest.contains("->"),
        "set" => rest.contains(':'),
        _ => false,
    }
}

fn summarize_mermaid_header(src: &str) -> String {
    for line in src.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with("%%") {
            continue;
        }
        let compact: String = trimmed.chars().take(48).collect();
        return format!("Mermaid: {compact}");
    }
    "Mermaid diagram".to_string()
}

crate::form!(
    Mermaid,
    FormCard {
        id: "mermaid",
        senses: Senses::VISUAL,
        renderer: RendererKind::Scene,
        when_to_use: "Draw flowcharts, sequence, state, class, ER, and process diagrams from Mermaid source.",
        keywords: &[
            "mermaid",
            "flowchart",
            "flow",
            "steps",
            "sequence",
            "state",
            "class",
            "process",
            "pipeline",
            "architecture",
            "er",
            "gantt",
        ],
        syntax_hint: "Standard Mermaid syntax: `flowchart LR` / `graph TD` / `sequenceDiagram` / `stateDiagram-v2` / `classDiagram`.",
        example: "flowchart LR\n  A[Start] --> B[Process]\n  B --> C[End]",
    },
    fn compile_to_ir(&self, block: &Block<'_>, ir: &mut Ir) {
        let trimmed = block.body.trim();
        if trimmed.is_empty() {
            return;
        }

        let non_empty: Vec<&str> = trimmed
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with("%%"))
            .collect();
        if non_empty.is_empty() {
            return;
        }
        if non_empty.len() == 1 && looks_like_stage_directive(non_empty[0]) {
            ir.warn(
                1,
                format!(
                    "Skipped \"{}\". Start a Mermaid block with a diagram header such as `flowchart LR`.",
                    non_empty[0]
                ),
            );
            return;
        }

        match render::diagram::render_mermaid(trimmed) {
            Ok(asset) => {
                let width = if asset.width > 0.0 { asset.width as f32 } else { 360.0 };
                let height = if asset.height > 0.0 { asset.height as f32 } else { 180.0 };
                ir.push(Op::Svg {
                    id: ir.id("diagram"),
                    label: summarize_mermaid_header(trimmed),
                    svg: asset.svg,
                    width,
                    height,
                    place: Place::Auto,
                    at: None,
                });
            }
            Err(err) => {
                ir.error(1, format!("Invalid Mermaid diagram: {err}"));
            }
        }
    }
);
