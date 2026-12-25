//! Checks that hold for every form, run over the reduced scene and its pinned layout.
//! A new form is covered at once for dangling references, overlap, clipping, and timing.
use crate::ir::{Finding, Op, Place, Severity};
use crate::layout::LayoutState;

pub fn generic(scene: &[(String, Op)]) -> Vec<Finding> {
    let layout = LayoutState::from_scene(scene);
    generic_with_layout(scene, &layout, &[])
}

pub fn generic_with_layout(
    scene: &[(String, Op)],
    layout: &LayoutState,
    form_findings: &[Finding],
) -> Vec<Finding> {
    let mut out = Vec::new();
    let has = |wanted: &str| {
        scene.iter().any(|(_, op)| {
            matches!(
                op,
                Op::Put { id, .. } | Op::Text { id, .. } | Op::Svg { id, .. } | Op::Handle { id, .. } if id == wanted
            )
        })
    };
    let already_flagged = |target: &str| {
        let bare = target.rsplit('.').next().unwrap_or(target);
        form_findings.iter().any(|f| {
            f.message.contains(target)
                || (!bare.is_empty() && bare != target && f.message.contains(bare))
        })
    };

    for (_, op) in scene {
        match op {
            Op::Link { from, to, .. } => {
                for end in [from, to] {
                    if !has(end) && !already_flagged(end) {
                        out.push(Finding {
                            severity: Severity::Error,
                            line: 0,
                            message: format!(
                                "An arrow points at \"{end}\", which is not on the stage."
                            ),
                        });
                    }
                }
            }
            Op::Put { id, glyph, place, .. } => {
                if !glyph.is_empty()
                    && !scene.iter().any(|(_, g)| matches!(g, Op::Glyph { name, .. } if name == glyph))
                {
                    out.push(Finding {
                        severity: Severity::Warn,
                        line: 0,
                        message: format!(
                            "\"{id}\" uses the symbol \"{glyph}\", which no form defined; it shows as a box."
                        ),
                    });
                }
                if let Place::Local { x, y } = place {
                    if !x.is_finite() || !y.is_finite() {
                        out.push(Finding {
                            severity: Severity::Error,
                            line: 0,
                            message: format!("\"{id}\" has a non-finite coordinate."),
                        });
                    }
                }
            }
            Op::Mark { target, .. } if !has(target) && !already_flagged(target) => {
                out.push(Finding {
                    severity: Severity::Error,
                    line: 0,
                    message: format!("A mark names \"{target}\", which is not on the stage."),
                });
            }
            Op::Note { id, dur_ms: 0, .. } => {
                out.push(Finding {
                    severity: Severity::Warn,
                    line: 0,
                    message: format!("Note \"{id}\" has zero duration and will not be heard."),
                });
            }
            _ => {}
        }
    }

    // Geometric audits over the pinned layout.
    let rects: Vec<_> = layout.rects().collect();
    for rect in &rects {
        // Placed nodes may run past the square: the view fits what is drawn. Coordinates a
        // form chose itself may not.
        if rect.local && rect.clips_stage() {
            let (x0, y0, x1, y1) = rect.bounds();
            out.push(Finding {
                severity: Severity::Warn,
                line: 0,
                message: format!(
                    "\"{}\" clips outside stage bounds ({x0:.0}..{x1:.0}, {y0:.0}..{y1:.0}).",
                    rect.id
                ),
            });
        }
        if let Some(parent) = rect.inside_of.as_deref().and_then(|p| layout.get(p)) {
            if rect.spills(parent) {
                out.push(Finding {
                    severity: Severity::Warn,
                    line: 0,
                    message: format!("\"{}\" spills out of \"{}\".", rect.id, parent.id),
                });
            }
        }
    }
    for i in 0..rects.len() {
        for j in (i + 1)..rects.len() {
            let (a, b) = (rects[i], rects[j]);
            if layout.is_inside(&a.id, &b.id) || layout.is_inside(&b.id, &a.id) {
                continue;
            }
            let ratio = a.overlap_ratio(b);
            if ratio > 0.01 {
                let severity = if ratio > 0.5 { Severity::Error } else { Severity::Warn };
                out.push(Finding {
                    severity,
                    line: 0,
                    message: format!(
                        "\"{}\" overlaps \"{}\" ({:.0}% of smaller box).",
                        a.id,
                        b.id,
                        ratio * 100.0
                    ),
                });
            }
        }
    }

    out
}
