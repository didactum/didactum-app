//! A subset of Strudel mini-notation: one cycle of steps, `~` is a rest.
use crate::form::{Block, FormCard, RendererKind, Senses};
use crate::ir::{Ir, Op};
use crate::script::{option, split_cue_anchor, words};

fn hz(note: &str) -> Option<f32> {
    let mut chars = note.chars();
    let semis = match chars.next()?.to_ascii_lowercase() {
        'c' => 0,
        'd' => 2,
        'e' => 4,
        'f' => 5,
        'g' => 7,
        'a' => 9,
        'b' => 11,
        _ => return None,
    };
    let rest: String = chars.collect();
    let (sharp, octave) = match rest.strip_prefix('#') {
        Some(o) => (1, o),
        None => (0, rest.as_str()),
    };
    let octave: i32 = octave.parse().ok()?;
    Some(440.0 * 2f32.powf(((octave - 4) * 12 + semis + sharp - 9) as f32 / 12.0))
}

crate::form!(
    Strudel,
    FormCard {
        id: "audio.strudel",
        senses: Senses::AUDIO,
        renderer: RendererKind::Score,
        when_to_use: "Let the learner hear a pattern: a rhythm, a melody, an interval or a ratio as sound.",
        keywords: &["rhythm", "melody", "beat", "music", "hear", "sound", "interval", "chord", "tempo"],
        syntax_hint: "note \"c4 e4 ~ g4\" [cycle:MS] [voice:sine|square|triangle] [@anchor] · one line per voice, ~ rests",
        example: "note \"c4 e4 g4 c5\" cycle:1600\nnote \"c3 ~ g3 ~\" cycle:1600 voice:triangle",
    },
    fn compile_to_ir(&self, block: &Block<'_>, ir: &mut Ir) {
        for (n, raw_line) in block.lines() {
            let (line, at) = split_cue_anchor(raw_line);
            let toks = words(line);
            let w: Vec<&str> = toks.iter().map(String::as_str).collect();
            let ["note", pattern, ..] = w.as_slice() else {
                ir.warn(n, format!("Skipped \"{raw_line}\". Lines start with note \"...\"."));
                continue;
            };
            let cycle: u32 = option(&toks, "cycle").and_then(|c| c.parse().ok()).unwrap_or(2000);
            let voice = option(&toks, "voice").unwrap_or("sine");
            let steps: Vec<&str> = pattern.split_whitespace().collect();
            let step_ms = cycle / steps.len().max(1) as u32;
            for (i, step) in steps.iter().enumerate() {
                if *step == "~" {
                    continue;
                }
                match hz(step) {
                    Some(hz) => ir.push(Op::Note {
                        id: ir.id(&format!("v{n}n{i}")),
                        at_ms: i as u32 * step_ms,
                        dur_ms: step_ms,
                        hz,
                        voice: voice.into(),
                        at: at.clone(),
                    }),
                    None => ir.error(
                        n,
                        format!("\"{step}\" is not a note. Write notes like c4, f#3, or ~ for a rest."),
                    ),
                }
            }
        }
    }
);
