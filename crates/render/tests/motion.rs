//! The motion graph from source data to baked film, and the eyes that watch it.
use render::eyes_temporal::{review, TemporalCode};
use render::motion::{
    bake, eval_frame, property_index, Along, Anchor, Easing, ElementSpec, Kind, Layout, MoveSpec, ReachFor, RepeatSpec,
    Scene, SceneSpec, Shape, Value, PROPERTIES,
};

fn row(name: &str) -> usize {
    property_index(name).unwrap()
}

fn value(name: &str, raw: &str) -> (usize, Value) {
    (row(name), PROPERTIES[row(name)].kind.parse(raw).unwrap_or_else(|| panic!("{name} {raw}")))
}

fn thing(id: &str, shape: Shape, at: &str, set: &[(&str, &str)]) -> ElementSpec {
    let set = [("pos", at)].iter().chain(set).map(|(n, v)| value(n, v)).collect();
    ElementSpec { line: 1, id: id.into(), shape, set, on: None }
}

fn text(id: &str, words: &str, at: &str, set: &[(&str, &str)]) -> ElementSpec {
    thing(id, Shape::Text { text: words.into(), anchor: Anchor::Middle }, at, set)
}

/// `raw` is `to` or `from->to`.
fn go(target: &str, name: &str, start: f64, end: f64, raw: &str, ease: &str) -> MoveSpec {
    let kind: Kind = PROPERTIES[row(name)].kind;
    let (from, to) = raw.split_once("->").map_or((None, raw), |(a, b)| (Some(a), b));
    MoveSpec {
        line: 1,
        target: target.into(),
        property: row(name),
        start,
        end,
        from: from.map(|v| kind.parse(v).unwrap()),
        to: kind.parse(to).unwrap(),
        ease: Easing::parse(ease).unwrap(),
        along: None,
    }
}

fn compile(elements: Vec<ElementSpec>, moves: Vec<MoveSpec>, secs: Option<f64>) -> Scene {
    let (scene, issues) = Scene::compile(&SceneSpec { elements, moves, secs, ..SceneSpec::default() });
    assert!(issues.is_empty(), "{issues:?}");
    scene
}

fn ball() -> ElementSpec {
    thing("ball", Shape::Circle, "60,60", &[("r", "14")])
}

/// Everything at once: a ridden path, staggered copies, a limb that follows, a label carried along.
fn busy() -> SceneSpec {
    let curve = render::motion::path::through(&[[40.0, 200.0], [200.0, 60.0], [420.0, 180.0]], true, false);
    let mut label = text("name", "Rider", "0,-24", &[]);
    label.on = Some("ball".into());
    SceneSpec {
        secs: Some(5.0),
        elements: vec![
            ElementSpec { line: 1, id: "hill".into(), shape: Shape::Path(curve), set: vec![], on: None },
            ball(),
            label,
            thing("dot", Shape::Circle, "240,135", &[("r", "4"), ("fill", "good")]),
            thing(
                "arm",
                Shape::Limb { bones: [90.0, 80.0], reach: ReachFor::Element("ball".into()), pole: Some([240.0, 0.0]) },
                "240,250",
                &[],
            ),
        ],
        moves: vec![
            MoveSpec {
                along: Some(Along { path: "hill".into(), from: 0.0, to: 1.0, heading: true }),
                ..go("ball", "pos", 0.5, 3.5, "0,0", "linear")
            },
            go("dot", "scale", 0.0, 1.0, "0->1", "spring(180,12)"),
            go("dot", "fill", 1.0, 2.0, "good->bad", "easeInOut"),
        ],
        repeats: vec![RepeatSpec {
            line: 1,
            id: "ring".into(),
            source: "dot".into(),
            count: 8,
            layout: Layout::Ring { radius: 70.0 },
            stagger: 0.1,
            face: false,
        }],
        ..SceneSpec::default()
    }
}

