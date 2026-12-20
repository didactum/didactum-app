use db::{
    parse_cheatsheet_enrichment, CheatsheetRequest, CreateExplainerInput, DidactumDb, ExamMiss,
    ExamResult, ExportAppearance, ExportAssets, NewFlashcard, TopicReadiness,
};
use protocol::locale::{resolve_locale, DEFAULT_LOCALE};
use protocol::types::{Difficulty, ExplainerKind, FlashcardRating, SearchQuery};
use serde_json::json;

#[test]
fn deterministic_offline_cheatsheet_synthesizes_topic_summaries_cards_traps_and_self_checks() {
    let db = DidactumDb::open_in_memory().unwrap();

    let waves = db
        .create_explainer(CreateExplainerInput {
            title: "Wave Mechanics".into(),
            kind: ExplainerKind::Lesson,
            difficulty: Difficulty::Intermediate,
            summary: "Wave speed equals frequency times wavelength.".into(),
            subject: Some("Physics".into()),
            topic: Some("Oscillations".into()),
            html_body: r#"<didactum-quiz>[{"q":"What stays fixed across media?","options":["Frequency","Wavelength"],"answer":0,"concept":"Frequency invariance","explanation":"The source sets frequency."}]</didactum-quiz>"#.into(),
            ..Default::default()
        })
        .unwrap();

    // Add two cards: one rated Easy (not due), one rated Again (lapsed & due/missed).
    let cards = db
        .add_flashcards(
            &waves.summary.id,
            vec![
                NewFlashcard {
                    front: "Wave speed formula?".into(),
                    back: "v = f * lambda".into(),
                    hint: Some("Multiply frequency by wavelength".into()),
                },
                NewFlashcard {
                    front: "Phase velocity vs group velocity?".into(),
                    back: "Group velocity carries energy in dispersive media.".into(),
                    hint: None,
                },
            ],
        )
        .unwrap();
    db.rate_flashcard(&cards[0].id, FlashcardRating::Easy).unwrap();
    db.rate_flashcard(&cards[1].id, FlashcardRating::Again).unwrap();

    // Record a misconception + quiz miss.
    db.record_misconception(
        &waves.summary.id,
        "Frequency invariance",
        "Frequency doubles when a wave enters denser glass",
        "Frequency stays fixed by the source; wavelength changes instead.",
    )
    .unwrap();
    db.record_quiz_attempt(
        &waves.summary.id,
        1,
        2,
        vec!["Frequency invariance".into()],
    )
    .unwrap();

    // Also add an unrelated topic in Physics so topic scoping is verified.
    let _optics = db
        .create_explainer(CreateExplainerInput {
            title: "Snell Law".into(),
            kind: ExplainerKind::Lesson,
            summary: "n1 sin(theta1) = n2 sin(theta2)".into(),
            subject: Some("Physics".into()),
            topic: Some("Optics".into()),
            html_body: "<p>Refraction</p>".into(),
            ..Default::default()
        })
        .unwrap();

    let quiz_html = r#"<didactum-quiz>[{"q":"What stays fixed across media?","options":["Frequency","Wavelength"],"answer":0,"concept":"Frequency invariance","explanation":"The source sets frequency."}]</didactum-quiz>"#;
    let synthesized = db
        .synthesize_cheatsheet(
            &CheatsheetRequest {
                subject: Some("Physics".into()),
                topic: Some("Oscillations".into()),
                ..Default::default()
            },
            DEFAULT_LOCALE,
            |id, _| (id == waves.summary.id).then(|| quiz_html.to_string()),
        )
        .unwrap();

    assert_eq!(synthesized.subject.as_deref(), Some("Physics"));
    assert_eq!(synthesized.topic.as_deref(), Some("Oscillations"));
    assert_eq!(synthesized.lesson_summaries.len(), 1);
    assert_eq!(synthesized.lesson_summaries[0].title, "Wave Mechanics");
    assert_eq!(synthesized.cards.len(), 2);
    // Lapsed card ranks first ahead of Easy-scheduled card.
    assert_eq!(synthesized.cards[0].front, "Phase velocity vs group velocity?");
    assert_eq!(synthesized.misconceptions.len(), 1);
    assert_eq!(synthesized.self_checks.len(), 1);
    assert!(synthesized.html.contains("Wave Mechanics"));
    assert!(synthesized.html.contains("Frequency doubles when a wave enters denser glass"));
    assert!(synthesized.html.contains("<didactum-flashcards"));
    assert!(synthesized.html.contains("<didactum-quiz"));

    // Standalone HTML export works cleanly offline with zero external URLs.
    let saved = db.create_explainer(synthesized.clone().into_create_input()).unwrap();
    assert_eq!(saved.summary.kind, ExplainerKind::Cheatsheet);
    let exported = db::export_standalone_html(
        &saved,
        &synthesized.html,
        &ExportAssets {
            kit_css: "@media print{body{color:#000}}",
            runtime_js: "window.__R=1;",
            kit_js: "window.__K=1;",
            siblings: &[],
        },
        &ExportAppearance {
            theme: "light",
            skin: "classic",
            locale: DEFAULT_LOCALE,
        },
    );
    assert!(!exported.contains("http://") && !exported.contains("https://"));
    assert!(exported.contains("<didactum-flashcards"));
    assert!(exported.contains("<didactum-quiz"));

    // Cheatsheets are excluded from subsequent subject synthesis and searchable under kind:cheatsheet.
    let found = db
        .list_explainers(&SearchQuery {
            kind: Some(ExplainerKind::Cheatsheet),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].id, saved.summary.id);
}

