//! Plain-words animated explainers: `crate::explainer` reads, places and times the words, and
//! `render::motion` plays the result.
use crate::explainer::{lower, parse};
use crate::form::{Block, FormCard, RendererKind, Senses};
use crate::ir::{Ir, KitTag, Op};
use render::motion::{bake, Scene};

crate::form!(
    Explainer,
    FormCard {
        id: "explainer",
        senses: Senses::VISUAL.and(Senses::MOTION).and(Senses::INTERACTIVE),
        renderer: RendererKind::Kit,
        when_to_use: "Explain an idea in plain words: things appear, connect and change, with layout and timing done for you.",
        keywords: &["explainer", "concept", "conceptual", "overview", "vectors", "axes"],
        syntax_hint: "show box|badge|circle|text|equation|arrow ID \"words\" [at left|right|top|bottom] · show 3d-axes|3d-vector|3d-sphere|3d-cone|3d-curve.. ID (x,y,z) · connect a -> b \"why\" · highlight a · morph a \"new\" · hide a · together { .. } · narrate \"..\" · pause 2 · layout row|column|grid · camera yaw 35 pitch 22",
        example: "show circle sun \"Sun\"\nshow box leaf \"Leaf\"\nshow badge sugar \"Sugar\"\nnarrate \"Light reaches the leaf.\"\nconnect sun -> leaf \"light\"\ntogether {\n  connect leaf -> sugar \"builds\"\n  highlight leaf\n}",
    },
    fn compile_to_ir(&self, block: &Block<'_>, ir: &mut Ir) {
        let script = parse(block.lines());
        for note in &script.diagnostics {
            ir.warn(note.line, note.message.clone());
        }
        let Some((spec, notes)) = lower(&script) else { return };
        for note in notes {
            ir.warn(note.line, note.message);
        }
        let (scene, issues) = Scene::compile(&spec);
        for issue in issues {
            ir.warn(issue.line, issue.message);
        }
        for finding in render::eyes_temporal::review(&scene) {
            ir.warn(finding.line, finding.message);
        }
        if let Ok(json) = serde_json::to_value(bake(&scene)) {
            ir.push(Op::Embed { id: ir.id("explainer"), tag: KitTag::DidactumMotion, json });
        }
    }
);