#[test]
fn the_same_moment_is_the_same_frame_and_the_same_hash() {
    let (a, issues) = Scene::compile(&busy());
    assert!(issues.is_empty(), "{issues:?}");
    let (b, _) = Scene::compile(&busy());
    let mut hashes = std::collections::BTreeSet::new();
    for i in 0..=300 {
        let t = f64::from(i) / 60.0;
        let (x, y) = (eval_frame(&a, t), eval_frame(&b, t));
        assert_eq!((format!("{x:?}"), x.hash), (format!("{y:?}"), y.hash), "at {t}");
        hashes.insert(x.hash);
    }
    assert!(hashes.len() > 150, "motion changes the hash: {}", hashes.len());
    assert_eq!(eval_frame(&a, 4.5).hash, eval_frame(&a, 4.9).hash, "a held picture hashes the same");
    assert_eq!(eval_frame(&a, f64::NAN).hash, eval_frame(&a, 0.0).hash);
    assert_eq!(film_text(&a), film_text(&b));
}

fn film_text(scene: &Scene) -> String {
    format!("{:?}", bake(scene))
}

#[test]
fn copies_run_behind_a_label_rides_along_and_the_limb_keeps_hold() {
    let (scene, _) = Scene::compile(&busy());
    let frame = eval_frame(&scene, 0.35);
    let scales: Vec<f64> = frame.elements.iter().filter(|e| e.element.source == "dot").map(|e| e.number(row("scale"))).collect();
    assert_eq!(scales.len(), 8);
    assert!(scales[0] > scales[2] && scales[2] > scales[3] && scales[4] == 0.0, "each copy starts after the last: {scales:?}");
    for t in [0.0, 1.0, 2.2, 3.0, 5.0] {
        let frame = eval_frame(&scene, t);
        let by = |id: &str| frame.elements.iter().find(|e| e.element.id == id).unwrap();
        let (ball, name, limb) = (by("ball"), by("name"), by("arm").limb.unwrap());
        assert!((name.pos[0] - ball.pos[0]).abs() < 1e-9 && (name.pos[1] - ball.pos[1] + 24.0).abs() < 1e-9);
        let bone = |a: [f64; 2], b: [f64; 2]| (a[0] - b[0]).hypot(a[1] - b[1]);
        assert!((bone([240.0, 250.0], limb.joint) - 90.0).abs() < 1e-6 && (bone(limb.joint, limb.tip) - 80.0).abs() < 1e-6);
    }
}

/// Reads a baked channel the way the player does.
fn play(knots: &[f64], t: f64) -> f64 {
    let points: Vec<(f64, f64)> = knots.chunks(2).map(|c| (c[0], c[1])).collect();
    let next = points.partition_point(|(at, _)| *at <= t);
    match (next.checked_sub(1).map(|i| points[i]), points.get(next).copied()) {
        (Some((t0, v0)), Some((t1, v1))) => v0 + (v1 - v0) * (t - t0) / (t1 - t0),
        (Some((_, v)), None) | (None, Some((_, v))) => v,
        (None, None) => unreachable!(),
    }
}

#[test]
fn the_baked_film_stays_true_to_the_scene_and_small() {
    let mut spec = busy();
    spec.moves.push(go("ball", "opacity", 4.0, 4.0, "0.4", "linear"));
    spec.moves.push(go("name", "opacity", 2.0, 2.6, "0->1", "easeInOut"));
    let (scene, _) = Scene::compile(&spec);
    let film = bake(&scene);
    for i in 0..=1000 {
        let t = f64::from(i) / 200.0;
        for (part, now) in film.parts.iter().zip(&eval_frame(&scene, t).elements) {
            for (channel, want, slack) in [
                ("x", now.pos[0], 0.4),
                ("y", now.pos[1], 0.4),
                ("scale", now.number(row("scale")), 0.02),
                ("opacity", now.number(row("opacity")), 0.02),
                ("rotate", now.rotate, 1.5),
            ] {
                let rest = if matches!(channel, "scale" | "opacity") { 1.0 } else { 0.0 };
                let got = part.run.get(channel).map_or(*part.hold.get(channel).unwrap_or(&rest), |k| play(k, t));
                assert!((got - want).abs() < slack, "{} {channel} at {t}: {got} against {want}", part.id);
            }
        }
    }
    let ball = film.parts.iter().find(|p| p.id == "ball").unwrap();
    assert_eq!(ball.run["opacity"], [0.0, 1.0, 4.0, 1.0, 4.0, 0.4], "a cut is two values at one moment");
    let name = film.parts.iter().find(|p| p.id == "name").unwrap();
    assert_eq!(play(&name.run["opacity"], 1.99), 0.0, "what waits unseen does not creep into view");
    let knots: usize = film.parts.iter().flat_map(|p| p.run.values()).map(Vec::len).sum();
    assert!(knots < 1200, "{knots} numbers for a five second film");
    let dot = film.parts.iter().find(|p| p.id == "ring.0").unwrap();
    assert_eq!(dot.fill.first().map(|k| k.1.as_str()), Some("good"));
    assert_eq!(dot.fill.last().map(|k| (k.1.as_str(), k.3)), Some(("bad", 0.0)));
    assert_eq!(film.parts.iter().find(|p| p.id == "hill").unwrap().fill, [(0.0, "none".to_string(), "none".to_string(), 0.0)]);
}