#[test]
fn cheatsheet_synthesis_supports_post_exam_misses_rtl_and_enrichment_merge() {
    let db = DidactumDb::open_in_memory().unwrap();
    let e1 = db
        .create_explainer(CreateExplainerInput {
            title: "الميكانيكا".into(),
            kind: ExplainerKind::Lesson,
            summary: "قانون نيوتن الثاني".into(),
            subject: Some("Physics".into()),
            topic: Some("Dynamics".into()),
            html_body: "<p>F = ma</p>".into(),
            ..Default::default()
        })
        .unwrap();

    let exam_result = ExamResult {
        correct: 0,
        total: 1,
        topics: vec![TopicReadiness {
            name: "Dynamics".into(),
            correct: 0,
            total: 1,
        }],
        misses: vec![ExamMiss {
            id: "q1".into(),
            explainer_id: e1.summary.id.clone(),
            concept: "Net force".into(),
            prompt: "What determines acceleration?".into(),
            picked: "Velocity alone".into(),
        }],
    };

    let ar = resolve_locale("ar");
    let synth = db
        .synthesize_cheatsheet(
            &CheatsheetRequest {
                exam_result: Some(exam_result),
                ..Default::default()
            },
            ar,
            |_, _| None,
        )
        .unwrap();

    assert!(synth.html.contains("lang=\"ar\" dir=\"rtl\""));
    assert_eq!(synth.misconceptions.len(), 1);
    assert_eq!(synth.misconceptions[0].wrong_belief, "Velocity alone");

    // Tutor enrichment merges synthesis/mnemonics/extra cards without dropping deterministic traps.
    let enrichment = parse_cheatsheet_enrichment(&json!({
        "summary": "Focus on net force vs velocity.",
        "synthesis": ["Acceleration tracks net force, never velocity."],
        "mnemonics": [{"concept": "Net force", "hook": "F=ma connects push to change in motion."}],
        "cards": [{"front": "When F_net = 0?", "back": "Acceleration is zero (constant velocity)."}],
        "questions": [{"q": "If net force is zero, velocity is?", "options": ["Constant", "Zero only"], "answer": 0}]
    }));
    let (enriched_html, enriched_summary) = synth.render_enriched_html(&enrichment, ar);
    assert_eq!(enriched_summary, "Focus on net force vs velocity.");
    assert!(enriched_html.contains("Acceleration tracks net force, never velocity."));
    assert!(enriched_html.contains("Velocity alone"));
    assert!(enriched_html.contains("When F_net = 0?"));
    assert!(enriched_html.contains("<didactum-quiz"));
}
