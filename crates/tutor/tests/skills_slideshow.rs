//! Agent skills + slideshow: registry lookup, zero-roundtrip auto-activation, KV-cache prefix
//! safety, the `load_skill` and `create_slideshow` tools, strict SVG sanitization, deck
//! validation and surgical slide patching, end to end through a mock local engine server.

use std::sync::{Arc, Mutex};

use protocol::locale::DEFAULT_LOCALE;
use protocol::types::{
    Difficulty, ExplainerDetail, ExplainerKind, ExplainerSummary, LearnerProfile, SearchHit,
    SearchQuery, TutorStreamEvent,
};
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tutor::{
    all_skills, build_system_prompt_for_turn, build_system_prompt_with_profile, execute_load_skill,
    execute_load_skill_with_registry, find_skill, match_skills, normalize_and_validate_study_kit,
    parse_create_slideshow_args, replace_slide, resolve_slide_patch, sanitize_explainer_html,
    sanitize_fragment, slide_patch_target, BoxFuture, CancelToken, CreateExplainerRequest,
    CreateFlashcardsRequest, CreateQuizRequest, ExplainerReadResult, ExplainerWriteResult,
    FlashcardsWriteResult, InklingClient, InklingClientConfig, LibraryOutline,
    LinkConceptsRequest, LinkConceptsResult, LogMasteryRequest, LogMasteryResult,
    OrganizeLibraryRequest, OrganizeLibraryResult, PatchExplainerRequest, SkillRegistry,
    TurnRequest, TutorEngine, TutorError, TutorHost, DIDACTUM_STATIC_SYSTEM_PROMPT,
};
use tutor::tools::MAX_SLIDES;

fn ids(skills: &[&tutor::AgentSkill]) -> Vec<&'static str> {
    skills.iter().map(|s| s.id).collect()
}

/// A four-slide deck in the exact shape the `create_slideshow` schema documents.
fn orbit_deck_args() -> Value {
    json!({
        "title": "Hohmann Transfers",
        "subject": "Physics",
        "topic": "Orbital Mechanics",
        "theme": "chalk",
        "tags": ["orbits", "slideshow"],
        "slides": [
            { "id": "why-orbits", "title": "Falling, and missing", "eyebrow": "Orbital mechanics",
              "notes": "Open with the cannonball.\n\nPause for predictions." },
            { "id": "two-burns", "title": "Two burns move you up", "layout": "split",
              "builds": ["Burn 1 stretches the orbit", "Burn 2 rounds it out"],
              "visualSvg": "<svg viewBox=\"0 0 400 300\"><title>Transfer ellipse</title><circle cx=\"200\" cy=\"150\" r=\"40\" fill=\"var(--dk-accent)\"/><ellipse data-build=\"1\" cx=\"240\" cy=\"150\" rx=\"140\" ry=\"100\" fill=\"none\" stroke=\"var(--dk-fg)\" stroke-width=\"3\"/></svg>" },
            { "title": "Delta-v budget", "layout": "compare", "builds": ["Burn 1: 2.4 km/s", "Burn 2: 1.5 km/s"] },
            { "id": "check", "title": "Check yourself",
              "quiz": { "q": "Where is the second burn?", "options": ["Periapsis", "Apoapsis"], "answer": 1,
                        "explanation": "It circularizes at the far point.", "concept": "hohmann" } }
        ]
    })
}

#[test]
fn the_registry_ships_builtin_skills_with_lookup_by_id() {
    let listed: Vec<&str> = all_skills().iter().map(|s| s.id).collect();
    assert_eq!(listed, ["packs", "sound", "kit", "coach", "material", "slideshow", "math-lab"]);
    assert_eq!(find_skill(" SlideShow ").map(|s| s.id), Some("slideshow"));
    assert_eq!(find_skill("learning-game").map(|s| s.id), Some("kit"));
    assert_eq!(find_skill("socratic-coach").map(|s| s.id), Some("coach"));
    assert_eq!(find_skill("teach-back").map(|s| s.id), Some("coach"));
    assert_eq!(find_skill("slide-to-lesson").map(|s| s.id), Some("material"));
    assert!(find_skill("list").is_none() && find_skill("nope").is_none());
    let slideshow = find_skill("slideshow").unwrap();
    assert!(slideshow.instructions.contains("Eduardo De Bastiani"), "MIT attribution travels with the guide");
    for needle in ["One dominant element per slide", "data-build", "data-slide-id", "make", "update"] {
        assert!(slideshow.instructions.contains(needle), "slideshow guide misses {needle}");
    }
    let kit = find_skill("learning-game").unwrap();
    for needle in [".dk-game-hud", "requestAnimationFrame", "kind: \"lesson\""] {
        assert!(kit.instructions.contains(needle), "kit playbook misses {needle}");
    }
}

