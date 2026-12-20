//! The existing `<didactum-quiz>` element, written as lines. `create_quiz` compiles through the
//! same function, so the JSON shape `kit.ts` reads has one producer.
use crate::form::{Block, FormCard, RendererKind, Senses};
use crate::ir::{Ir, KitTag, Op};
use serde_json::{json, Value};

pub struct Question<'a> {
    pub q: &'a str,
    pub options: Vec<&'a str>,
    pub answer: usize,
    pub explanation: &'a str,
    pub concept: &'a str,
}

/// The canonical bare array `[{q, options, answer, explanation, concept}]`.
pub fn kit_json(questions: &[Question<'_>]) -> Value {
    questions
        .iter()
        .map(|q| {
            json!({
                "q": q.q,
                "options": q.options,
                "answer": q.answer,
                "explanation": q.explanation,
                "concept": q.concept
            })
        })
        .collect()
}

crate::form!(
    Quiz,
    FormCard {
        id: "study.quiz",
        senses: Senses::VISUAL.and(Senses::INTERACTIVE),
        renderer: RendererKind::Kit,
        when_to_use: "Check understanding right after showing an idea, with the reason shown on each answer.",
        keywords: &["quiz", "test me", "check", "question", "practice"],
        syntax_hint: "q \"Question?\" | right answer* | wrong | wrong ; \"why\" · mark the correct option with a trailing *",
        example: "q \"What makes summer?\" | Axial tilt* | Distance to the Sun | Solar flares ; \"Tilt changes the angle of sunlight.\"",
    },
    fn compile_to_ir(&self, block: &Block<'_>, ir: &mut Ir) {
        let mut questions = Vec::new();
        for (n, line) in block.lines() {
            let Some(rest) = line.strip_prefix("q ") else {
                ir.warn(n, format!("Skipped \"{line}\". Lines start with q \"Question?\"."));
                continue;
            };
            let (head, why) = rest.split_once(';').unwrap_or((rest, ""));
            let mut parts = head.split('|').map(|p| p.trim().trim_matches('"'));
            let q = parts.next().unwrap_or("");
            let raw: Vec<&str> = parts.collect();
            let Some(answer) = raw.iter().position(|o| o.ends_with('*')) else {
                ir.error(n, "Mark the correct option with a trailing *.");
                continue;
            };
            if raw.len() < 2 {
                ir.error(n, "A question needs at least two options.");
                continue;
            }
            let options = raw.iter().map(|o| o.trim_end_matches('*').trim()).collect();
            questions.push(Question {
                q,
                options,
                answer,
                explanation: why.trim().trim_matches('"'),
                concept: "",
            });
        }
        if !questions.is_empty() {
            ir.push(Op::Embed {
                id: ir.id("quiz"),
                tag: KitTag::DidactumQuiz,
                json: kit_json(&questions),
            });
        }
    }
);
