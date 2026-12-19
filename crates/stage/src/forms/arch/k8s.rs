use crate::form::{Block, FormCard, RendererKind, Senses};
use crate::ir::{Finding, Ir, Op, Place, Severity};
use crate::script::{split_cue_anchor, words};

crate::form!(
    K8s,
    FormCard {
        id: "arch.k8s",
        senses: Senses::VISUAL.and(Senses::MOTION),
        renderer: RendererKind::Scene,
        when_to_use: "Show how traffic reaches pods in a Kubernetes cluster: ingress, services, deployments and what fails.",
        keywords: &["kubernetes", "k8s", "pod", "pods", "deployment", "ingress", "cluster", "kubectl"],
        syntax_hint: "deploy NAME xREPLICAS · svc NAME -> DEPLOY · ingress HOST -> SVC · fail NAME",
        example: "deploy web x3\nsvc web-svc -> web\ningress shop.example -> web-svc\nfail web",
    },
    fn compile_to_ir(&self, block: &Block<'_>, ir: &mut Ir) {
        for (name, d) in [
            ("k8s-deploy", "M12 2l9 5v10l-9 5-9-5V7z"),
            ("k8s-svc", "M4 8h16v8H4z"),
            ("k8s-ingress", "M2 12h20M16 6l6 6-6 6"),
        ] {
            ir.push(Op::Glyph { name: name.into(), view_box: [0.0, 0.0, 24.0, 24.0], d: d.into() });
        }
        for (n, raw_line) in block.lines() {
            let (line, at) = split_cue_anchor(raw_line);
            let toks = words(line);
            let w: Vec<&str> = toks.iter().map(String::as_str).collect();
            match w.as_slice() {
                ["deploy", name, rest @ ..] => {
                    let replicas = rest.first().and_then(|r| r.strip_prefix('x')).unwrap_or("1");
                    ir.push(
                        Op::Put {
                            id: ir.id(name),
                            label: format!("{name} ×{replicas}"),
                            glyph: "k8s-deploy".into(),
                            place: Place::Auto,
                            feel: None,
                            at: None,
                        }
                        .with_anchor(at),
                    );
                }
                [kind @ ("svc" | "ingress"), name, "->", target] => {
                    ir.push(
                        Op::Put {
                            id: ir.id(name),
                            label: (*name).to_string(),
                            glyph: format!("k8s-{kind}"),
                            place: Place::Auto,
                            feel: None,
                            at: at.clone(),
                        },
                    );
                    ir.push(
                        Op::Link {
                            id: ir.id(&format!("{name}>{target}")),
                            from: ir.id(name),
                            to: ir.id(target),
                            label: String::new(),
                            at,
                        },
                    );
                }
                ["fail", name] => ir.push(
                    Op::Mark {
                        target: ir.id(name),
                        mark: "failing".into(),
                        why: None,
                        hidden: false,
                        at: None,
                    }
                    .with_anchor(at),
                ),
                _ => ir.warn(
                    n,
                    format!("Skipped \"{raw_line}\". Lines are deploy, svc, ingress or fail."),
                ),
            }
        }
    }

    fn audit(&self, block: &Block<'_>, ops: &[Op], out: &mut Vec<Finding>) {
        // Kubernetes meaning: only something deployed can fail. Dangling arrows are the kernel's job.
        for op in ops {
            if let Op::Mark { target, .. } = op {
                let is_deploy = ops
                    .iter()
                    .any(|o| matches!(o, Op::Put { id, glyph, .. } if id == target && glyph == "k8s-deploy"));
                if !is_deploy {
                    let bare = target.rsplit('.').next().unwrap_or(target);
                    let line = block
                        .lines()
                        .find_map(|(n, raw)| {
                            let (stripped, _) = split_cue_anchor(raw);
                            let toks = words(stripped);
                            (toks.len() == 2 && toks[0] == "fail" && toks[1] == bare).then_some(n)
                        })
                        .unwrap_or(0);
                    out.push(Finding {
                        severity: Severity::Error,
                        line,
                        message: format!("fail {target}: nothing with that name is deployed."),
                    });
                }
            }
        }
    }
);
