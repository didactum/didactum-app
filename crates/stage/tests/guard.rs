use stage::api::tools_list;
use stage::form::RendererKind;
use stage::registry::INDEX_BUDGET_CHARS;
use stage::*;

struct Collect(Vec<StageDelta>);
impl StageHost for Collect {
    fn deliver(&mut self, delta: &StageDelta) {
        self.0.push(delta.clone());
    }
}

/// The one guard every form passes through. A form that breaks a rule fails here by name;
/// nobody writes a test per form.
#[test]
fn every_form_keeps_its_card_honest_and_its_example_compiles_clean() {
    let reg = registry();
    let mut seen = std::collections::BTreeSet::new();
    for (path_id, form) in reg.entries() {
        let card = form.card();
        assert_eq!(card.id, *path_id, "the id is the file path under src/forms/");
        assert!(seen.insert(card.id), "{}: duplicate id", card.id);
        assert!(
            card.id
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '.' || c == '-'),
            "{}",
            card.id
        );
        assert!(
            card.when_to_use.len() <= 140
                && !card.when_to_use.contains('\n')
                && card.when_to_use.ends_with('.'),
            "{}: when_to_use is one short sentence",
            card.id
        );
        assert!(
            card.syntax_hint.len() <= 320,
            "{}: syntax_hint ({} bytes)",
            card.id,
            card.syntax_hint.len()
        );
        assert!(
            card.example.len() <= 400,
            "{}: example ({} bytes)",
            card.id,
            card.example.len()
        );
        assert!(
            !card.keywords.is_empty() && card.keywords.iter().all(|k| *k == k.to_lowercase()),
            "{}: keywords",
            card.id
        );

        let mut session = Session::new("guard");
        session.feed(&format!("@{}\n{}\n", card.id, card.example));
        session.finish();
        assert!(
            session.findings().is_empty(),
            "{}: its own example has findings: {:?}",
            card.id,
            session.findings()
        );
        let drawn: Vec<_> = session
            .scene()
            .iter()
            .map(|(_, op)| op)
            .filter(|op| !matches!(op, Op::Frame { .. } | Op::Glyph { .. }))
            .collect();
        assert!(!drawn.is_empty(), "{}: the example draws nothing", card.id);
        for op in drawn {
            let accent = matches!(op.renderer(), None | Some(RendererKind::Pulse | RendererKind::Score));
            assert!(
                accent || op.renderer() == Some(card.renderer),
                "{}: {op:?} is not a {:?} op",
                card.id,
                card.renderer
            );
        }
    }
    assert!(reg.index(Senses::ALL).len() <= INDEX_BUDGET_CHARS);
}

#[test]
fn tools_json_stays_under_1800_bytes_with_aim_first() {
    let tools = tools_list();
    let arr = tools["tools"].as_array().unwrap();
    let names: Vec<_> = arr.iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["stage_show", "stage_find", "stage_look"]);

    let raw_len = TOOLS_JSON.trim().len();
    let compact = serde_json::to_string(arr).unwrap();
    assert!(raw_len <= 1800, "raw TOOLS_JSON is {raw_len} B (> 1800 B)");
    assert!(compact.len() <= 1800, "compact tools.json is {} B (> 1800 B)", compact.len());

    let show = &arr[0];
    let required: Vec<_> = show["inputSchema"]["required"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert_eq!(required.first().copied(), Some("aim"), "aim must be first required param");
    assert_eq!(required, ["aim", "form", "source"]);

    assert!(primer("load_skill").contains("load_skill"));
    assert!(!primer("load_skill").contains("stage_find"));
}

const SCRIPT: &str = "scene \"Why pods restart\"\nput user \"Learner\"\n@arch.k8s shop\ndeploy web x3\nsvc web-svc -> web\n@end\nlink user -> shop.web-svc \"request\"\n@audio.strudel\nnote \"c4 e4 ~ g4\" cycle:1200\nbeat\n@study.quiz\nq \"What routes traffic?\" | Service* | Pod ; \"A service load-balances pods.\"\n";

#[test]
fn a_stream_cut_anywhere_draws_the_same_stage_and_never_runs_half_a_line() {
    let mut whole = Session::new("s");
    whole.feed(SCRIPT);
    whole.finish();
    assert!(whole.findings().is_empty(), "{:?}", whole.findings());

    for cut in 1..SCRIPT.len() {
        if !SCRIPT.is_char_boundary(cut) {
            continue;
        }
        let mut split = Session::new("s");
        let first = split.feed(&SCRIPT[..cut]);
        if !SCRIPT[..cut].contains('\n') {
            assert!(first.is_empty(), "cut {cut}: ops before any line ended");
        }
        split.feed(&SCRIPT[cut..]);
        split.finish();
        assert_eq!(split.scene(), whole.scene(), "cut at {cut}");
        assert_eq!(split.source(), whole.source());
        assert!(split.log().iter().enumerate().all(|(i, d)| d.seq == i as u32 + 1));
    }

    // Incremental delta append, upsert, drop, multi-block isolation, and Clear replace.
    let mut s = Session::new("s");
    let a = s.feed("put a \"A\"\n");
    let b = s.feed("put b \"B\" right-of a\n");
    assert_eq!((a.len(), a[0].seq, a[0].ops.len(), b[0].seq, b[0].ops.len()), (1, 1, 1, 2, 1));
    assert_eq!(s.feed("put a \"Alpha\"\n")[0].ops.len(), 1);
    assert_eq!(s.scene().iter().filter(|(_, op)| op.key() == Some("a")).count(), 1);
    s.feed("drop a\nput a \"A\"\n");
    assert!(s
        .scene()
        .iter()
        .any(|(_, op)| matches!(op, Op::Put { id, label, .. } if id == "a" && label == "A")));
    s.feed("@audio.strudel\nnote \"c4\"\n@audio.strudel\nnote \"e4\"\n");
    assert_eq!(s.scene().iter().filter(|(_, op)| matches!(op, Op::Note { .. })).count(), 2);
    let quiz = s.feed("@study.quiz\nq \"A?\" | yes* | no\nq \"B?\" | no | yes*\n");
    assert!(quiz.iter().any(|d| d.frame == "quiz" && d.ops.contains(&Op::Clear)));
    let embeds: Vec<_> = s
        .scene()
        .iter()
        .filter_map(|(_, op)| match op {
            Op::Embed { json, .. } => Some(json),
            _ => None,
        })
        .collect();
    assert_eq!((embeds.len(), embeds[0].as_array().map(Vec::len)), (1, Some(2)));
}

#[test]
fn unknown_form_and_deduplicated_line_numbered_audit_findings() {
    let mut s = Session::new("s");
    s.feed("@arch.kubernetes\nput web \"web\"\n");
    s.finish();
    let findings = s.findings();
    assert_eq!((findings.len(), findings[0].severity, findings[0].line), (1, Severity::Error, 1));
    assert!(findings[0].message.contains("arch.k8s"), "{}", findings[0].message);
    assert!(s.scene().iter().any(|(_, op)| op.key() == Some("web")));

    // Form audit carries exact line number (line 3: `fail api`), and generic audit does NOT
    // duplicate the `k8s.api` mark finding while still catching `k8s.nowhere` link target.
    let mut s = Session::new("s");
    s.feed("@k8s\nsvc api -> nowhere\nfail api\n");
    s.finish();
    let findings = s.findings();
    let fail_hits: Vec<_> = findings.iter().filter(|f| f.message.contains("k8s.api")).collect();
    assert_eq!(fail_hits.len(), 1, "should not duplicate fail api finding: {findings:?}");
    assert_eq!(fail_hits[0].line, 3, "form audit must carry exact script line");
    assert!(
        findings.iter().any(|f| f.message.contains("\"k8s.nowhere\", which is not on the stage")),
        "{findings:?}"
    );
}

#[test]
fn pedagogy_anchor_word_hooks_and_cue_modifiers() {
    let mut s = Session::new("p-anchor");
    s.feed(concat!(
        "put a \"LHS\"\n",
        "write s4 \"$(a+b)\\cdot 0 = b\\cdot 0$\" @z\n",
        "say \"Step five divides by a minus b. Which is [zero]{z}.\"\n",
        "sound fall @z\n",
        "mark a @z\n",
        "@haptics.motif\n",
        "tick 250\n",
        "feel:snap @z\n",
    ));
    s.finish();
    assert!(s.findings().is_empty(), "{:?}", s.findings());

    let say = s
        .scene()
        .iter()
        .find_map(|(_, op)| match op {
            Op::Say { text, anchors } => Some((text, anchors)),
            _ => None,
        })
        .expect("say op");
    assert_eq!(say.0, "Step five divides by a minus b. Which is zero.");
    let z = say.1.get("z").expect("anchor z");
    assert_eq!(z.word, "zero");
    let sliced: String = say.0.chars().skip(z.start).take(z.end - z.start).collect();
    assert_eq!(sliced, "zero");

    // Verify LaTeX backslash survived `words()`.
    assert!(s
        .scene()
        .iter()
        .any(|(_, op)| matches!(op, Op::Text { id, text, at, .. } if id == "s4" && text.contains("\\cdot") && at.as_deref() == Some("z"))));

    // Verify cue hooks attached cleanly without breaking bare numeric timing.
    assert!(s
        .scene()
        .iter()
        .any(|(_, op)| matches!(op, Op::Note { voice, at, .. } if voice == "fall" && at.as_deref() == Some("z"))));
    assert!(s
        .scene()
        .iter()
        .any(|(_, op)| matches!(op, Op::Mark { target, mark, at, .. } if target == "a" && mark == "spotlight" && at.as_deref() == Some("z"))));
    assert!(s
        .scene()
        .iter()
        .any(|(_, op)| matches!(op, Op::Pulse { at_ms: 250, kind: PulseKind::Tick, at: None, .. })));
    assert!(s
        .scene()
        .iter()
        .any(|(_, op)| matches!(op, Op::Pulse { at_ms: 0, kind: PulseKind::Snap, feel: Some(Feel::Snap), at: Some(a), .. } if a == "z")));
}