#[test]
fn learner_messages_auto_activate_at_most_two_matching_skills() {
    assert_eq!(ids(&match_skills("Build a slideshow on Hohmann transfers")), ["slideshow"]);
    assert_eq!(ids(&match_skills("Make a presentation about photosynthesis")), ["slideshow"]);
    assert_eq!(ids(&match_skills("Turn these slides into something I can study")), ["material"]);
    assert_eq!(ids(&match_skills("Quiz me on the chain rule")), ["coach"]);
    assert_eq!(ids(&match_skills("Build an interactive lab for a pendulum")), ["kit"]);
    assert_eq!(ids(&match_skills("Make a true video game for linear equations")), ["kit"]);
    assert_eq!(ids(&match_skills("Play a strudel rhythm pattern with word anchor timing")), ["sound"]);
    assert_eq!(ids(&match_skills("Draw a chemistry diagram on the stage")), ["packs"]);
    assert!(match_skills("What is entropy?").is_empty());
    assert!(match_skills("What is 7 times 8?").is_empty());
    assert!(match_skills("The deckhand tied a knot").is_empty(), "whole words only");

    // Multiple hits: capped at two, strongest first.
    let all = match_skills(
        "Turn these slides and lecture notes into a slideshow presentation, and quiz me after",
    );
    assert_eq!(all.len(), 2);
    assert_eq!(ids(&all), ["material", "slideshow"]);

    // Plain substring checks: thousands of matches stay well under a frame budget per call.
    let started = std::time::Instant::now();
    for _ in 0..2_000 {
        std::hint::black_box(match_skills("please build a slideshow presentation on the krebs cycle"));
    }
    assert!(started.elapsed() < std::time::Duration::from_secs(2), "{:?}", started.elapsed());
}

#[test]
fn skill_guidance_never_disturbs_the_cached_static_prefix() {
    let outline = LibraryOutline::default();
    let profile = LearnerProfile { configured: true, who: "student".into(), ..Default::default() };
    let base = build_system_prompt_with_profile(&outline, None, Some(&profile));
    let profile_start = base.find("\n[LEARNER PROFILE]").unwrap();
    let cached = &base[..profile_start];
    assert_eq!(cached, DIDACTUM_STATIC_SYSTEM_PROMPT);
    assert!(cached.contains("PLAYBOOKS (load_skill") && cached.contains("load_skill"));
    // The slideshow playbook travels with the builder, which writes every deck.
    let slideshow = tutor::find_skill("slideshow").unwrap().instructions;
    assert!(tutor::builder_system_text("slideshow").contains(slideshow));

    // Playbooks are delivered on demand via load_skill tool results, and mutable learner state
    // rides in Tier 2 on the user message, so Tier 0 `system` stays strictly byte-identical.
    for message in ["hello", "Build a slideshow on Kepler", "quiz me", "turn these slides into a lesson"] {
        let prompt = build_system_prompt_for_turn(&outline, None, Some(&profile), message);
        assert_eq!(prompt, DIDACTUM_STATIC_SYSTEM_PROMPT, "{message}: Tier-0 system prompt must stay byte-identical across turns");
        assert!(!prompt.contains("[ACTIVE SKILL:"), "{message}: no auto-attached guide bloat");
        assert!(!prompt.contains("\n[LEARNER PROFILE]\n"), "{message}: mutable learner state block must not sit in Tier-0 system");
        assert!(!prompt.contains("## Current Library Context"), "{message}: mutable library context must not sit in Tier-0 system");
    }
}

