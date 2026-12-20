use db::{
    export_weekly_digest_html, AppendMessageInput, CreateExplainerInput, DidactumDb,
    ExportAppearance, NewFlashcard, RecordStudySessionInput,
};
use protocol::locale::resolve_locale;
use protocol::types::{FlashcardRating, StudySessionKind};

#[test]
fn study_session_ledger_rolls_up_7_day_and_30_day_digest_without_chat_leaks() {
    let db = DidactumDb::open_in_memory().expect("db");
    let physics = db
        .create_explainer(CreateExplainerInput {
            title: "Wave Interference".to_string(),
            subject: Some("Physics".to_string()),
            html_body: "<p>Waves</p>".to_string(),
            ..Default::default()
        })
        .expect("physics");
    let cards = db
        .add_flashcards(
            &physics.summary.id,
            vec![NewFlashcard {
                front: "Constructive phase?".to_string(),
                back: "0 or 2pi".to_string(),
                hint: None,
            }],
        )
        .expect("cards");
    db.rate_flashcard(&cards[0].id, FlashcardRating::Good)
        .expect("rate");

    let misc = db
        .record_misconception(
            &physics.summary.id,
            "Wave Speed",
            "Louder waves travel faster",
            "Speed depends on medium, not amplitude",
        )
        .expect("misc");
    db.resolve_misconception(&misc.id).expect("resolve");

    // Private chat message that must NEVER appear in digest or HTML export.
    let conv = db
        .create_conversation("Private Tutor Chat", None, Some(&physics.summary.id))
        .expect("conv");
    db.append_message(AppendMessageInput {
        conversation_id: conv.id,
        role: "user".to_string(),
        content: "SECRET_PRIVATE_CHAT_TRANSCRIPT_DO_NOT_EXPORT".to_string(),
        reasoning: None,
        tool_calls: Vec::new(),
        attachment_ids: Vec::new(),
    })
    .expect("msg");

    // Anchor "now" at 2026-12-19T12:00:00Z = 1_797_681_600.
    let now = 1_797_681_600_i64;
    let day = 86_400_i64;

    // Day 0 (today): passed quiz + trap check.
    db.record_study_session(RecordStudySessionInput {
        kind: StudySessionKind::Quiz,
        explainer_id: Some(physics.summary.id.clone()),
        quizzes_passed: 1,
        score: Some(0.9),
        created_at: Some(now - 600),
        ..Default::default()
    })
    .expect("quiz");
    db.record_study_session(RecordStudySessionInput {
        kind: StudySessionKind::TrapCheck,
        explainer_id: Some(physics.summary.id.clone()),
        title: Some("Wave Speed".to_string()),
        misconceptions_cleared: 1,
        created_at: Some(now - 300),
        ..Default::default()
    })
    .expect("trap");

    // Day -2: flashcard review + lab fix.
    db.record_study_session(RecordStudySessionInput {
        kind: StudySessionKind::Flashcards,
        explainer_id: Some(physics.summary.id.clone()),
        cards_reviewed: 12,
        created_at: Some(now - 2 * day),
        ..Default::default()
    })
    .expect("cards");
    db.record_study_session(RecordStudySessionInput {
        kind: StudySessionKind::LabFix,
        explainer_id: Some(physics.summary.id.clone()),
        quizzes_passed: 1,
        score: Some(1.0),
        created_at: Some(now - 2 * day + 120),
        ..Default::default()
    })
    .expect("lab");

    // Day -14 (outside 7d, inside 30d): cast recap.
    db.record_study_session(RecordStudySessionInput {
        kind: StudySessionKind::CastRecap,
        title: Some("Cast · Physics".to_string()),
        cards_reviewed: 4,
        created_at: Some(now - 14 * day),
        ..Default::default()
    })
    .expect("cast");

    // Day -45 (outside 30d): excluded from both 7d and 30d rollups.
    db.record_study_session(RecordStudySessionInput {
        kind: StudySessionKind::Quiz,
        quizzes_passed: 1,
        cards_reviewed: 99,
        created_at: Some(now - 45 * day),
        ..Default::default()
    })
    .expect("old");

    let digest = db.get_study_digest_at(now, 0).expect("digest");
    assert_eq!(digest.days.len(), 7);
    assert_eq!(digest.week.sessions_completed, 4);
    assert_eq!(digest.week.active_days, 2);
    assert_eq!(digest.week.cards_reviewed, 12);
    assert_eq!(digest.week.quizzes_passed, 2);
    assert_eq!(digest.week.misconceptions_cleared, 1);

    assert_eq!(digest.month.sessions_completed, 5);
    assert_eq!(digest.month.active_days, 3);
    assert_eq!(digest.month.cards_reviewed, 16);
    assert_eq!(digest.month.quizzes_passed, 2);
    assert_eq!(digest.month.misconceptions_cleared, 1);

    // 7-day rhythm ordered oldest -> today: index 4 is today - 2d (2 sessions), index 6 is today (2 sessions).
    assert_eq!(digest.days[4].sessions_completed, 2);
    assert_eq!(digest.days[6].sessions_completed, 2);
    assert_eq!(digest.days[5].sessions_completed, 0);

    // Verified subject mastery and repaired misconceptions present.
    assert!(digest
        .subjects
        .iter()
        .any(|s| s.subject_name == "Physics" && s.average_mastery > 0.0 && s.sessions_completed == 4));
    assert_eq!(digest.repaired_misconceptions.len(), 1);
    assert_eq!(digest.repaired_misconceptions[0].concept, "Wave Speed");

    // Offline HTML digest export: self-contained, escaped, zero external URLs, zero chat transcripts.
    let html = export_weekly_digest_html(
        &digest,
        Some("Maya <script>alert(1)</script>"),
        &ExportAppearance {
            theme: "light",
            skin: "classic",
            locale: resolve_locale("en"),
        },
    );
    let lower = html.to_ascii_lowercase();
    assert!(!lower.contains("http://"));
    assert!(!lower.contains("https://"));
    assert!(!lower.contains("<script"));
    assert!(!lower.contains("<link "));
    assert!(html.contains("connect-src 'none'"));
    assert!(html.contains("Maya &lt;script&gt;alert(1)&lt;/script&gt;"));
    assert!(html.contains("Physics"));
    assert!(html.contains("Wave Speed"));
    assert!(html.contains("Speed depends on medium, not amplitude"));
    assert!(!html.contains("SECRET_PRIVATE_CHAT_TRANSCRIPT_DO_NOT_EXPORT"));
}
