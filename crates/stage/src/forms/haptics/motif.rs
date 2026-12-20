use crate::form::{Block, FormCard, RendererKind, Senses};
use crate::ir::{Feel, Ir, Op, PulseKind};
use crate::script::{is_raw_vibration_spec, split_cue_anchor, words, RAW_VIBRATION_ERROR};

crate::form!(
    Motif,
    FormCard {
        id: "haptics.motif",
        senses: Senses::HAPTIC,
        renderer: RendererKind::Pulse,
        when_to_use: "Make a moment felt on the trackpad: a threshold crossed, a collision, a beat landing.",
        keywords: &["feel", "touch", "haptic", "tap", "pulse", "detent"],
        syntax_hint: "feel:heavy|sticky|snap|detent [AT_MS|@anchor] · tick|snap|thud|detent [AT_MS|@anchor] · at most 8 cues",
        example: "feel:heavy 0\nfeel:detent 250\nfeel:snap 500",
    },
    fn compile_to_ir(&self, block: &Block<'_>, ir: &mut Ir) {
        for (n, raw_line) in block.lines().take(8) {
            let (line, at) = split_cue_anchor(raw_line);
            let toks = words(line);
            if is_raw_vibration_spec(&toks) {
                ir.error(n, RAW_VIBRATION_ERROR);
                continue;
            }
            let w: Vec<&str> = toks.iter().map(String::as_str).collect();
            let (kind, feel) = match w.first().copied() {
                Some("tick") => (PulseKind::Tick, None),
                Some("snap") => (PulseKind::Snap, Some(Feel::Snap)),
                Some("thud") => (PulseKind::Thud, Some(Feel::Heavy)),
                Some("detent") => (PulseKind::Tick, Some(Feel::Detent)),
                Some(tok) if tok.starts_with("feel:") => {
                    let raw = &tok["feel:".len()..];
                    match Feel::parse(raw) {
                        Some(f) => (f.pulse_kind(), Some(f)),
                        None => {
                            ir.error(
                                n,
                                format!(
                                    "Unknown feel \"{raw}\". Use feel:heavy, feel:sticky, feel:snap, or feel:detent."
                                ),
                            );
                            continue;
                        }
                    }
                }
                _ => {
                    ir.warn(
                        n,
                        format!(
                            "Skipped \"{raw_line}\". Use feel:heavy|sticky|snap|detent or tick|snap|thud|detent."
                        ),
                    );
                    continue;
                }
            };
            let at_ms = match w.get(1) {
                None => 0,
                Some(t) => match t.parse::<u32>() {
                    Ok(ms) => ms,
                    Err(_) => {
                        ir.error(
                            n,
                            format!(
                                "Invalid onset \"{t}\". Pass a bare integer offset or @anchor with semantic feel:."
                            ),
                        );
                        continue;
                    }
                },
            };
            ir.push(Op::Pulse { at_ms, kind, feel, at });
        }
    }
);