#[test]
fn load_skill_lists_skills_and_returns_a_full_guide() {
    let list = execute_load_skill(&json!({ "skill_id": "list" })).unwrap();
    assert_eq!(list["ok"], true);
    let listed: Vec<&str> = list["skills"].as_array().unwrap().iter().map(|s| s["id"].as_str().unwrap()).collect();
    assert_eq!(listed, ["packs", "sound", "kit", "coach", "material", "slideshow", "math-lab"]);
    let slideshow_entry = list["skills"].as_array().unwrap().iter().find(|s| s["id"] == "slideshow").unwrap();
    assert!(slideshow_entry["summary"].as_str().unwrap().contains("16:9"));

    // Canonical IDs and legacy aliases both resolve cleanly.
    let coach = execute_load_skill(&json!({ "skill_id": "socratic-coach" })).unwrap();
    assert_eq!(coach["skill"], "coach");
    assert!(coach["instructions"].as_str().unwrap().starts_with("COACH & TEACH-BACK CRAFT"));

    let coach_underscore = execute_load_skill(&json!({ "skill_id": "socratic_coach" })).unwrap();
    assert_eq!(coach_underscore["skill"], "coach");

    let packs = execute_load_skill(&json!({ "skill_id": "packs" })).unwrap();
    assert_eq!(packs["skill"], "packs");
    assert!(packs["instructions"].as_str().unwrap().contains("STAGE PACKS & REGISTERED FORMS"));

    let sound = execute_load_skill(&json!({ "skill_id": "sound" })).unwrap();
    assert_eq!(sound["skill"], "sound");
    assert!(sound["instructions"].as_str().unwrap().contains("STAGE SOUND, VOICE & WORD ANCHORS"));

    let empty_list = execute_load_skill(&json!({})).unwrap();
    assert_eq!(empty_list["ok"], true);
    assert_eq!(empty_list["skills"], list["skills"]);

    let err = execute_load_skill(&json!({ "skill_id": "juggling" })).unwrap_err();
    assert!(err.contains("unknown skill 'juggling'") && err.contains("material"), "{err}");

    // Dynamic enumeration: a newly registered hot skill appears in `list` and loads cleanly.
    let dir = std::env::temp_dir().join(format!("didactum-dyn-skill-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("spectroscopy.md"),
        "---\nid: spectroscopy\nname: Spectroscopy Lab\nsummary: IR and NMR peak reading playbook\ntriggers: [nmr spectrum]\n---\nSPECTROSCOPY CRAFT\n- Check chemical shift, integration, and splitting.\n",
    )
    .unwrap();
    let layered = SkillRegistry::load_layered(Some(&dir), true, false);
    let dyn_list = execute_load_skill_with_registry(&json!({ "skill_id": "list" }), &layered).unwrap();
    let dyn_ids: Vec<&str> = dyn_list["skills"].as_array().unwrap().iter().map(|s| s["id"].as_str().unwrap()).collect();
    assert!(dyn_ids.contains(&"spectroscopy"), "list must dynamically include hot skill: {dyn_ids:?}");
    let loaded = execute_load_skill_with_registry(&json!({ "skill_id": "spectroscopy" }), &layered).unwrap();
    assert_eq!(loaded["skill"], "spectroscopy");
    assert!(loaded["instructions"].as_str().unwrap().starts_with("SPECTROSCOPY CRAFT"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn create_slideshow_compiles_json_into_a_verified_deck() {
    let build = parse_create_slideshow_args(&orbit_deck_args(), DEFAULT_LOCALE).unwrap();
    let req = &build.request;
    assert_eq!(req.kind, ExplainerKind::Slideshow);
    assert_eq!(req.tags, ["slideshow", "orbits"], "tagged once, first");
    assert_eq!((req.subject_name.as_deref(), req.topic_name.as_deref()), (Some("Physics"), Some("Orbital Mechanics")));
    assert_eq!(build.slide_ids, ["why-orbits", "two-burns", "delta-v-budget", "check"]);
    assert!(build.warnings.is_empty(), "{:?}", build.warnings);

    let html = &req.html;
    assert!(html.starts_with("<!doctype html>\n<html lang=\"en\" dir=\"ltr\">"));
    assert!(html.contains("<didactum-deck ratio=\"16:9\" theme=\"chalk\" data-title=\"Hohmann Transfers\">"));
    assert!(html.contains(
        "<didactum-slide data-slide-id=\"why-orbits\" data-title=\"Falling, and missing\" data-layout=\"hero\">\n<header><p class=\"dk-eyebrow\">Orbital mechanics</p><h1>Falling, and missing</h1></header>"
    ));
    assert!(html.contains("<aside data-notes><p>Open with the cannonball.</p><p>Pause for predictions.</p></aside>"));
    assert!(html.contains("<li data-build=\"1\">Burn 1 stretches the orbit</li><li data-build=\"2\">Burn 2 rounds it out</li>"));
    assert!(html.contains("<ellipse data-build=\"1\""), "builds inside the SVG survive");
    assert!(html.contains("data-layout=\"compare\">") && html.contains("<p data-build=\"2\">Burn 2: 1.5 km/s</p>"));
    assert!(html.contains("data-slide-id=\"check\" data-title=\"Check yourself\" data-layout=\"quiz\""));
    assert!(html.contains(
        r#"[{"answer":1,"concept":"hohmann","explanation":"It circularizes at the far point.","options":["Periapsis","Apoapsis"],"q":"Where is the second burn?"}]"#
    ));
    assert!(!html.contains("http"), "offline: nothing to fetch");

    // Already canonical: re-sanitizing changes nothing and finds nothing to fix.
    let again = sanitize_explainer_html(html);
    assert!(again.errors.is_empty() && again.warnings.is_empty(), "{:?} {:?}", again.errors, again.warnings);
    assert_eq!(&again.html, html);

    // Duplicate and missing ids become unique stable ids; a bad quiz is refused with the fix.
    let dupes = json!({ "title": "T", "slides": [{ "id": "a", "title": "One" }, { "id": "a", "title": "Two" }, { "title": "!!!" }] });
    assert_eq!(parse_create_slideshow_args(&dupes, DEFAULT_LOCALE).unwrap().slide_ids, ["a", "a-2", "slide-3"]);
    let bad = json!({ "title": "T", "slides": [{ "title": "Q", "quiz": { "q": "?", "options": ["x", "y"], "answer": 2 } }] });
    let err = parse_create_slideshow_args(&bad, DEFAULT_LOCALE).unwrap_err();
    assert!(err.contains("slides[0].quiz has answer 2 but only 2 options"), "{err}");
    let lettered = json!({ "title": "T", "slides": [{ "title": "Q", "quiz": { "prompt": "?", "choices": [{"text": "x"}, {"text": "y"}], "answer": "B" } }] });
    assert!(parse_create_slideshow_args(&lettered, DEFAULT_LOCALE).unwrap().request.html.contains("\"answer\":1"));
    assert!(parse_create_slideshow_args(&json!({ "title": "T", "slides": [] }), DEFAULT_LOCALE).is_err());
    let too_many: Vec<Value> = (0..=MAX_SLIDES).map(|n| json!({ "title": format!("S{n}") })).collect();
    assert!(parse_create_slideshow_args(&json!({ "title": "T", "slides": too_many }), DEFAULT_LOCALE).is_err());
}

#[test]
fn inline_svg_and_slide_html_are_sanitized_but_clean_diagrams_survive() {
    let hostile = concat!(
        "<svg viewBox=\"0 0 100 100\" onload=\"alert(1)\">",
        "<script>alert(2)</script>",
        "<style>@import url(https://evil.example/x.css); body{display:none}</style>",
        "<foreignObject><div>html smuggling</div></foreignObject>",
        "<a href=\"https://evil.example\"><text x=\"5\" y=\"20\">link</text></a>",
        "<a xlink:href=\"java&#10;script:alert(3)\"><text>js</text></a>",
        "<image href=\"//evil.example/track.png\" width=\"10\" height=\"10\"/>",
        "<g style=\"fill:url(https://evil.example/p)\"><rect width=\"1\" height=\"1\"/></g>",
        "<defs><radialGradient id=\"glow\"><stop offset=\"0\" stop-color=\"var(--dk-accent)\"/></radialGradient></defs>",
        "<circle data-build=\"2\" data-slide-id=\"keep\" cx=\"50\" cy=\"50\" r=\"20\" fill=\"url(#glow)\"/>",
        "<use href=\"#glow\"/><title>Clean diagram</title>",
        "</svg>"
    );
    let clean = sanitize_fragment(hostile);
    for gone in ["onload", "<script", "alert(", "@import", "foreignObject", "html smuggling", "evil.example", "javascript", "display:none"] {
        assert!(!clean.html.to_ascii_lowercase().contains(&gone.to_ascii_lowercase()), "{gone} survived: {}", clean.html);
    }
    assert_eq!(clean.stripped, 8, "{}", clean.html);
    for kept in [
        "<svg viewBox=\"0 0 100 100\">",
        "<circle data-build=\"2\" data-slide-id=\"keep\" cx=\"50\" cy=\"50\" r=\"20\" fill=\"url(#glow)\" />",
        "<use href=\"#glow\" />",
        "<title>Clean diagram</title>",
        "<text x=\"5\" y=\"20\">link</text>",
        "stop-color=\"var(--dk-accent)\"",
    ] {
        assert!(clean.html.contains(kept), "{kept} lost: {}", clean.html);
    }
    let twice = sanitize_fragment(&clean.html);
    assert_eq!((twice.html.as_str(), twice.stripped), (clean.html.as_str(), 0), "idempotent");
    // Entity-smuggled schemes are decoded before they are judged.
    for sneaky in ["&#106;avascript:alert(1)", "&#x6A;avascript:x", "java&#9;script:x", "JaVaScRiPt:x", " //evil.example"] {
        let out = sanitize_fragment(&format!("<a href=\"{sneaky}\">x</a>"));
        assert_eq!((out.html.as_str(), out.stripped), ("<a>x</a>", 1), "{sneaky}");
    }

    // Through the tool: the same treatment, and the model hears what was removed.
    let mut args = orbit_deck_args();
    args["slides"][1]["visualSvg"] = Value::String(hostile.to_string());
    args["slides"][0]["bodyHtml"] = Value::String("<p>Hi <img src=x onerror=alert(1)> a < b</p><iframe src=\"x\"></iframe>".into());
    let build = parse_create_slideshow_args(&args, DEFAULT_LOCALE).unwrap();
    assert!(!build.request.html.contains("onerror") && !build.request.html.contains("<iframe"));
    assert!(build.request.html.contains("<p>Hi <img src=\"x\"> a &lt; b</p>"));
    assert!(build.warnings.iter().any(|w| w.contains("stripped 10 unsafe")), "{:?}", build.warnings);
}

#[test]
fn deck_markup_is_a_first_class_validated_study_kit_element() {
    let messy = r#"<didactum-deck theme="neon" ratio="wide"><didactum-slide data-title="A" data-layout="bento"><h2>A</h2><didactum-quiz><script type="application/json">{"questions":[{"prompt":"Q?","choices":["a","b"],"correctIndex":1}]}</script></didactum-quiz></didactum-slide><didactum-slide data-slide-id="Two Words"><p data-build="1">x</p></didactum-slide></didactum-deck>"#;
    let report = normalize_and_validate_study_kit(messy);
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    let html = &report.html;
    assert!(html.starts_with("<didactum-deck>"), "unsupported theme/ratio dropped: {html}");
    assert!(html.contains(r#"<didactum-slide data-slide-id="slide-1" data-title="A">"#), "{html}");
    assert!(html.contains(r#"<didactum-slide data-slide-id="two-words">"#), "{html}");
    assert!(html.contains(r#"[{"answer":1,"concept":"","explanation":"","options":["a","b"],"q":"Q?"}]"#), "nested kit elements are normalized");
    assert!(html.contains(r#"<p data-build="1">x</p>"#));
    assert!(report.warnings.iter().any(|w| w.contains("theme=\"neon\"")));
    assert!(report.warnings.iter().any(|w| w.contains("data-layout=\"bento\"")));
    assert_eq!(normalize_and_validate_study_kit(html).html, *html, "idempotent");

    for (broken, expect) in [
        ("<didactum-deck><p>no slides</p></didactum-deck>", "no <didactum-slide>"),
        (r#"<didactum-deck><didactum-slide data-slide-id="a"></didactum-slide><didactum-slide data-slide-id="a"></didactum-slide></didactum-deck>"#, "two slides with data-slide-id=\"a\""),
        ("<didactum-deck><didactum-slide data-slide-id=\"a\">", "never closed"),
    ] {
        let report = sanitize_explainer_html(broken);
        assert!(report.errors.iter().any(|e| e.contains(expect)), "{broken}: {:?}", report.errors);
    }
}

#[test]
fn one_slide_is_patched_surgically_and_everything_else_stays_byte_identical() {
    let deck = parse_create_slideshow_args(&orbit_deck_args(), DEFAULT_LOCALE).unwrap().request.html;
    let replacement = r#"<didactum-slide data-title="Two burns, drawn" data-layout="diagram"><header><h2>Two burns, drawn</h2></header><figure class="dk-visual"><svg viewBox="0 0 10 10"><circle r="3"/></svg></figure></didactum-slide>"#;
    let patched = replace_slide(&deck, "two-burns", replacement).unwrap();

    let start = deck.find(r#"<didactum-slide data-slide-id="two-burns""#).unwrap();
    let end = deck[start..].find("</didactum-slide>").unwrap() + start + "</didactum-slide>".len();
    assert_eq!(&patched[..start], &deck[..start]);
    // Its embedded source still says what the old slide said, so it goes with the edit.
    let (before, rest) = deck[end..].split_once(r#"<script type="application/json" id="dk-source">"#).expect("compiled source");
    let after = rest.split_once("</script>").unwrap().1;
    assert!(patched.ends_with(&format!("{before}{after}")));
    assert!(patched.contains(r#"<didactum-slide data-slide-id="two-burns" data-title="Two burns, drawn" data-layout="diagram">"#));
    assert!(!patched.contains("Burn 1 stretches the orbit"));
    assert!(sanitize_explainer_html(&patched).errors.is_empty());

    let err = replace_slide(&deck, "nope", replacement).unwrap_err();
    assert!(err.contains("why-orbits, two-burns, delta-v-budget, check"), "{err}");
    let renamed = replacement.replace("<didactum-slide ", "<didactum-slide data-slide-id=\"other\" ");
    assert!(replace_slide(&deck, "two-burns", &renamed).unwrap_err().contains("keep slide ids stable"));
    assert!(replace_slide(&deck, "two-burns", "<section>not a slide</section>").is_err());
    assert!(replace_slide(&deck, "two-burns", &format!("{replacement}<p>trailing</p>")).is_err());

    // The tool-level contract: slide_id + slide_html becomes an ordinary html patch.
    let args = json!({ "explainer_id": "exp_1", "version_note": "redraw", "slide_id": "two-burns", "slide_html": replacement });
    assert_eq!(slide_patch_target(&args).as_deref(), Some("exp_1"));
    let resolved = resolve_slide_patch(&args, &deck).unwrap();
    assert_eq!(resolved["html"].as_str(), Some(patched.as_str()));
    assert!(resolved.get("slide_id").is_none() && resolved.get("slide_html").is_none());
    assert_eq!(slide_patch_target(&json!({ "explainer_id": "x", "html": "<p>", "slide_id": "a" })), None);
}

// ---------------------------------------------------------------------------------------------
// End to end: a learner asks for a slideshow; the tutor loads the skill, compiles the deck, then
// redraws one slide by id.
// ---------------------------------------------------------------------------------------------

#[derive(Default)]
struct DeckState {
    created: Vec<CreateExplainerRequest>,
    patched: Vec<PatchExplainerRequest>,
}

#[derive(Clone, Default)]
struct DeckHost {
    state: Arc<Mutex<DeckState>>,
}

fn unused<T: Send + 'static>() -> BoxFuture<'static, Result<T, TutorError>> {
    Box::pin(async { Err(TutorError::Host("not used in this test".into())) })
}

impl TutorHost for DeckHost {
    fn list_library_outline(&self) -> BoxFuture<'_, Result<LibraryOutline, TutorError>> {
        Box::pin(async { Ok(LibraryOutline::default()) })
    }
    fn create_explainer(&self, req: CreateExplainerRequest) -> BoxFuture<'_, Result<ExplainerWriteResult, TutorError>> {
        let state = self.state.clone();
        Box::pin(async move {
            let res = ExplainerWriteResult {
                explainer_id: "exp_1".into(),
                slug: req.slug.clone(),
                title: req.title.clone(),
                version: 1,
                subject_name: req.subject_name.clone(),
                topic_name: req.topic_name.clone(),
                rerouted: None,
                rendered: None,
            };
            state.lock().unwrap().created.push(req);
            Ok(res)
        })
    }
    fn patch_explainer(&self, req: PatchExplainerRequest) -> BoxFuture<'_, Result<ExplainerWriteResult, TutorError>> {
        let state = self.state.clone();
        Box::pin(async move {
            let res = ExplainerWriteResult {
                explainer_id: req.explainer_id.clone(),
                slug: "hohmann-transfers".into(),
                title: "Hohmann Transfers".into(),
                version: 2,
                subject_name: None,
                topic_name: None,
                rerouted: None,
                rendered: None,
            };
            state.lock().unwrap().patched.push(req);
            Ok(res)
        })
    }
    fn get_explainer(&self, explainer_id: &str) -> BoxFuture<'_, Result<ExplainerReadResult, TutorError>> {
        let state = self.state.clone();
        let id = explainer_id.to_string();
        Box::pin(async move {
            let guard = state.lock().unwrap();
            let saved = guard.created.last().ok_or_else(|| TutorError::Host("nothing saved".into()))?;
            Ok(ExplainerReadResult {
                detail: ExplainerDetail {
                    summary: ExplainerSummary {
                        id,
                        slug: saved.slug.clone(),
                        title: saved.title.clone(),
                        kind: saved.kind,
                        difficulty: Difficulty::Intermediate,
                        summary: saved.summary.clone(),
                        subject_id: None,
                        subject_name: None,
                        subject_color: None,
                        topic_id: None,
                        topic_name: None,
                        tags: saved.tags.clone(),
                        pinned: false,
                        mastery_score: 0.0,
                        current_version: 1,
                        due_cards: 0,
                        created_at: 0,
                        updated_at: 0,
                        last_studied_at: None,
                    },
                    state: json!({}),
                    state_revision: 0,
                    store: json!({}),
                    versions: Vec::new(),
                    links: Vec::new(),
                    flashcards: Vec::new(),
                    recent_quizzes: Vec::new(),
                    origin_chat: None,
                },
                html: saved.html.clone(),
            })
        })
    }
    fn create_quiz(&self, _: CreateQuizRequest) -> BoxFuture<'_, Result<ExplainerWriteResult, TutorError>> { unused() }
    fn create_flashcards(&self, _: CreateFlashcardsRequest) -> BoxFuture<'_, Result<FlashcardsWriteResult, TutorError>> { unused() }
    fn organize_library(&self, _: OrganizeLibraryRequest) -> BoxFuture<'_, Result<OrganizeLibraryResult, TutorError>> { unused() }
    fn link_concepts(&self, _: LinkConceptsRequest) -> BoxFuture<'_, Result<LinkConceptsResult, TutorError>> { unused() }
    fn search_library(&self, _: SearchQuery) -> BoxFuture<'_, Result<Vec<SearchHit>, TutorError>> { unused() }
    fn log_mastery(&self, _: LogMasteryRequest) -> BoxFuture<'_, Result<LogMasteryResult, TutorError>> { unused() }
}

async fn read_request_body(stream: &mut tokio::net::TcpStream) -> Value {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 8192];
    let header_end = loop {
        let n = stream.read(&mut tmp).await.expect("read request");
        assert!(n > 0, "unexpected EOF reading headers");
        buf.extend_from_slice(&tmp[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos + 4;
        }
    };
    let headers = String::from_utf8_lossy(&buf[..header_end]).to_ascii_lowercase();
    let length: usize = headers
        .lines()
        .find_map(|l| l.strip_prefix("content-length:").map(|v| v.trim().parse().unwrap()))
        .unwrap_or(0);
    while buf.len() < header_end + length {
        let n = stream.read(&mut tmp).await.expect("read body");
        assert!(n > 0, "unexpected EOF reading body");
        buf.extend_from_slice(&tmp[..n]);
    }
    serde_json::from_slice(&buf[header_end..header_end + length]).expect("JSON body")
}

async fn reply(stream: &mut tokio::net::TcpStream, delta: Value, finish: &str) {
    let head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n";
    let chunk = json!({ "choices": [{ "delta": delta, "finish_reason": finish }] });
    stream.write_all(head.as_bytes()).await.unwrap();
    stream.write_all(format!("data: {chunk}\n\n").as_bytes()).await.unwrap();
    stream.write_all(b"data: [DONE]\n\n").await.unwrap();
    let _ = stream.shutdown().await;
}

fn call(id: &str, index: usize, name: &str, args: Value) -> Value {
    json!({ "index": index, "id": id, "type": "function", "function": { "name": name, "arguments": args.to_string() } })
}

#[tokio::test]
async fn a_slideshow_turn_auto_loads_the_skill_compiles_the_deck_and_patches_one_slide() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let bodies = Arc::new(Mutex::new(Vec::<Value>::new()));
    let sink = bodies.clone();
    let server = tokio::spawn(async move {
        let mut deck_args = orbit_deck_args();
        deck_args["kind"] = json!("slideshow");
        let turns = [
            (json!({ "tool_calls": [
                call("c1", 0, "load_skill", json!({ "skill_id": "visual-explainer" })),
                call("c2", 1, "make", deck_args),
            ]}), "tool_calls"),
            (json!({ "tool_calls": [
                call("c3", 0, "make", json!({
                    "kind": "slideshow",
                    "update": "exp_1",
                    "title": "Hohmann Transfers",
                    "version_note": "Redraw the burns",
                    "slides": [{
                        "id": "two-burns",
                        "title": "Burns, drawn",
                        "layout": "diagram",
                        "visualSvg": "<svg viewBox=\"0 0 10 10\"><circle r=\"3\"/></svg>"
                    }]
                })),
            ]}), "tool_calls"),
            (json!({ "content": "Your Hohmann deck is ready: press G for the overview." }), "stop"),
        ];
        for (delta, finish) in turns {
            let (mut sock, _) = listener.accept().await.unwrap();
            let body = read_request_body(&mut sock).await;
            sink.lock().unwrap().push(body);
            reply(&mut sock, delta, finish).await;
        }
    });

    let engine = TutorEngine::new(InklingClient::new(InklingClientConfig::new(format!("http://{addr}"), "k", "m")));
    let host = DeckHost::default();
    let (tx, mut rx) = mpsc::unbounded_channel();
    let output = engine
        .run_turn(
            TurnRequest {
                conversation_id: "conv".into(),
                history: Vec::new(),
                user_text: "Build a slideshow on Hohmann transfers for my study group".into(),
                attachments: Vec::new(),
                active_explainer: None,
                trail: Vec::new(),
                cancel: CancelToken::new(),
            },
            &host,
            &tx,
        )
        .await
        .expect("turn succeeds");
    server.await.unwrap();

    assert_eq!(output.turns_used, 3);
    let summaries: Vec<(&str, bool)> = output.tool_calls.iter().map(|t| (t.summary.as_str(), t.ok)).collect();
    assert_eq!(
        summaries,
        [
            ("Loaded skill \"kit\"", true),
            ("Created slideshow \"Hohmann Transfers\" (4 slides)", true),
            ("Updated slideshow \"Hohmann Transfers\" to v2", true),
        ]
    );
    assert_eq!(output.updated_explainer_ids, ["exp_1"]);

    let bodies = bodies.lock().unwrap();
    // Playbooks load on demand as tool results: zero [ACTIVE SKILL:] mutations in system prompt.
    let system = bodies[0]["messages"][0]["content"].as_str().unwrap();
    assert!(system.starts_with(DIDACTUM_STATIC_SYSTEM_PROMPT));
    assert!(!system.contains("[ACTIVE SKILL:"));
    // Every round sends the same system prompt and tool list: the cached prefix holds all turn.
    for body in bodies.iter() {
        assert_eq!(body["messages"][0], bodies[0]["messages"][0]);
        assert_eq!(body["tools"], bodies[0]["tools"]);
        assert_eq!(body["tools"].as_array().unwrap().len(), 13);
    }
    let tool_results: Vec<Value> = bodies[1]["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|m| m["role"] == "tool")
        .map(|m| serde_json::from_str(m["content"].as_str().unwrap()).unwrap())
        .collect();
    assert!(tool_results[0]["instructions"].as_str().unwrap().starts_with("OFFLINE STUDY KIT CRAFT"));
    assert_eq!(tool_results[1]["slideIds"], json!(["why-orbits", "two-burns", "delta-v-budget", "check"]));
    assert!(tool_results[1].to_string().len() < 512, "compact: the deck HTML is never echoed");

    let state = host.state.lock().unwrap();
    let saved = &state.created[0].html;
    let patched = &state.patched[0];
    assert_eq!(patched.version_note, "Redraw the burns");
    assert!(patched.html.contains(r#"<didactum-slide data-slide-id="two-burns" data-title="Burns, drawn" data-layout="diagram">"#));
    let untouched = saved.find(r#"<didactum-slide data-slide-id="delta-v-budget""#).unwrap();
    let deck_end = saved.find("</didactum-deck>").unwrap();
    assert!(patched.html.contains(&saved[untouched..deck_end]), "later slides are byte-identical");
    let before = saved.find(r#"<didactum-slide data-slide-id="two-burns""#).unwrap();
    assert_eq!(&patched.html[..before], &saved[..before], "earlier slides are byte-identical");

    let mut updated = 0;
    while let Ok(event) = rx.try_recv() {
        if let TutorStreamEvent::ExplainerUpdated { version, .. } = event {
            updated += 1;
            assert_eq!(version, updated);
        }
    }
    assert_eq!(updated, 2);
}