#[test]
fn pedagogy_beat_wait_gate_is_distinct_from_timed_beat() {
    let mut s = Session::new("p-gate");
    s.feed("put bet \"your bet\" as:handle\nbeat\nbeat wait:bet\nsay \"Reveal.\"\n");
    s.finish();
    assert!(s.findings().is_empty(), "{:?}", s.findings());
    let beats: Vec<_> = s
        .scene()
        .iter()
        .filter_map(|(_, op)| match op {
            Op::Beat { n } => Some(("beat", *n, "")),
            Op::Gate { n, wait } => Some(("gate", *n, wait.as_str())),
            _ => None,
        })
        .collect();
    assert_eq!(beats, vec![("beat", 1, ""), ("gate", 2, "bet")]);
    let map = eyes::text_map(s.scene());
    assert!(map.contains("-- beat 1 --") && map.contains("-- gate 2 wait:bet --"));

    let mut bad = Session::new("p-gate-bad");
    bad.feed("beat wait:\n");
    bad.finish();
    assert_eq!(bad.findings().len(), 1);
    assert_eq!(bad.findings()[0].severity, Severity::Error);
}

#[test]
fn pedagogy_hidden_lie_never_leaks_why_before_reveal() {
    let secret = "Dividing by a - b divides by zero.";
    let mut s = Session::new("p-lie");
    s.feed(&format!(
        "write s4 \"(a+b)(a-b)=b(a-b)\"\nwrite s5 \"a+b=b\" below s4\nmark s5 lie why:\"{secret}\"\nsay \"Find the illegal step.\"\nbeat wait:lie\n"
    ));
    s.finish();
    assert!(s.findings().is_empty(), "{:?}", s.findings());

    // Pre-reveal outputs must NOT leak `why` or expose `s5` as the lie.
    let pre_map = eyes::text_map(s.scene());
    assert!(!pre_map.contains(secret), "text_map leaked why: {pre_map}");
    assert!(!pre_map.contains("mark s5 lie"), "text_map exposed lie target: {pre_map}");
    let pre_transcript = page::transcript(s.scene());
    assert!(!pre_transcript.contains(secret), "transcript leaked why: {pre_transcript}");

    // Saved page keeps the rationale inside the JSON delta log (hidden: true), NOT in <noscript>.
    let html = page::stage_html(&s, "2 = 1", "en", "ltr");
    let noscript = html.split("<noscript>").nth(1).unwrap();
    assert!(!noscript.contains(secret));
    assert!(html.contains("\"hidden\":true") && html.contains(secret));

    // After reveal, resolution is visible.
    s.feed("mark s5 reveal\n");
    let post_map = eyes::text_map(s.scene());
    assert!(post_map.contains(secret), "post-reveal text_map should include resolution: {post_map}");

    // `mark ID lie` without `why` emits a warning while keeping `hidden: true`.
    let mut no_why = Session::new("p-lie-nowhy");
    no_why.feed("put a \"A\"\nmark a lie\n");
    no_why.finish();
    assert_eq!(no_why.findings().len(), 1);
    assert_eq!(no_why.findings()[0].severity, Severity::Warn);
    assert!(no_why.scene().iter().any(|(_, op)| op.is_hidden_lie()));
}

#[test]
fn pedagogy_semantic_feel_accepts_verbs_and_rejects_raw_vibration() {
    let mut ok = Session::new("p-feel");
    ok.feed(concat!(
        "put hill \"Energy\" as:handle feel:heavy\n",
        "set hill feel:snap x:0\n",
        "@haptics.motif\n",
        "feel:heavy 0\n",
        "feel:sticky 100\n",
        "feel:snap 200\n",
        "feel:detent 300\n",
        "detent 400\n",
    ));
    ok.finish();
    assert!(ok.findings().is_empty(), "{:?}", ok.findings());
    let feels: Vec<_> = ok
        .scene()
        .iter()
        .filter_map(|(_, op)| match op {
            Op::Pulse { feel, .. } => *feel,
            _ => None,
        })
        .collect();
    assert_eq!(feels, [Feel::Heavy, Feel::Sticky, Feel::Snap, Feel::Detent, Feel::Detent]);

    // Reject raw ms/Hz vibration specs on both board and haptics.motif.
    for bad_script in [
        "@haptics.motif\nvibrate 200ms\n",
        "@haptics.motif\nbuzz 180hz\n",
        "@haptics.motif\ntick 120ms\n",
        "@haptics.motif\nsnap freq:220\n",
        "vibrate 150ms\n",
        "set x hz:180\n",
        "put x \"X\" dur:90ms\n",
    ] {
        let mut s = Session::new("p-raw");
        s.feed(bad_script);
        s.finish();
        let errs: Vec<_> = s.findings().into_iter().filter(|f| f.severity == Severity::Error).collect();
        assert!(!errs.is_empty(), "expected rejection for: {bad_script:?}");
        assert!(errs[0].message.contains("feel:"), "error should point to feel:: {}", errs[0].message);
        assert!(
            !s.scene().iter().any(|(_, op)| matches!(op, Op::Pulse { .. })),
            "rejected raw vibration must not emit Pulse: {bad_script:?}"
        );
    }
}

