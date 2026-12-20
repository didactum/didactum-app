use crate::form::{Block, FormCard, RendererKind, Senses};
use crate::ir::{Ir, Op, Place};
use crate::script::{split_cue_anchor, words};

crate::form!(
    Molecule,
    FormCard {
        id: "chem.molecule",
        senses: Senses::VISUAL,
        renderer: RendererKind::Scene,
        when_to_use: "Draw a small molecule as atoms and bonds so the learner can count bonds and see its shape.",
        keywords: &["molecule", "bond", "atom", "structure", "lewis", "organic"],
        syntax_hint: "atom ID ELEMENT · bond A B [2|3]",
        example: "atom o O\natom h1 H\natom h2 H\nbond o h1\nbond o h2",
    },
    fn compile_to_ir(&self, block: &Block<'_>, ir: &mut Ir) {
        for (n, raw_line) in block.lines() {
            let (line, at) = split_cue_anchor(raw_line);
            let toks = words(line);
            let w: Vec<&str> = toks.iter().map(String::as_str).collect();
            match w.as_slice() {
                ["atom", id, element] => ir.push(
                    Op::Put {
                        id: ir.id(id),
                        label: (*element).to_string(),
                        glyph: String::new(),
                        place: Place::Auto,
                        feel: None,
                        at: None,
                    }
                    .with_anchor(at),
                ),
                ["bond", a, b, rest @ ..] => ir.push(
                    Op::Link {
                        id: ir.id(&format!("{a}-{b}")),
                        from: ir.id(a),
                        to: ir.id(b),
                        label: rest.first().copied().unwrap_or("").to_string(),
                        at: None,
                    }
                    .with_anchor(at),
                ),
                _ => ir.warn(n, format!("Skipped \"{raw_line}\". Lines are atom or bond.")),
            }
        }
    }
);