#[test]
fn bad_source_is_named_and_the_rest_still_compiles() {
    let cases: Vec<(Vec<MoveSpec>, &str)> = vec![
        (vec![go("ghost", "pos", 0.0, 1.0, "9,9", "linear")], "Nothing is called"),
        (vec![go("ball", "size", 0.0, 1.0, "9", "linear")], "has no size"),
        (vec![go("ball", "pos", 0.0, 2.0, "9,9", "linear"), go("ball", "pos", 1.0, 3.0, "50,9", "linear")], "still moving"),
        (vec![go("ball", "pos", 0.0, 1.0, "9,9", "linear"), go("ball", "x", 1.0, 3.0, "50", "linear")], "at once"),
        (
            vec![MoveSpec {
                along: Some(Along { path: "road".into(), from: 0.0, to: 1.0, heading: false }),
                ..go("ball", "pos", 0.0, 1.0, "0,0", "linear")
            }],
            "No path is called",
        ),
    ];
    for (moves, want) in cases {
        let (scene, issues) = Scene::compile(&SceneSpec { elements: vec![ball()], moves, ..SceneSpec::default() });
        assert!(issues.iter().any(|i| i.broken && i.message.contains(want)), "{want}: {issues:?}");
        assert_eq!(scene.elements.len(), 1);
    }
    let circle = |id: &str, on: &str| ElementSpec { on: Some(on.into()), ..thing(id, Shape::Circle, "1,1", &[]) };
    let (scene, issues) =
        Scene::compile(&SceneSpec { elements: vec![circle("a", "b"), circle("b", "a")], ..SceneSpec::default() });
    assert!(issues.iter().any(|i| i.message.contains("in a circle")));
    eval_frame(&scene, 0.0);
}

fn codes(scene: &Scene) -> Vec<TemporalCode> {
    let found = review(scene);
    for f in &found {
        assert!(f.message.contains(" fix: ") && !f.message.contains('\n'), "{}", f.message);
        assert!(f.message.starts_with(f.code.as_str()), "{}", f.message);
    }
    found.into_iter().map(|f| f.code).collect()
}

/// A calm lesson: one thing moves, eased, under a label that stays long enough.
fn clean() -> (Vec<ElementSpec>, Vec<MoveSpec>) {
    (
        vec![ball(), text("say", "It falls faster and faster", "240,30", &[])],
        vec![
            go("say", "opacity", 0.0, 0.5, "0->1", "easeOut"),
            go("ball", "pos", 0.5, 2.5, "400,200", "easeInOut"),
            go("say", "opacity", 3.0, 3.5, "0", "easeIn"),
        ],
    )
}