#[test]
fn pedagogy_stage_interaction_formatter_is_compact_deterministic_and_leak_safe() {
    let bet = format_stage_interaction(
        "s1",
        &StageInteraction::Bet {
            id: "bet".into(),
            choice: Some("top".into()),
            value: Some(1.5704),
            truth: Some("0".into()),
            gap: Some(1.5704),
        },
    );
    assert_eq!(bet, "[STAGE] s1 prediction id=bet choice=top value=1.57 truth=0 gap=1.57");

    // Pre-reveal lie miss must NOT leak `why`.
    let lie_hidden = format_stage_interaction(
        "s1",
        &StageInteraction::LieHunt {
            target: "s4".into(),
            spotted: false,
            misses: 1,
            revealed: false,
            why: Some("Divided by zero".into()),
        },
    );
    assert_eq!(lie_hidden, "[STAGE] s1 lie target=s4 outcome=missed misses=1");
    assert!(!lie_hidden.contains("Divided by zero"));

    let lie_spotted = format_stage_interaction(
        "s1",
        &StageInteraction::LieHunt {
            target: "s5".into(),
            spotted: true,
            misses: 1,
            revealed: true,
            why: Some("Divided\nby zero".into()),
        },
    );
    assert_eq!(
        lie_spotted,
        "[STAGE] s1 lie target=s5 outcome=spotted misses=1 why=\"Divided by zero\""
    );

    let slider = format_stage_interaction(
        "s1",
        &StageInteraction::SliderTrace {
            id: "wave".into(),
            param: "k".into(),
            start: 1.0,
            end: 3.0,
            min_seen: Some(0.5),
            max_seen: Some(3.5),
            moves: 7,
        },
    );
    assert_eq!(slider, "[STAGE] s1 slider id=wave param=k start=1 end=3 range=0.5..3.5 moves=7");

    let multi = format_stage_interactions(
        "s1",
        &[
            StageInteraction::Action {
                id: "game".into(),
                value: Some("gave up".into()),
                moves: 5,
            },
            StageInteraction::Bet {
                id: "b1".into(),
                choice: Some("even".into()),
                value: None,
                truth: Some("odd".into()),
                gap: None,
            },
        ],
    );
    assert_eq!(
        multi,
        "[STAGE] s1 action id=game value=\"gave up\" moves=5\n[STAGE] s1 prediction id=b1 choice=even truth=odd"
    );
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tag {
    Think,
    Stage,
    Tool,
}
static ROUTES: &[Route<Tag>] = &[
    Route {
        key: Tag::Think,
        open: &["<think", "<thought", "<|thought|>"],
        close: &["</think>", "</thought>", "<|/thought|>"],
        stream: true,
        swallow_stray_close: true,
        nestable: false,
    },
    Route {
        key: Tag::Stage,
        open: &["<stage"],
        close: &["</stage>"],
        stream: true,
        swallow_stray_close: false,
        nestable: false,
    },
    Route {
        key: Tag::Tool,
        open: &["<didactum_tool", "<explainer_json"],
        close: &["</didactum_tool>", "</explainer_json>"],
        stream: false,
        swallow_stray_close: false,
        nestable: false,
    },
];

fn route_chunks(chunks: &[&str]) -> (String, String, String, Vec<Piece<Tag>>) {
    let mut router = TagRouter::new(ROUTES);
    let mut out = Vec::new();
    for chunk in chunks {
        router.push(chunk, &mut out);
    }
    router.finish(&mut out);
    let (mut text, mut think, mut stage) = (String::new(), String::new(), String::new());
    for piece in &out {
        match piece {
            Piece::Text(t) => text.push_str(t),
            Piece::Inner(Tag::Think, t) => think.push_str(t),
            Piece::Inner(Tag::Stage, t) => stage.push_str(t),
            _ => {}
        }
    }
    (text, think, stage, out)
}

#[test]
fn tag_router_survives_1_byte_splits_nesting_and_mid_block_cancel() {
    let full = concat!(
        "</think>Hi <think>plan <think>nested</think>",
        "<|thought|>ok<|/thought|>",
        "Look: <stage id=\"orbit\">\nput sun \"Sun\"\n</stage> a < b ",
        "<didactum_tool>{\"name\":\"x\"}</didactum_tool> done <stagecraft>",
        " 日本<think>x</think>語"
    );
    let whole = route_chunks(&[full]);
    assert_eq!(whole.0, "Hi Look:  a < b  done <stagecraft> 日本語");
    assert_eq!(whole.1, "plan <think>nestedokx");
    assert_eq!(whole.2, "\nput sun \"Sun\"\n");
    assert!(whole.3.contains(&Piece::Open(Tag::Stage, "id=\"orbit\"".into())));
    assert!(whole.3.contains(&Piece::Close(Tag::Tool, "{\"name\":\"x\"}".into())));

    // Adversarial 1-char / 1-byte-at-a-time streaming (char slices cover multi-byte UTF-8).
    let single_chars: Vec<&str> = full
        .char_indices()
        .map(|(i, c)| &full[i..i + c.len_utf8()])
        .collect();
    let streamed = route_chunks(&single_chars);
    assert_eq!((&streamed.0, &streamed.1, &streamed.2), (&whole.0, &whole.1, &whole.2));

    // Line-by-line <stage> emission BEFORE closing </stage> arrives, and cancel preserves ops.
    let mut router = TagRouter::new(ROUTES);
    let mut session = Session::new("cancel-test");
    let mut chat = String::new();
    let stream_text = "Intro <stage>\nput a \"A\"\nput b \"B\" right-of a\nput c \"C";
    let mut saw_a_before_close = false;
    for (i, c) in stream_text.char_indices() {
        let mut pieces = Vec::new();
        router.push(&stream_text[i..i + c.len_utf8()], &mut pieces);
        for p in pieces {
            match p {
                Piece::Text(t) => chat.push_str(&t),
                Piece::Inner(Tag::Stage, t) => {
                    session.feed(&t);
                    if session.scene().iter().any(|(_, op)| op.key() == Some("a")) {
                        saw_a_before_close = true;
                    }
                }
                _ => {}
            }
        }
    }
    assert!(router.is_inside() && router.active_key() == Some(Tag::Stage));
    assert!(saw_a_before_close, "put a must emit before </stage>");
    assert_eq!(chat, "Intro ");
    let mut tail = Vec::new();
    router.finish(&mut tail);
    assert_eq!(tail.last(), Some(&Piece::Unclosed(Tag::Stage, String::new())));
    // Already-emitted ops (`a` and `b`) remain cleanly preserved on cancel!
    assert!(session.scene().iter().any(|(_, op)| op.key() == Some("a")));
    assert!(session.scene().iter().any(|(_, op)| op.key() == Some("b")));
    assert!(!session.scene().iter().any(|(_, op)| op.key() == Some("c")));

    // Partial close tag `</sta` at EOF must neither leak into chat nor feed garbage to Stage.
    let cut_close = route_chunks(&["Hi <stage>\nput a \"A\"\n</sta"]);
    assert_eq!(cut_close.0, "Hi ");
    assert_eq!(cut_close.2, "\nput a \"A\"\n");

    // Cross-route literal inside <think> never opens <stage> or leaks to chat.
    let cross = route_chunks(&["<think>I will write <stage>put x \"X\"</stage></think>Ready"]);
    assert_eq!(cross.0, "Ready");
    assert_eq!(cross.2, "");

    // Parity with crates/tutor's ThinkSplitter + ExternalActionFilter fixtures.
    let think_fixture = route_chunks(&[
        "<thi", "nk>plan: 2 < 3, ", "so go</th", "ink>The answ", "er is 4. a <", "b",
    ]);
    assert_eq!(think_fixture.0, "The answer is 4. a <b");
    assert_eq!(think_fixture.1, "plan: 2 < 3, so go");
    let stray = route_chunks(&["reasoning...</think>Answer."]);
    assert_eq!(stray.0, "reasoning...Answer.");
    let explainer = route_chunks(&[
        "Here is your lesson! ",
        "<explainer",
        "_json>{\"title\":\"Waves\",\"html\":\"<p>Hi</p>\"}",
        "</explainer_",
        "json> Hope that helps!",
    ]);
    assert_eq!(explainer.0, "Here is your lesson!  Hope that helps!");
    assert!(explainer
        .3
        .contains(&Piece::Close(Tag::Tool, "{\"title\":\"Waves\",\"html\":\"<p>Hi</p>\"}".into())));
}

#[test]
fn pinned_layout_never_jumps_and_audits_overlap_and_clipping() {
    let mut s = Session::new("layout-pin");
    s.feed("put a \"First\"\n");
    let pin_a = s.layout().get("a").unwrap().clone();
    s.feed("put b \"Second\" right-of a\nput c \"Third\" below a\nput a \"First!\"\n");
    let pin_a_after = s.layout().get("a").unwrap().clone();
    assert_eq!((pin_a.x, pin_a.y), (pin_a_after.x, pin_a_after.y), "pinned node must not jump");
    assert!(s.findings().is_empty(), "well-spaced nodes should be clean: {:?}", s.findings());

    // A grown label keeps its top left corner and pushes what is in its way, so nothing overlaps.
    s.feed("put a \"First Much Longer Label That Needs A Second Line Of Its Own\"\n");
    let pin_a_grown = s.layout().get("a").unwrap().clone();
    assert!(pin_a_grown.w > pin_a.w && pin_a_grown.h > pin_a.h);
    assert_eq!((pin_a.bounds().0, pin_a.bounds().1), (pin_a_grown.bounds().0, pin_a_grown.bounds().1));
    assert!(s.findings().is_empty(), "growth makes room: {:?}", s.findings());

    // Direct overlap + out-of-bounds clipping audit.
    let mut layout = LayoutState::new();
    let p1 = Op::Put {
        id: "p1".into(),
        label: "Alpha".into(),
        glyph: String::new(),
        place: Place::Local { x: 200.0, y: 200.0 },
        feel: None,
        at: None,
    };
    let p2 = Op::Put {
        id: "p2".into(),
        label: "Beta".into(),
        glyph: String::new(),
        place: Place::Local { x: 205.0, y: 205.0 },
        feel: None,
        at: None,
    };
    let clip = Op::Put {
        id: "edge".into(),
        label: "Clipped".into(),
        glyph: String::new(),
        place: Place::Local { x: 995.0, y: 200.0 },
        feel: None,
        at: None,
    };
    let scene = vec![(String::new(), p1), (String::new(), p2), (String::new(), clip)];
    for (f, op) in &scene {
        layout.apply(f, op);
    }
    let findings = audit::generic_with_layout(&scene, &layout, &[]);
    assert!(findings.iter().any(|f| f.message.contains("overlaps")), "{findings:?}");
    assert!(findings.iter().any(|f| f.message.contains("clips outside stage bounds")), "{findings:?}");

    let report = eyes::audit_report(&findings, &layout);
    assert!(report.contains("!") && report.contains("edge"), "{report}");
}

#[test]
fn three_tools_serve_any_number_of_forms() {
    let mut stages = Stages::default();
    let mut host = Collect(Vec::new());
    let call = |stages: &mut Stages, host: &mut Collect, name: &str, args: serde_json::Value| {
        stages.handle(StageRequest::from_call(name, args).unwrap(), host)
    };

    // Discovery funnel via stage_find.
    let families = call(&mut stages, &mut host, "stage_find", serde_json::json!({ "need": "" }));
    assert!(families.text.contains("arch: k8s\n") && families.text.contains("\nboard\n"));
    let family = call(&mut stages, &mut host, "stage_find", serde_json::json!({ "need": "arch" }));
    assert!(family.text.starts_with("arch.k8s: Show how traffic"));
    let card = call(&mut stages, &mut host, "stage_find", serde_json::json!({ "need": "arch.k8s" }));
    assert!(card.text.contains("Syntax: deploy NAME") && card.text.contains("svc web-svc -> web"));
    let search = call(
        &mut stages,
        &mut host,
        "stage_find",
        serde_json::json!({ "need": "hear an interval" }),
    );
    assert_eq!(search.text.lines().count(), 1);
    assert!(search.text.starts_with("audio.strudel"));

    // Show, append, replace, look (summary + audit), and better_form_hint.
    let hint_show = call(
        &mut stages,
        &mut host,
        "stage_show",
        serde_json::json!({
            "aim": "Explain kubernetes pod routing",
            "form": "board",
            "source": "put pod \"Pod\""
        }),
    );
    assert!(hint_show.ok);
    assert_eq!(hint_show.rev, Some(1));
    assert!(hint_show.better_form_hint.as_deref().is_some_and(|h| h.contains("arch.k8s")));

    let first = call(
        &mut stages,
        &mut host,
        "stage_show",
        serde_json::json!({
            "aim": "Show how traffic hits pods in a cluster",
            "form": "board",
            "source": SCRIPT
        }),
    );
    assert!(first.ok && first.fix.is_empty(), "{first:?}");
    let id = first.stage_id.clone().unwrap();

    let appended = call(
        &mut stages,
        &mut host,
        "stage_show",
        serde_json::json!({
            "aim": "Add haptic beat feedback",
            "form": "haptics.motif",
            "source": "feel:heavy 0\nfeel:snap 400",
            "id": id,
            "edit": "append"
        }),
    );
    assert!(appended.ok && appended.rev == Some(2), "{appended:?}");

    let look = call(
        &mut stages,
        &mut host,
        "stage_look",
        serde_json::json!({ "stage_id": id, "mode": "summary" }),
    );
    assert!(look.text.contains("[shop] arch.k8s") && look.text.contains("400ms snap"));
    assert_eq!(LookMode::default(), LookMode::Summary);

    let audit_look = call(
        &mut stages,
        &mut host,
        "stage_look",
        serde_json::json!({ "stage_id": id, "mode": "audit" }),
    );
    assert!(audit_look.text.contains("audit: clean"));

    // Sequence numbers for a given stage never skip across append/replace.
    let s2_deltas: Vec<_> = host.0.iter().filter(|d| d.stage_id == id).collect();
    assert!(s2_deltas.windows(2).all(|w| w[1].seq == w[0].seq + 1), "{s2_deltas:?}");

    // Saved page holds script, delta log, and transcript without breaking out of <script>.
    let html = page::stage_html(stages.session(&id).unwrap(), "Why pods restart", "en", "ltr");
    assert!(
        html.contains("text/x-didactum-stage")
            && html.contains("svc web-svc -> web")
            && html.contains("<h1>Why pods restart</h1>")
    );
    assert!(
        !html[html.find("<script type=\"application/json\">").unwrap() + 10..]
            .contains("</script><script")
    );

    // Replace keeps stage id & monotonic seq while clearing old objects and bumping rev.
    let replaced = call(
        &mut stages,
        &mut host,
        "stage_show",
        serde_json::json!({
            "aim": "Start fresh on the same stage id",
            "form": "board",
            "source": "put fresh \"Fresh\"",
            "id": id,
            "edit": "replace"
        }),
    );
    assert!(replaced.ok && replaced.rev == Some(3), "{replaced:?}");
    let s2_after_replace: Vec<_> = host.0.iter().filter(|d| d.stage_id == id).collect();
    assert!(s2_after_replace.windows(2).all(|w| w[1].seq == w[0].seq + 1));
    assert!(!stages.session(&id).unwrap().scene().iter().any(|(_, op)| op.key() == Some("user")));
    assert!(stages.session(&id).unwrap().scene().iter().any(|(_, op)| op.key() == Some("fresh")));

    // Remove clears the stage from the registry.
    let removed = call(
        &mut stages,
        &mut host,
        "stage_show",
        serde_json::json!({
            "aim": "Clear finished stage",
            "form": "board",
            "source": "",
            "id": id,
            "edit": "remove"
        }),
    );
    assert!(removed.ok && stages.session(&id).is_none());
}

#[test]
fn p0_empirical_normalizations_overlay_ops_dedup_and_offline_page() {
    // 1. `@form ` prefix strip + all 5 board.rs normalizers.
    let mut s = Session::new("p0-norm");
    let deltas = s.feed(concat!(
        "scene \"P0\"\n",
        "@form board\n",
        "put pivot \"Pivot\" as:anchor\n",
        "put d1 as:box below:pivot\n",
        "put t1 as:handle below:pivot\n",
        "put dr \"DR\" below-right-of pivot\n",
        "put dl \"DL\" below-left-of pivot\n",
        "put ar \"AR\" above-right-of pivot\n",
        "put al \"AL\" above-left-of pivot\n",
        "write line3 \"Self\" below line3\n",
        "mark d1 spot\n",
        "mark line3 lie why:\"HIDDEN_LIE_REASON\"\n",
    ));
    assert!(!deltas.is_empty());
    let scene = s.scene();
    let has_op = |pred: &dyn Fn(&Op) -> bool| scene.iter().any(|(_, op)| pred(op));

    // `@form board` stripped `@form ` and opened the `board` frame (namespacing ids as `board.*`).
    // Optional label omitted -> defaults to "", colon form below:pivot -> Place::Rel.
    assert!(has_op(&|op| matches!(
        op,
        Op::Put { id, label, place: Place::Rel { rel: Rel::Below, of }, .. }
            if id == "board.d1" && label.is_empty() && of == "board.pivot"
    )), "{scene:?}");
    assert!(has_op(&|op| matches!(
        op,
        Op::Handle { id, label, .. } if id == "board.t1" && label.is_empty()
    )), "{scene:?}");
    // Four diagonal placements preserved as distinct Rel variants.
    assert!(has_op(&|op| matches!(op, Op::Put { id, place: Place::Rel { rel: Rel::BelowRightOf, .. }, .. } if id == "board.dr")));
    assert!(has_op(&|op| matches!(op, Op::Put { id, place: Place::Rel { rel: Rel::BelowLeftOf, .. }, .. } if id == "board.dl")));
    assert!(has_op(&|op| matches!(op, Op::Put { id, place: Place::Rel { rel: Rel::AboveRightOf, .. }, .. } if id == "board.ar")));
    assert!(has_op(&|op| matches!(op, Op::Put { id, place: Place::Rel { rel: Rel::AboveLeftOf, .. }, .. } if id == "board.al")));
    // Self-referential placement -> Place::Auto.
    assert!(has_op(&|op| matches!(op, Op::Text { id, place: Place::Auto, .. } if id == "board.line3")));
    // `spot` -> `spotlight`.
    assert!(has_op(&|op| matches!(op, Op::Mark { target, mark, .. } if target == "board.d1" && mark == "spotlight")));

    // 2. Universal overlay ops without `@end` inside specialized `@form` blocks.
    let mut ov = Session::new("p0-overlay");
    ov.feed(concat!(
        "@shader.wave\n",
        "k = 2\n",
        "say \"Look at the [wave]{w}.\"\n",
        "sound rise @w\n",
        "mark k spotlight\n",
        "beat wait:kslider\n",
        "field sin(k * x)\n",
        "put kslider \"k\" as:slider min:0 max:4 start:2\n",
    ));
    ov.finish();
    assert!(ov.scene().iter().any(|(f, op)| f == "wave" && matches!(op, Op::Field { .. })),
        "overlay ops must keep @shader.wave open so `field` still compiles there: {:?}", ov.scene());
    assert!(ov.scene().iter().any(|(f, op)| f.is_empty() && matches!(op, Op::Say { .. })));
    assert!(ov.scene().iter().any(|(f, op)| f.is_empty() && matches!(op, Op::Gate { wait, .. } if wait == "kslider")));
    assert!(ov.scene().iter().any(|(f, op)| f.is_empty() && matches!(op, Op::Handle { id, value, .. } if id == "kslider" && (*value - 2.0).abs() < 1e-6)));

    // 3. StageBlockDeduper suppresses identical consecutive blocks (even with trailing newline)
    // while streaming divergent blocks and prose-separated repeats immediately.
    let mut dedup = StageBlockDeduper::new();
    let mut out = String::new();
    dedup.open();
    dedup.push("scene \"A\"\nput x \"X\"\n", |c| out.push_str(c));
    assert!(!dedup.close(|c| out.push_str(c)));
    assert_eq!(out, "scene \"A\"\nput x \"X\"\n");

    let mut dup_out = String::new();
    dedup.open();
    dedup.push("\nscene \"A\"\n", |c| dup_out.push_str(c));
    dedup.push("put x \"X\"\n", |c| dup_out.push_str(c));
    assert!(dedup.close(|c| dup_out.push_str(c)));
    assert!(dup_out.is_empty(), "identical consecutive block with trailing newline must be dropped");

    let mut div_out = String::new();
    dedup.open();
    dedup.push("scene \"A\"\nput x \"X\"\n", |c| div_out.push_str(c));
    assert!(div_out.is_empty(), "held only while matching prefix");
    dedup.push("put y \"Y\"\n", |c| div_out.push_str(c));
    assert_eq!(div_out, "scene \"A\"\nput x \"X\"\nput y \"Y\"\n");
    assert!(!dedup.close(|c| div_out.push_str(c)));

    dedup.note_text("After prose explanation:");
    let mut after_prose = String::new();
    dedup.open();
    dedup.push("scene \"A\"\nput x \"X\"\nput y \"Y\"\n", |c| after_prose.push_str(c));
    assert!(!dedup.close(|c| after_prose.push_str(c)));
    assert_eq!(after_prose, "scene \"A\"\nput x \"X\"\nput y \"Y\"\n");

    // 4. Persisted v<n>/index.html is completely self-contained (zero external URLs, no lie leak).
    let html = page::stage_html(&s, "P0", "en", "ltr");
    assert!(!html.contains("http://") && !html.contains("https://"), "stage HTML must have zero external URLs");
    assert!(html.contains("<script type=\"text/x-didactum-stage\">"));
    assert!(html.contains("<script type=\"application/json\">"));
    assert!(html.contains("<noscript>"));
    let noscript = html
        .split("<noscript>")
        .nth(1)
        .and_then(|rest| rest.split("</noscript>").next())
        .expect("noscript transcript");
    assert!(!noscript.contains("HIDDEN_LIE_REASON"), "transcript must not leak hidden lie reason");
}

#[test]
fn non_nestable_routes_close_on_first_close_tag_and_drop_partial_trailing_open() {
    // Defect #10: `<think><think>plan</think>The answer is 4.` must close at the FIRST `</think>`.
    let think = route_chunks(&["<think><think>plan</think>The answer is 4."]);
    assert_eq!(think.0, "The answer is 4.");
    assert_eq!(think.1, "<think>plan");

    // 1-byte split parity for non-nestable <think> and literal `<stage ` inside `<stage>`.
    let stage_lit = "<stage>\nwrite t \"literal <stage inside\"\n</stage>Visible chat.";
    let chars: Vec<&str> = stage_lit
        .char_indices()
        .map(|(i, c)| &stage_lit[i..i + c.len_utf8()])
        .collect();
    let streamed = route_chunks(&chars);
    assert_eq!(streamed.0, "Visible chat.");
    assert!(streamed.2.contains("literal <stage inside"));

    // Defect #11: Normal finish drops incomplete trailing `<stag` / `<stage id="x"` fragments
    // instead of leaking raw partial tag syntax into visible chat.
    let partial_name = route_chunks(&["Hello world <stag"]);
    assert_eq!(partial_name.0, "Hello world ");
    let partial_attrs = route_chunks(&["Hello world <stage id=\"x\""]);
    assert_eq!(partial_attrs.0, "Hello world ");
    // Plain math trailing `<` is still preserved.
    let plain_lt = route_chunks(&["a <"]);
    assert_eq!(plain_lt.0, "a <");
}

#[test]
fn stage_html_escapes_html_comment_and_script_close_as_valid_json() {
    // Defect #5: `<!--` and `</script>` inside stage ops must produce valid JSON in `stage_html`
    // that round-trips cleanly through `serde_json` without HTML script breakout.
    let mut s = Session::new("json-escape");
    s.feed("scene \"HTML <!-- comments --> & </script>\"\nwrite t \"HTML comments start with <!-- and end </script>\"\n");
    s.finish();
    let html = page::stage_html(&s, "Comments", "en", "ltr");

    // Extract the embedded JSON block.
    let json_start = html
        .find("<script type=\"application/json\">")
        .expect("json script tag")
        + "<script type=\"application/json\">".len();
    let json_end = json_start + html[json_start..].find("</script>").expect("json script close");
    let raw_json = &html[json_start..json_end];

    assert!(!raw_json.contains("<!--"), "raw HTML comment must be escaped in script JSON");
    assert!(!raw_json.contains("</"), "raw </ must be escaped in script JSON");
    assert!(!raw_json.contains("<\\!--"), "invalid JSON escape <\\!-- must never be emitted");

    let parsed: Vec<stage::StageDelta> =
        serde_json::from_str(raw_json).expect("embedded stage JSON must be valid JSON");
    assert_eq!(parsed, s.log());

    // Source extraction also round-trips `<!--` and `</script>` cleanly (Defect #7).
    let extracted = page::extract_stage_source(&html).expect("extracted stage source");
    assert!(extracted.contains("HTML comments start with <!-- and end </script>"));
}

#[test]
fn stage_wire_json_matches_runtime_contract_for_gate_reveal_and_detent() {
    let mut s = Session::new("wire-contract");
    s.feed(concat!(
        "put a \"A\"\n",
        "beat\n",
        "put b \"B\"\n",
        "put bob \"Bob\" as:handle feel:detent\n",
        "beat wait:bob\n",
        "mark b lie why:\"Divided by zero.\"\n",
        "mark b reveal\n",
    ));
    s.finish();

    let deltas = serde_json::to_value(s.log()).expect("serialize deltas");
    let ops: Vec<&serde_json::Value> = deltas
        .as_array()
        .expect("array of deltas")
        .iter()
        .flat_map(|d| d["ops"].as_array().into_iter().flatten())
        .collect();

    assert!(ops.iter().any(|op| op["op"] == "gate" && op["n"] == 2 && op["wait"] == "bob"));
    assert!(ops.iter().any(|op| op["op"] == "handle" && op["id"] == "bob" && op["feel"] == "detent"));
    assert!(ops.iter().any(|op| {
        op["op"] == "mark" && op["target"] == "b" && op["mark"] == "lie" && op["hidden"] == true
    }));
    assert!(ops.iter().any(|op| {
        op["op"] == "mark"
            && op["target"] == "b"
            && op["mark"] == "reveal"
            && op.get("hidden").is_none()
    }));
}

#[test]
fn stages_bounds_enforce_lru_eviction_id_length_and_source_limits() {
    let mut stages = Stages::default();
    let mut host = Collect(Vec::new());

    // 1. Over-long id (> 128 chars) rejected cleanly.
    let long_id = "x".repeat(stage::api::MAX_STAGE_ID_CHARS + 1);
    let req_long_id = StageRequest::StageShow {
        aim: "Test".into(),
        form: "board".into(),
        source: "put a \"A\"".into(),
        id: Some(long_id.clone()),
        edit: None,
    };
    assert!(req_long_id.validate().is_err());
    let resp = stages.handle(req_long_id, &mut host);
    assert!(!resp.ok);

    // 2. Over-sized source (> 64 KiB) rejected cleanly.
    let big_src = format!("write a \"{}\"", "z".repeat(stage::api::MAX_SOURCE_BYTES + 16));
    let req_big = StageRequest::StageShow {
        aim: "Test".into(),
        form: "board".into(),
        source: big_src,
        id: None,
        edit: None,
    };
    assert!(req_big.validate().is_err());
    assert!(!stages.handle(req_big, &mut host).ok);

    // 3. Over-many lines (> 500) rejected cleanly.
    let many_lines = (0..=stage::api::MAX_SOURCE_LINES)
        .map(|i| format!("put n{i} \"N{i}\""))
        .collect::<Vec<_>>()
        .join("\n");
    let req_lines = StageRequest::StageShow {
        aim: "Test".into(),
        form: "board".into(),
        source: many_lines,
        id: None,
        edit: None,
    };
    assert!(req_lines.validate().is_err());
    assert!(!stages.handle(req_lines, &mut host).ok);

    // 4. LRU eviction caps live sessions at MAX_SESSIONS and retains recently accessed sessions.
    for i in 0..stage::api::MAX_SESSIONS {
        let r = stages.handle(
            StageRequest::StageShow {
                aim: "Fill".into(),
                form: "board".into(),
                source: format!("put n{i} \"N{i}\""),
                id: Some(format!("sess-{i}")),
                edit: None,
            },
            &mut host,
        );
        assert!(r.ok);
    }
    assert_eq!(stages.session_count(), stage::api::MAX_SESSIONS);

    // Touch sess-0 via stage_look so sess-1 becomes the LRU victim.
    let look0 = stages.handle(
        StageRequest::StageLook {
            stage_id: "sess-0".into(),
            mode: stage::api::LookMode::Summary,
            beat: None,
        },
        &mut host,
    );
    assert!(look0.ok);

    // Insert one more session: sess-1 evicted, sess-0 retained, count stays capped.
    let extra = stages.handle(
        StageRequest::StageShow {
            aim: "Overflow".into(),
            form: "board".into(),
            source: "put z \"Z\"".into(),
            id: Some("sess-overflow".into()),
            edit: None,
        },
        &mut host,
    );
    assert!(extra.ok);
    assert_eq!(stages.session_count(), stage::api::MAX_SESSIONS);
    assert!(stages.session("sess-0").is_some(), "recently looked session must not be evicted");
    assert!(stages.session("sess-1").is_none(), "least-recently-used session must be evicted");
    assert!(stages.session("sess-overflow").is_some());
}

#[test]
#[allow(clippy::approx_constant)]
fn board_set_merges_existing_handles_and_puts_without_clobbering_fields() {
    let mut s = Session::new("merge-set");
    s.feed(concat!(
        "put bet \"your bet\" as:handle min:0 max:6.28 start:1.57\n",
        "put box \"Box\" feel:heavy\n",
        "set bet feel:snap x:0\n",
        "set box color:red\n",
    ));
    s.finish();

    let bet = s
        .scene()
        .iter()
        .find_map(|(_, op)| match op {
            Op::Handle { id, min, max, value, label, feel, .. } if id == "bet" => {
                Some((*min, *max, *value, label.clone(), *feel))
            }
            _ => None,
        })
        .expect("bet handle present");
    assert_eq!(bet.0, 0.0);
    assert!((bet.1 - 6.28).abs() < 1e-6, "set must preserve handle max:6.28, got {}", bet.1);
    assert_eq!(bet.2, 0.0);
    assert_eq!(bet.3, "your bet", "set must preserve handle label");
    assert_eq!(bet.4, Some(stage::ir::Feel::Snap));

    // `set box color:red` on a Put must keep it a Put, never turning it into a 0..1 slider!
    assert!(
        s.scene().iter().any(|(_, op)| matches!(op, Op::Put { id, label, .. } if id == "box" && label == "Box")),
        "set on a Put must preserve Put kind: {:?}",
        s.scene()
    );
    assert!(
        !s.scene().iter().any(|(_, op)| matches!(op, Op::Handle { id, .. } if id == "box")),
        "set on a Put without numeric keys must not create a Handle"
    );
}

#[test]
fn tag_router_finish_preserves_short_prose_lt_tails_while_dropping_stage_partials() {
    // Defect G: replies ending in `c <d`, `a <e`, `r <s`, or `foo <di` must not lose their tail.
    for prose in ["c <d", "a <e", "r <s", "foo <di", "bar <ex", "x < 5", "y <"] {
        let mut router = TagRouter::new(&[
            Route {
                key: 1u8,
                open: &["<didactum_tool"],
                close: &["</didactum_tool>"],
                stream: false,
                swallow_stray_close: false,
                nestable: false,
            },
            Route {
                key: 2u8,
                open: &["<explainer_json"],
                close: &["</explainer_json>"],
                stream: false,
                swallow_stray_close: false,
                nestable: false,
            },
            Route {
                key: 3u8,
                open: &["<stage"],
                close: &["</stage>"],
                stream: true,
                swallow_stray_close: true,
                nestable: false,
            },
        ]);
        let mut pieces = Vec::new();
        router.push(prose, &mut pieces);
        router.finish(&mut pieces);
        let text: String = pieces
            .into_iter()
            .filter_map(|p| match p {
                Piece::Text(t) => Some(t),
                _ => None,
            })
            .collect();
        assert_eq!(text, prose, "prose tail `{prose}` must not be dropped");
    }
}

#[test]
fn extract_stage_source_round_trips_literal_escapes_and_closing_tags_verbatim() {
    // Defect H: literal `\u003c/`, `<\/`, `</script>`, and `<!--` must survive stage_html -> extract_stage_source byte-for-byte.
    let tricky = "scene \"Escapes\"\nwrite a \"literal \\u003c/ and <\\/ and </script> and <!--\"\n";
    let mut s = Session::new("roundtrip");
    s.feed(tricky);
    s.finish();
    let html = page::stage_html(&s, "Escapes", "en", "ltr");
    let extracted = page::extract_stage_source(&html).expect("extracted source");
    assert_eq!(extracted, tricky);
}

#[test]
fn kinetic_form_compiles_schema_enforces_bounds_and_streams_safely() {
    // Registry auto-discovery and kebab-case KitTag wire format.
    assert!(registry().get("kinetic").is_some());
    assert_eq!(serde_json::to_value(KitTag::DidactumKinetic).unwrap(), serde_json::json!("didactum-kinetic"));

    let script = concat!(
        "@kinetic\n",
        "bg #080a14\n",
        "view 640 360\n",
        "bpm 120\n",
        "grain on\n",
        "slider twist 0..90 = 30 label:\"Twist\"\n",
        "shape petal petal w:12 h:28 grad:#38bdf8->#a78bfa glow:6 blend:screen opacity:0.9\n",
        "repeat bloom petal count:36 layout:spiral spacing:10 facing_out:true hue_from:180 hue_to:320 scale_step:0.98\n",
        "bars sort [3, 1, 4, 1, 5] beats:1 hue_from:190 hue_to:300\n",
        "steps sort [[3,1,4,1,5],[1,1,3,4,5]]\n",
        "motion bloom spin beats:4 by:360 ease:in_out stagger:one_by_one trail:12 gap:0.03\n",
        "react bloom on:slider:twist do:scale amount:1.25 sound:bell\n",
        "react bloom on:audio:low do:pulse amount:0.4 sound:kick\n",
        "react bloom on:key:space do:flash\n",
        "say \"Watch the golden angle unfold.\"\n",
    );

    let mut whole = Session::new("k-whole");
    whole.feed(script);
    whole.finish();
    assert!(whole.findings().is_empty(), "{:?}", whole.findings());

    let embed = whole
        .scene()
        .iter()
        .find_map(|(_, op)| match op {
            Op::Embed { id, tag: KitTag::DidactumKinetic, json } => Some((id.clone(), json.clone())),
            _ => None,
        })
        .expect("kinetic embed");
    assert_eq!(embed.0, "kinetic.kinetic");
    let j = &embed.1;
    assert_eq!(j["version"], 1);
    assert_eq!(j["view"], serde_json::json!([640.0, 360.0]));
    assert_eq!(j["bg"], "#080a14");
    assert_eq!(j["bpm"], 120.0);
    assert_eq!(j["grain"], true);
    assert_eq!(j["sliders"][0]["name"], "twist");
    assert_eq!(j["sliders"][0]["value"], 30.0);
    assert_eq!(j["shapes"][0]["gradFrom"], "#38bdf8");
    assert_eq!(j["shapes"][0]["gradTo"], "#a78bfa");
    assert_eq!(j["repeats"][0]["count"], 36);
    assert_eq!(j["repeats"][0]["facingOut"], true);
    assert_eq!(j["bars"][0]["values"], serde_json::json!([3.0, 1.0, 4.0, 1.0, 5.0]));
    assert_eq!(j["bars"][0]["steps"].as_array().unwrap().len(), 2);
    assert_eq!(j["bars"][0]["every"], 0.5);
    assert_eq!(j["motions"][0]["every"], 2.0);
    assert_eq!(j["motions"][0]["oneByOne"], true);
    assert_eq!(j["motions"][0]["trail"], 12);
    assert_eq!(j["motions"][0]["trailGap"], 0.03);
    assert_eq!(j["reacts"][0]["slider"], "twist");
    assert_eq!(j["reacts"][0]["doKind"], "scale");
    assert_eq!(j["reacts"][1]["band"], "low");
    assert_eq!(j["reacts"][2]["key"], "space");
    assert!(whole.scene().iter().any(|(f, op)| f.is_empty() && matches!(op, Op::Say { .. })));

    // Streaming cut parity across every char boundary.
    for cut in 1..script.len() {
        if !script.is_char_boundary(cut) {
            continue;
        }
        let mut split = Session::new("k-whole");
        split.feed(&script[..cut]);
        split.feed(&script[cut..]);
        split.finish();
        assert_eq!(split.scene(), whole.scene(), "kinetic cut at {cut}");
    }

    // Bounds enforcement: max 1200 primitives, max 400 trail ghosts, max 24 shapes/repeats, max 8 sliders.
    let mut bounded_script = String::from("@kinetic\nshape d circle r:4\n");
    for i in 0..10 {
        bounded_script.push_str(&format!("slider s{i} 0..10 = {i}\n"));
    }
    for i in 0..26 {
        bounded_script.push_str(&format!("shape sh{i} circle r:2\n"));
    }
    bounded_script.push_str("repeat r1 d count:900 layout:spiral\n");
    bounded_script.push_str("bars b1 [1,2,3,4]\n");
    bounded_script.push_str("motion d spin trail:300\n");
    bounded_script.push_str("motion d pulse trail:200\n");
    // Malformed partial lines + non-finite values must never panic.
    bounded_script.push_str("bpm NaN\nview inf 200\nslider broken\nshape bad bogus\nrepeat\n");

    let mut b = Session::new("k-bounds");
    b.feed(&bounded_script);
    b.finish();
    let bj = b
        .scene()
        .iter()
        .find_map(|(_, op)| match op {
            Op::Embed { tag: KitTag::DidactumKinetic, json, .. } => Some(json.clone()),
            _ => None,
        })
        .expect("bounded kinetic embed");
    assert_eq!(bj["sliders"].as_array().unwrap().len(), 8);
    assert!(bj["shapes"].as_array().unwrap().len() + bj["repeats"].as_array().unwrap().len() <= 24);
    let total_trail: u64 = bj["motions"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|m| m.get("trail").and_then(|t| t.as_u64()))
        .sum();
    assert!(total_trail <= 400, "trail ghosts exceeded 400: {total_trail}");
    assert!(b.findings().iter().any(|f| f.message.contains("Maximum 8 sliders")));
    assert!(b.findings().iter().any(|f| f.message.contains("Maximum 24 shapes/repeats")));
    assert!(b.findings().iter().any(|f| f.message.contains("400 ghosts")));

    // Separate primitive cap test with room for repeats (staying under 24 shapes/repeats).
    let mut prim = Session::new("k-prim");
    prim.feed("@kinetic\nshape d circle r:4\nrepeat r1 d count:800 layout:ring\nrepeat r2 d count:700 layout:spiral\n");
    prim.finish();
    let pj = prim
        .scene()
        .iter()
        .find_map(|(_, op)| match op {
            Op::Embed { tag: KitTag::DidactumKinetic, json, .. } => Some(json.clone()),
            _ => None,
        })
        .expect("prim kinetic embed");
    let total_prims: u64 = pj["repeats"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|r| r["count"].as_u64())
        .sum();
    assert_eq!(total_prims, 1200);
    assert!(prim.findings().iter().any(|f| f.message.contains("1200 primitives")));
}

#[test]
fn stack_form_compiles_slices_revolve_math_and_enforces_bounds() {
    assert!(registry().get("stack").is_some());
    assert_eq!(serde_json::to_value(KitTag::DidactumStack).unwrap(), serde_json::json!("didactum-stack"));

    let script = concat!(
        "@stack\n",
        "view 420 320\n",
        "bg #0b1118\n",
        "angle 40\n",
        "tilt 0.6\n",
        "step 8\n",
        "explode 0.25\n",
        "depth_shade on\n",
        "spin 15\n",
        "slice base z:0 color:#1e293b opacity:0.9\n",
        "rect w:120 h:80 color:#334155 stroke:#94a3b8 label:\"Base\"\n",
        "circle x:0 y:0 r:30 color:#38bdf8\n",
        "ring r:50 inner:28 color:#22d3ee\n",
        "ellipse rx:40 ry:22 color:#a78bfa\n",
        "polygon pts:0,0;50,0;25,40 color:#f472b6\n",
        "dot x:10 y:-12 r:4 color:#facc15 label:\"Node\"\n",
        "revolve expr:\"2 + cos(x) + abs(x - 2) * 0.5 + sqrt(x) + (x^2) / 16\" from:0 to:4 slices:8 color:#38bdf8\n",
        "say \"Drag to orbit the slices.\"\n",
    );

    let mut s = Session::new("st-ok");
    s.feed(script);
    s.finish();
    assert!(s.findings().is_empty(), "{:?}", s.findings());
    let j = s
        .scene()
        .iter()
        .find_map(|(_, op)| match op {
            Op::Embed { id, tag: KitTag::DidactumStack, json } if id == "stack.stack" => Some(json.clone()),
            _ => None,
        })
        .expect("stack embed");
    assert_eq!(j["version"], 1);
    assert_eq!(j["angle"], 40.0);
    assert_eq!(j["tilt"], 0.6);
    assert_eq!(j["step"], 8.0);
    assert_eq!(j["explode"], 0.25);
    assert_eq!(j["depthShade"], true);
    assert_eq!(j["spin"], 15.0);
    let slices = j["slices"].as_array().unwrap();
    assert_eq!(slices.len(), 9);
    assert_eq!(slices[0]["shapes"].as_array().unwrap().len(), 6);
    assert_eq!(slices[0]["shapes"][4]["kind"], "polygon");
    assert_eq!(slices[0]["shapes"][4]["pts"].as_array().unwrap().len(), 3);
    assert!(s.scene().iter().any(|(f, op)| f.is_empty() && matches!(op, Op::Say { .. })));

    // Verify exact radius proportionality for revolve expr:"x^2" with explicit scale:1.
    let mut rev = Session::new("st-rev");
    rev.feed("@stack\nrevolve expr:\"x^2\" from:0 to:4 slices:4 scale:1 color:#38bdf8\n");
    rev.finish();
    assert!(rev.findings().is_empty(), "{:?}", rev.findings());
    let rj = rev
        .scene()
        .iter()
        .find_map(|(_, op)| match op {
            Op::Embed { tag: KitTag::DidactumStack, json, .. } => Some(json.clone()),
            _ => None,
        })
        .expect("rev embed");
    let rs: Vec<f64> = rj["slices"]
        .as_array()
        .unwrap()
        .iter()
        .map(|sl| sl["shapes"][0]["r"].as_f64().unwrap())
        .collect();
    // Midpoints 0.5, 1.5, 2.5, 3.5 -> x^2 = 0.25 (clamped 0.5), 2.25, 6.25, 12.25.
    assert!((rs[0] - 0.5).abs() < 1e-6 && (rs[1] - 2.25).abs() < 1e-6 && (rs[2] - 6.25).abs() < 1e-6 && (rs[3] - 12.25).abs() < 1e-6, "{rs:?}");

    // Adversarial math & bounds: deep nesting (both >token cap AND <128 tokens >24 depth), div-by-zero, near-zero div, negative sqrt, >64 slices, >32 shapes/slice.
    let deep = format!("{}x{}", "(".repeat(28), ")".repeat(28));
    let mut bad = Session::new("st-bad");
    bad.feed(&format!(
        "@stack\nrevolve expr:\"{deep}\" from:0 to:1 slices:4\nrevolve expr:\"1/0\" from:0 to:1 slices:4\nrevolve expr:\"1/1e-13\" from:0 to:1 slices:4\nrevolve expr:\"sqrt(-1)\" from:0 to:1 slices:4\n"
    ));
    bad.finish();
    assert!(bad.findings().iter().filter(|f| f.severity == Severity::Error).count() >= 4);

    let mut capped = String::from("@stack\nslice many color:#38bdf8\n");
    for _ in 0..40 {
        capped.push_str("dot x:0 y:0 r:2\n");
    }
    capped.push_str("revolve expr:\"sin(x)+2\" from:0 to:6 slices:80 color:#38bdf8\n");
    let mut c = Session::new("st-cap");
    c.feed(&capped);
    c.finish();
    let cj = c
        .scene()
        .iter()
        .find_map(|(_, op)| match op {
            Op::Embed { tag: KitTag::DidactumStack, json, .. } => Some(json.clone()),
            _ => None,
        })
        .expect("capped stack embed");
    let cs = cj["slices"].as_array().unwrap();
    assert_eq!(cs.len(), 64);
    assert_eq!(cs[0]["shapes"].as_array().unwrap().len(), 32);
    assert!(c.findings().iter().any(|f| f.message.contains("Maximum 32 shapes per slice")));
    assert!(c.findings().iter().any(|f| f.message.contains("max 64")));
}

#[test]
fn kinetic_angle_readout_theme_and_stack_revolve_metadata_compile_cleanly() {
    let mut k = Session::new("k-v12");
    k.feed(concat!(
        "@kinetic\n",
        "bg THEME\n",
        "readout \"Golden angle ≈ 137.5°\"\n",
        "slider ang 120..150 = 137.5 label:\"Angle\"\n",
        "shape dot circle r:4 fill:#f59e0b\n",
        "repeat seeds dot count:120 layout:spiral angle:137.5 spacing:8\n",
        "react seeds on:slider:ang do:angle amount:137.5\n",
        "react seeds on:slider:ang do:spacing amount:8\n",
        "react seeds on:slider:ang do:count amount:120\n",
    ));
    k.finish();
    assert!(k.findings().is_empty(), "{:?}", k.findings());
    let kj = k
        .scene()
        .iter()
        .find_map(|(_, op)| match op {
            Op::Embed { tag: KitTag::DidactumKinetic, json, .. } => Some(json.clone()),
            _ => None,
        })
        .expect("kinetic embed");
    assert_eq!(kj["bg"], "theme");
    assert_eq!(kj["readout"], "Golden angle ≈ 137.5°");
    assert_eq!(kj["repeats"][0]["angleDeg"], 137.5);
    assert_eq!(kj["reacts"][0]["doKind"], "angle");
    assert_eq!(kj["reacts"][1]["doKind"], "spacing");
    assert_eq!(kj["reacts"][2]["doKind"], "count");

    let mut st = Session::new("st-v12");
    st.feed(concat!(
        "@stack\n",
        "bg theme\n",
        "revolve expr:\"sqrt(x)\" from:0 to:4 slices:16 color:#22d3ee\n",
    ));
    st.finish();
    assert!(st.findings().is_empty(), "{:?}", st.findings());
    let sj = st
        .scene()
        .iter()
        .find_map(|(_, op)| match op {
            Op::Embed { tag: KitTag::DidactumStack, json, .. } => Some(json.clone()),
            _ => None,
        })
        .expect("stack embed");
    assert_eq!(sj["bg"], "theme");
    assert_eq!(sj["slices"].as_array().unwrap().len(), 16);
    assert_eq!(
        sj["revolve"],
        serde_json::json!({
            "expr": "sqrt(x)",
            "from": 0.0,
            "to": 4.0,
            "slices": 16,
            "color": "#22d3ee",
        })
    );

    // Shorthand curve/domain/disks also emits revolve metadata alongside precomputed slices.
    let mut sh = Session::new("st-shorthand");
    sh.feed("@stack\ncurve sqrt(x)\ndomain 1..5\ndisks 10\ncolor #a78bfa\n");
    sh.finish();
    assert!(sh.findings().is_empty(), "{:?}", sh.findings());
    let shj = sh
        .scene()
        .iter()
        .find_map(|(_, op)| match op {
            Op::Embed { tag: KitTag::DidactumStack, json, .. } => Some(json.clone()),
            _ => None,
        })
        .expect("shorthand stack embed");
    assert_eq!(shj["slices"].as_array().unwrap().len(), 10);
    assert_eq!(
        shj["revolve"],
        serde_json::json!({
            "expr": "sqrt(x)",
            "from": 1.0,
            "to": 5.0,
            "slices": 10,
            "color": "#a78bfa",
        })
    );

    // Plain slice stack omits revolve metadata.
    let mut plain = Session::new("st-plain");
    plain.feed("@stack\nslice base color:#38bdf8\ncircle r:20\n");
    plain.finish();
    let pj = plain
        .scene()
        .iter()
        .find_map(|(_, op)| match op {
            Op::Embed { tag: KitTag::DidactumStack, json, .. } => Some(json.clone()),
            _ => None,
        })
        .expect("plain stack embed");
    assert!(pj.get("revolve").is_none());
}

#[test]
fn look_onion_diff_prev_scene_and_pre_reveal_redaction() {
    // LookMode serde round-trip for Onion and Diff.
    assert_eq!(serde_json::to_value(LookMode::Onion).unwrap(), serde_json::json!("onion"));
    assert_eq!(serde_json::to_value(LookMode::Diff).unwrap(), serde_json::json!("diff"));
    assert_eq!(serde_json::from_value::<LookMode>(serde_json::json!("onion")).unwrap(), LookMode::Onion);
    assert_eq!(serde_json::from_value::<LookMode>(serde_json::json!("diff")).unwrap(), LookMode::Diff);

    let mut stages = Stages::default();
    let mut host = Collect(Vec::new());
    let secret = "Dividing by zero hides here.";

    let r1 = stages.handle(
        StageRequest::StageShow {
            aim: "Intro".into(),
            form: "board".into(),
            source: "put a \"Alpha\"\nbeat\nput b \"Beta\" right-of a\nbeat\nput c \"Gamma\" below a".into(),
            id: Some("eye".into()),
            edit: None,
        },
        &mut host,
    );
    assert!(r1.ok);
    // Initial revision prev_scene is empty; diff shows a, b, c added.
    let d1 = stages.handle(
        StageRequest::StageLook { stage_id: "eye".into(), mode: LookMode::Diff, beat: None },
        &mut host,
    );
    assert!(d1.text.contains("+3 added") && d1.text.contains("changedBounds:") && d1.text.contains("percentChanged:"), "{}", d1.text);

    // Beat slice + onion mode at beat 2 exposes prev: 1, next: 2? wait max_beat=2 so next:none; check beat 1.
    let onion1 = stages.handle(
        StageRequest::StageLook { stage_id: "eye".into(), mode: LookMode::Onion, beat: Some(1) },
        &mut host,
    );
    assert!(onion1.text.contains("onion: beat 1 (prev: none, next: 2)"), "{}", onion1.text);
    assert!(onion1.text.contains("Alpha") && !onion1.text.contains("Beta"), "{}", onion1.text);
    assert_eq!(stages.session("eye").unwrap().beat_slice(Some(1)).iter().filter(|(_, op)| matches!(op, Op::Put { .. })).count(), 1);

    // Append with a hidden lie: diff & onion MUST NOT leak `why:` or lie target!
    let r2 = stages.handle(
        StageRequest::StageShow {
            aim: "Add lie".into(),
            form: "board".into(),
            source: format!("put a \"Alpha!\"\nmark b lie why:\"{secret}\""),
            id: Some("eye".into()),
            edit: Some(EditMode::Append),
        },
        &mut host,
    );
    assert!(r2.ok);
    assert!(stages.session("eye").unwrap().prev_scene().iter().any(|(_, op)| matches!(op, Op::Put { id, label, .. } if id == "a" && label == "Alpha")));

    let d2 = stages.handle(
        StageRequest::StageLook { stage_id: "eye".into(), mode: LookMode::Diff, beat: None },
        &mut host,
    );
    assert!(d2.text.contains("modified: a"), "{}", d2.text);
    assert!(!d2.text.contains(secret) && !d2.text.contains("mark b lie") && !d2.text.contains("why:"), "diff leaked lie: {}", d2.text);

    let onion2 = stages.handle(
        StageRequest::StageLook { stage_id: "eye".into(), mode: LookMode::Onion, beat: None },
        &mut host,
    );
    assert!(!onion2.text.contains(secret) && !onion2.text.contains("mark b lie"), "onion leaked lie: {}", onion2.text);

    // Direct diff_report where ONLY a hidden lie changed reports no changes and zero leak.
    let mut base = Session::new("secret-diff");
    base.feed("put x \"X\"\n");
    base.finish();
    let prev = base.scene().to_vec();
    base.feed(&format!("mark x lie why:\"{secret}\"\n"));
    base.finish();
    let only_lie_diff = eyes::diff_report(&prev, base.scene());
    assert!(only_lie_diff.contains("diff: no changes") && only_lie_diff.contains("0.0%"), "{only_lie_diff}");
    assert!(!only_lie_diff.contains(secret) && !only_lie_diff.contains("why:"), "{only_lie_diff}");

    // Replace preserves pre-replace prev_scene (does NOT snapshot post-Clear empty scene!).
    let r3 = stages.handle(
        StageRequest::StageShow {
            aim: "Replace stage".into(),
            form: "board".into(),
            source: "put z \"Zed\"".into(),
            id: Some("eye".into()),
            edit: Some(EditMode::Replace),
        },
        &mut host,
    );
    assert!(r3.ok);
    let d3 = stages.handle(
        StageRequest::StageLook { stage_id: "eye".into(), mode: LookMode::Diff, beat: None },
        &mut host,
    );
    assert!(d3.text.contains("added: z") && d3.text.contains("removed: a, b, c"), "{}", d3.text);
    assert!(!d3.text.contains(secret));
}

#[test]
fn put_as_token_compiles_to_diagram_node_not_slider() {
    let mut s = Session::new("token-node");
    s.feed(concat!(
        "scene \"Where does a tree come from?\"\n",
        "write q \"A willow grows in a pot for 5 years.\"\n",
        "put start \"Start: 2 kg\" as:token below q\n",
        "put end \"End: 77 kg\" as:token right-of start\n",
        "link start -> end \"5 years\"\n",
        "put bet \"Soil lost (kg)\" as:slider below start\n",
        "set bet min:0 max:74 start:37\n",
    ));
    let scene = s.scene();
    assert!(
        scene.iter().any(|(_, op)| matches!(op, Op::Put { id, label, .. } if id == "start" && label == "Start: 2 kg")),
        "as:token without bounds must compile to a diagram Put node, not a slider: {scene:?}"
    );
    assert!(
        scene.iter().any(|(_, op)| matches!(op, Op::Put { id, label, .. } if id == "end" && label == "End: 77 kg")),
        "as:token without bounds must compile to a diagram Put node, not a slider: {scene:?}"
    );
    assert!(
        !scene.iter().any(|(_, op)| matches!(op, Op::Handle { id, .. } if id == "start" || id == "end")),
        "as:token diagram nodes must never leak as Op::Handle sliders: {scene:?}"
    );
    assert!(
        scene.iter().any(|(_, op)| matches!(op, Op::Handle { id, min, max, value, label, .. } if id == "bet" && *min == 0.0 && *max == 74.0 && *value == 37.0 && label == "Soil lost (kg)")),
        "explicit slider handle must keep its bounds and label: {scene:?}"
    );
}

fn motion(script: &str) -> (Session, Option<serde_json::Value>) {
    let mut s = Session::new("motion");
    s.feed(&format!("@motion\n{script}\n@end\n"));
    s.finish();
    let film = s.scene().iter().find_map(|(_, op)| match op {
        Op::Embed { id, tag: KitTag::DidactumMotion, json } if id == "motion.motion" => Some(json.clone()),
        _ => None,
    });
    (s, film)
}

#[test]
fn motion_form_bakes_every_kind_of_shape_and_move_it_teaches() {
    let (s, film) = motion(concat!(
        "view 480 270\nduration 6\n",
        "step 0 \"Swing\"\nstep 3 \"Ride\"\n",
        "path hill 40,200 160, 80 320,140 440,90\n",
        "circle ball 40,200 r:12 fill:good\n",
        "text name \"Rider: 1\" on:ball 0,-26 size:18\n",
        "limb arm 240,260 bones:110,100 reach:ball pole:0,260\n",
        "rect bar 90,40 w:80 h:16 corner:3\n",
        "arrow push 60,240 120,240 color:bad width:4\n",
        "circle dot 380,210 r:3\nrepeat ring dot count:6 layout:ring radius:24 stagger:0.1\n",
        "anim bar rotate 0 .. 2.4 -20 -> 20 swing:3\n",
        "anim ring scale 0..0.6 0->1 ease:spring(160, 14)\n",
        "anim push end 1..2 160,240\n",
        "along ball hill 3..5.5 heading:on\n",
    ));
    assert!(s.findings().is_empty(), "{:?}", s.findings());
    let film = film.unwrap();
    let parts = film["parts"].as_array().unwrap();
    let ids: Vec<&str> = parts.iter().map(|p| p["id"].as_str().unwrap()).collect();
    assert_eq!(ids, ["hill", "ball", "name", "arm", "bar", "push", "ring.0", "ring.1", "ring.2", "ring.3", "ring.4", "ring.5"]);
    let by = |id: &str| parts.iter().find(|p| p["id"] == id).unwrap();
    assert_eq!(by("name")["text"], "Rider: 1", "a colon in quotes is words, not an option");
    assert!(by("name")["run"]["x"].is_array() && by("arm")["run"]["jx"].is_array(), "what rides or reaches is baked too");
    let turn = by("bar")["run"]["rotate"].as_array().unwrap();
    assert_eq!((turn[1].as_f64(), turn.last().unwrap().as_f64()), (Some(-20.0), Some(20.0)));
    assert_eq!(by("push")["stroke"][0][1], "bad", "colour on an arrow is its stroke");
    let steps: Vec<_> = film["steps"].as_array().unwrap().iter().map(|s| (s["label"].as_str().unwrap(), s["t"].as_f64().unwrap(), s["rest"].as_f64().unwrap())).collect();
    assert_eq!(steps, [("Swing", 0.0, 2.999), ("Ride", 3.0, 6.0 - 0.001)]);

    // Nothing learners never see goes out: a block written in one go is one film, not one a line.
    let sent = s.log().iter().flat_map(|d| &d.ops).filter(|op| matches!(op, Op::Embed { .. })).count();
    assert_eq!(sent, 1);
}

#[test]
fn motion_form_passes_on_what_the_eyes_see_and_what_the_script_gets_wrong() {
    for (script, line, severity, want) in [
        ("circle a 60,60\nanim a pos 0.5..2.5 420,200 ease:linear\nanim a r 3..4 20", 2, Severity::Warn, "Easing: "),
        ("text a 240,60 \"Read me\" size:7\nanim a opacity 0..1 0->1", 2, Severity::Error, "SmallText: "),
        ("circle a 60,60\nduration 5", 1, Severity::Error, "Still: "),
        ("circle a 60,60\nanim b pos 0..1 9,9", 3, Severity::Error, "\"b\""),
        ("circle a 60,60\nanim a glow 0..1 9", 3, Severity::Error, "fix: use one of pos"),
        ("circle a 60,60 fill:blurple\nanim a r 0..1 20", 2, Severity::Warn, "fix: fill:"),
    ] {
        let (s, _) = motion(script);
        let found = s.findings();
        assert!(
            found.iter().any(|f| (f.line == line || want.starts_with("Still")) && f.severity == severity && f.message.contains(want)),
            "{script}\n{found:?}"
        );
    }
    let (s, film) = motion("say \"Watch.\"\ncircle a 60,60\nanim a r 0..1 20\nwobble a");
    assert!(film.is_some() && s.findings().iter().all(|f| f.message.starts_with("Skipped")), "{:?}", s.findings());
    assert!(motion("").1.is_none());
}

/// One `@sculpt` block, as its scene and its findings.
fn sculpted(body: &str) -> (Option<serde_json::Value>, Vec<Finding>) {
    let mut s = Session::new("sculpt");
    s.feed(&format!("@sculpt\n{body}\n@end\n"));
    s.finish();
    let scene = s.scene().iter().find_map(|(_, op)| match op {
        Op::Embed { tag: KitTag::DidactumScene3d, json, .. } => Some(json.clone()),
        _ => None,
    });
    (scene, s.findings())
}

#[test]
fn sculpt_builds_cuts_and_measures_what_the_lines_say() {
    let part_ids = |scene: &serde_json::Value| -> Vec<String> {
        scene["parts"].as_array().unwrap().iter().map(|p| p["id"].as_str().unwrap().to_string()).collect()
    };
    let near = |value: &serde_json::Value, want: f64| {
        let got = value.as_f64().unwrap();
        assert!((got - want).abs() < 2e-3 * want, "{got} for {want}");
    };
    let pi = std::f64::consts::PI;

    // Round solids stand up along y; the bore goes right through, and the slice shows it in section.
    let (scene, findings) =
        sculpted("box block size:2,1,2\ncylinder bore r:0.5 h:2\nsubtract part block bore\nslice normal:(1, 0, 0) at:0\nunits cm");
    let scene = scene.unwrap();
    assert!(findings.is_empty(), "{findings:?}");
    assert_eq!(part_ids(&scene), ["part", "part-cut", "part-off"]);
    assert_eq!((&scene["shader"], &scene["metrics"]["units"]), (&"technical-cutaway".into(), &"cm".into()));
    near(&scene["metrics"]["volume"], (4.0 - pi / 4.0) / 2.0);
    near(&scene["metrics"]["cap_area"], 1.0);
    // The viewer reads it as its own, and has the look to draw it with.
    let read: render::geom3d::scene::MeshScene3D = serde_json::from_value(scene.clone()).unwrap();
    assert!(read.vertex_glsl.starts_with("#version 300 es") && read.fragment_glsl.starts_with("#version 300 es"));
    assert!(read.slice_plane.is_some() && read.metrics.is_some());

    // Clay, with neither names nor a list of what to blend.
    let (scene, findings) = sculpted("sdf_sphere r:1 at:-0.8,0,0\nsdf_capsule r:0.4 h:3 axis:x\nsmooth_union k:0.25\nshader tactile-clay");
    let scene = scene.unwrap();
    assert!(findings.is_empty(), "{findings:?}");
    assert_eq!((part_ids(&scene).len(), scene["shader"].as_str()), (1, Some("tactile-clay")));
    assert!(scene["parts"][0]["ao"].as_array().unwrap().iter().any(|a| a.as_f64().unwrap() < 0.8));

    // Every shape, and every way of combining, comes out as something.
    let shapes = ["box", "sphere", "cylinder", "cone", "prism", "capsule", "torus", "ellipsoid", "sdf_box", "sdf_cone"];
    let ops = ["union", "subtract", "intersect", "smooth_union", "smooth_subtract", "smooth_intersect"];
    for (i, shape) in shapes.iter().enumerate() {
        let op = ops[i % ops.len()];
        let (scene, findings) = sculpted(&format!("{shape} a\nbox b size:0.6 at:0.2,0.2,0.1 rot:0,30,0\n{op} c a b\nslice y at:0.01"));
        assert!(scene.is_some() && findings.is_empty(), "{shape} {op}: {findings:?}");
    }
}

#[test]
fn sculpt_says_which_line_to_fix() {
    for (body, line, says) in [
        ("box a\nsphere r:-1", 3, "above 0"),
        ("box a size:1e9", 2, "size"),
        ("box a size:NaN", 2, "size"),
        ("box a wdith:2", 2, "no option wdith"),
        ("box a\nsubtract b a hole", 3, "no solid \"hole\""),
        ("box a\nunion", 3, "two solids"),
        ("box a\nslice at:1", 3, "direction"),
        ("box a\nslice normal:(0,0,0) at:1", 3, "normal"),
        ("box a\nslice x at:9", 3, "fix: at:0.00"),
        ("box a\nshader glass", 3, "tactile-clay"),
        ("box a\nbox b at:5,0,0\nintersect c a b", 0, "fix:"),
    ] {
        let (_, findings) = sculpted(body);
        assert!(findings.iter().any(|f| f.line == line && f.message.contains(says)), "{body}: {findings:?}");
    }
    let (scene, findings) = sculpted(&(0..26).map(|i| format!("box s{i} at:{i},0,0")).collect::<Vec<_>>().join("\n"));
    assert!(scene.is_some() && findings.len() == 2, "the first 24 are drawn: {}", findings.len());
}
