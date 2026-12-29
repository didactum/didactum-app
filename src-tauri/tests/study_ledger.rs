//! End-to-end command & Cast recap tests for the offline study session ledger and digest export.

use std::sync::Arc;

use didactum_desktop_lib::cast_lesson::save_recap_to_profile;
use didactum_desktop_lib::cast_sight::CastRecap;
use didactum_desktop_lib::commands::dispatch_command;
use didactum_desktop_lib::state::{AppState, AppStateConfig};
use didactum_desktop_lib::tutor_host::AppTutorHost;
use protocol::{Difficulty, ExplainerKind};
use serde_json::json;
use tutor::{CreateExplainerRequest, TutorHost};

#[tokio::test]
async fn commands_and_cast_recap_persist_sessions_and_export_digest_without_chats() {
    let dir = std::env::temp_dir().join(format!("didactum-study-ledger-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("temp dir");
    let state = Arc::new(
        AppState::init(AppStateConfig {
            data_dir: dir.clone(),
            extra_app_origins: Vec::new(),
            external_server_url: Some("http://127.0.0.1:9".to_string()),
            external_server_api_key: None,
            local_engine_binary_override: None,
        })
        .await
        .expect("init state"),
    );

    let host = AppTutorHost::new(Arc::clone(&state));
    let lesson = host
        .create_explainer(CreateExplainerRequest {
            title: "Wave Optics".into(),
            slug: "wave-optics".into(),
            kind: ExplainerKind::Lesson,
            difficulty: Difficulty::Intermediate,
            summary: "Diffraction and interference".into(),
            subject_name: Some("Physics".into()),
            topic_name: None,
            tags: vec![],
            html: "<!doctype html><html><body><p>Waves</p></body></html>".into(),
            version_note: "v1".into(),
        })
        .await
        .expect("create explainer");

    // Seed a private chat that must never leak into digest or HTML export.
    let conv = state
        .db()
        .create_conversation("Private Chat", None, Some(&lesson.explainer_id))
        .expect("conv");
    state
        .db()
        .append_message(db::AppendMessageInput {
            conversation_id: conv.id,
            role: "user".to_string(),
            content: "PRIVATE_CHAT_SHOULD_NEVER_EXPORT".to_string(),
            reasoning: None,
            tool_calls: vec![],
            attachment_ids: vec![],
        })
        .expect("msg");

    // 1. quiz_submit
    dispatch_command(
        &state,
        "explainer_action",
        json!({
            "explainerId": lesson.explainer_id,
            "name": "quiz_submit",
            "payload": { "correctCount": 4, "totalCount": 5, "missedConcepts": [] }
        }),
    )
    .await
    .expect("quiz_submit");

    // 2. lab fix via quiz_submit with source: "lab"
    dispatch_command(
        &state,
        "explainer_action",
        json!({
            "explainerId": lesson.explainer_id,
            "name": "quiz_submit",
            "payload": { "correctCount": 1, "totalCount": 1, "missedConcepts": [], "source": "lab" }
        }),
    )
    .await
    .expect("lab fix");

    // 3. flashcard review completion
    dispatch_command(
        &state,
        "record_study_session",
        json!({
            "kind": "flashcards",
            "explainerId": lesson.explainer_id,
            "cardsReviewed": 8
        }),
    )
    .await
    .expect("flashcard session");

    // 4. Trap Check resolution
    let misc = state
        .db()
        .record_misconception(
            &lesson.explainer_id,
            "Slit Width",
            "Wider slit spreads fringes more",
            "Narrower slit widens the diffraction pattern",
        )
        .expect("record misc");
    dispatch_command(&state, "resolve_misconception", json!({ "id": misc.id }))
        .await
        .expect("resolve misc");

    // 5. Cast recap save
    let recap = CastRecap {
        device_name: "Classroom iPad".into(),
        snapshots: vec![],
        notes: vec![],
        misconceptions: vec![],
        utterances: vec![],
    };
    save_recap_to_profile(&state, &state.db(), &state.blobs(), &recap).expect("save recap");

    let digest = dispatch_command(&state, "get_study_digest", json!({ "tzOffsetSecs": 0 }))
        .await
        .expect("get_study_digest");
    assert_eq!(digest["week"]["sessionsCompleted"], 5);
    assert_eq!(digest["week"]["activeDays"], 1);
    assert_eq!(digest["week"]["cardsReviewed"], 8);
    assert_eq!(digest["week"]["quizzesPassed"], 2);
    assert_eq!(digest["week"]["misconceptionsCleared"], 1);
    assert_eq!(digest["repairedMisconceptions"].as_array().map(Vec::len), Some(1));

    // Export standalone HTML for the active learner and verify zero chat leaks.
    let exported = dispatch_command(&state, "export_study_digest_html", json!({ "tzOffsetSecs": 0 }))
        .await
        .expect("export_study_digest_html");
    let html = exported["html"].as_str().expect("html");
    assert!(exported["filename"].as_str().unwrap().ends_with("-weekly-digest.html"));
    assert!(html.contains("Physics"));
    assert!(html.contains("Slit Width"));
    assert!(html.contains("Narrower slit widens the diffraction pattern"));
    assert!(!html.contains("PRIVATE_CHAT_SHOULD_NEVER_EXPORT"));

    // Create a second learner and verify per-learner isolation in get_study_digest.
    let created = dispatch_command(
        &state,
        "profiles_create",
        json!({ "name": "Leo", "color": "#16a34a", "switchTo": false }),
    )
    .await
    .expect("create leo");
    let leo_id = created["profile"]["id"].as_str().unwrap().to_string();
    let leo_digest = dispatch_command(
        &state,
        "get_study_digest",
        json!({ "profileId": leo_id, "tzOffsetSecs": 0 }),
    )
    .await
    .expect("leo digest");
    assert_eq!(leo_digest["week"]["sessionsCompleted"], 0);

    state.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}