#[test]
fn eyes_pass_a_calm_scene_and_catch_each_defect_put_into_it() {
    let (elements, moves) = clean();
    assert_eq!(codes(&compile(elements, moves, Some(4.0))), []);

    type Break = fn(&mut Vec<ElementSpec>, &mut Vec<MoveSpec>);
    let defects: [(TemporalCode, &str, Break); 13] = [
        (TemporalCode::Judder, "a move that starts somewhere else", |_, m| {
            m.push(go("ball", "pos", 3.0, 3.8, "100,60->60,60", "easeInOut"));
        }),
        (TemporalCode::Judder, "a move with no time to be seen", |_, m| m[1] = go("ball", "pos", 0.5, 0.6, "400,200", "easeInOut")),
        (TemporalCode::TextHold, "a label gone before it is read", |_, m| m[2] = go("say", "opacity", 0.9, 1.2, "0", "easeIn")),
        (TemporalCode::TextHold, "many words, little time", |e, _| {
            e[1] = text("say", "one two three four five six seven eight nine ten eleven twelve", "240,30", &[]);
        }),
        (TemporalCode::Easing, "constant speed into a dead stop", |_, m| m[1] = go("ball", "pos", 0.5, 2.5, "400,200", "linear")),
        (TemporalCode::Crowd, "a label over a label", |e, _| e.push(text("also", "Gravity pulls", "250,36", &[]))),
        (TemporalCode::Crowd, "too many movers", |e, m| {
            for i in 0..7 {
                let id = format!("m{i}");
                e.push(thing(&id, Shape::Circle, &format!("{},100", 40 + i * 50), &[]));
                m.push(go(&id, "y", 0.5, 2.0, "220", "easeInOut"));
            }
        }),
        (TemporalCode::Crowd, "too many labels", |e, _| {
            for i in 0..11 {
                e.push(text(&format!("l{i}"), "Label", &format!("{},{}", 60 + (i % 4) * 110, 90 + (i / 4) * 40), &[]));
            }
        }),
        (TemporalCode::Flash, "opacity on and off", |_, m| {
            for i in 0..10 {
                let t = f64::from(i) * 0.1;
                m.push(go("ball", "opacity", t, t + 0.1, if i % 2 == 0 { "0" } else { "1" }, "linear"));
            }
        }),
        (TemporalCode::Flash, "colour back and forth, as cuts", |_, m| {
            for i in 0..12 {
                let t = 0.5 + f64::from(i) * 0.12;
                m.push(go("ball", "fill", t, t, if i % 2 == 0 { "#ffffff" } else { "#000000" }, "linear"));
            }
        }),
        (TemporalCode::SmallText, "a label set too small", |e, _| {
            e[1] = text("say", "It falls faster and faster", "240,30", &[("size", "9")]);
        }),
        (TemporalCode::SmallText, "a label scaled too small", |e, _| {
            e[1] = text("say", "It falls faster and faster", "240,30", &[("scale", "0.5")]);
        }),
        (TemporalCode::Still, "nothing moves", |_, m| m.clear()),
    ];
    for (want, what, broken) in defects {
        let (mut elements, mut moves) = clean();
        broken(&mut elements, &mut moves);
        assert_eq!(codes(&compile(elements, moves, Some(4.0))), [want], "{what}");
    }
    let covered: std::collections::BTreeSet<_> = defects.iter().map(|(c, ..)| *c).collect();
    assert_eq!(covered.len(), TemporalCode::ALL.len());
}

#[test]
fn eyes_leave_deliberate_motion_alone() {
    let fine: Vec<(&str, Vec<ElementSpec>, Vec<MoveSpec>)> = vec![
        ("a cut on purpose", vec![ball()], vec![go("ball", "pos", 1.0, 1.0, "400,200", "linear"), go("ball", "r", 1.0, 2.0, "20", "ease")]),
        ("a fall that ends at its fastest", vec![ball()], vec![go("ball", "y", 0.2, 1.4, "230", "easeIn")]),
        ("a slow drift", vec![ball()], vec![go("ball", "pos", 0.0, 3.5, "120,60", "linear")]),
        ("a blink every half second", vec![ball()], (0..6).map(|i| {
            let t = f64::from(i) * 0.5;
            go("ball", "opacity", t, t + 0.5, if i % 2 == 0 { "0.2" } else { "1" }, "easeInOut")
        }).collect()),
        ("a label that comes late and stays", vec![text("end", "So the areas match", "240,100", &[])], vec![go("end", "opacity", 3.4, 3.9, "0->1", "easeOut")]),
        ("a label that grows in", vec![text("t", "Newton", "240,100", &[])], vec![go("t", "scale", 0.0, 0.8, "0->1", "spring")]),
    ];
    for (what, elements, moves) in fine {
        assert_eq!(codes(&compile(elements, moves, Some(4.0))), [], "{what}");
    }
    let (scene, _) = Scene::compile(&busy());
    assert_eq!(review(&scene).iter().map(|f| f.code).collect::<Vec<_>>(), [TemporalCode::Easing], "only the linear ride is rough");
}
