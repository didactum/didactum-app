use std::time::Duration;

use db::CreateExplainerInput;
use didactum_desktop_lib::commands::dispatch_command;
use didactum_desktop_lib::state::{AppState, AppStateConfig};
use serde_json::json;

async fn state_in(dir: &std::path::Path) -> std::sync::Arc<AppState> {
    std::sync::Arc::new(
        AppState::init(AppStateConfig {
            data_dir: dir.to_path_buf(),
            extra_app_origins: Vec::new(),
            external_server_url: Some("http://127.0.0.1:9".to_string()),
            external_server_api_key: None,
            local_engine_binary_override: None,
        })
        .await
        .expect("init state"),
    )
}

fn lesson(state: &AppState, title: &str, text: &str) -> String {
    let detail = state
        .db()
        .create_explainer(CreateExplainerInput {
            title: title.to_string(),
            html_body: format!("<html><body><p>{text}</p></body></html>"),
            ..Default::default()
        })
        .expect("create explainer");
    state
        .profiles
        .active()
        .blobs
        .write_explainer_files(&detail.summary.id, 1, &[("index.html".to_string(), format!("<html><body><p>{text}</p></body></html>").into_bytes())])
        .expect("write lesson html");
    detail.summary.id
}

async fn until<T>(mut probe: impl FnMut() -> Option<T>) -> Option<T> {
    for _ in 0..60 {
        if let Some(found) = probe() {
            return Some(found);
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    None
}

async fn quiz(state: &std::sync::Arc<AppState>, id: &str, correct: i64, missed: &[&str]) {
    dispatch_command(
        state,
        "explainer_action",
        json!({ "explainerId": id, "name": "quiz_submit",
                "payload": { "correctCount": correct, "totalCount": 10, "missedConcepts": missed } }),
    )
    .await
    .expect("quiz_submit");
}

#[tokio::test]
async fn a_failed_quiz_leaves_rescue_cards_and_a_hint_without_a_model() {
    let dir = std::env::temp_dir().join(format!("didactum-steward-{}", uuid::Uuid::new_v4().simple()));
    std::fs::create_dir_all(&dir).unwrap();
    let state = state_in(&dir).await;
    let id = lesson(&state, "Motion basics", "Velocity is the rate of change of position over time. Mass resists acceleration.");

    quiz(&state, &id, 3, &["velocity"]).await;

    let cards = until(|| state.db().get_explainer(&id).ok().map(|d| d.flashcards).filter(|c| !c.is_empty())).await.expect("rescue cards");
    assert!(cards.len() <= 3);
    assert!(cards[0].back.starts_with("Velocity is the rate"), "{:?}", cards[0]);
    let detail = until(|| state.db().get_explainer(&id).ok().filter(|d| d.store.get("steward_hint").is_some())).await.expect("hint");
    assert!(detail.store["steward_hint"].as_str().unwrap().contains("Walk me through velocity"));

    // Retaking inside the cooldown writes nothing more.
    quiz(&state, &id, 3, &["velocity"]).await;
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(state.db().get_explainer(&id).unwrap().flashcards.len(), cards.len());
    state.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn calibration_fills_defaults_and_never_overrides_an_edited_level() {
    let dir = std::env::temp_dir().join(format!("didactum-steward-cal-{}", uuid::Uuid::new_v4().simple()));
    std::fs::create_dir_all(&dir).unwrap();
    let state = state_in(&dir).await;
    let id = lesson(&state, "Limits", "A limit describes the value a function approaches near a point.");
    for _ in 0..5 {
        quiz(&state, &id, 10, &[]).await;
    }
    let host = didactum_desktop_lib::tutor_host::AppTutorHost::new(std::sync::Arc::clone(&state));
    use tutor::TutorHost as _;
    let level = until(|| {
        let profile = didactum_desktop_lib::steward::effective_profile(&state.db());
        (profile.level != "beginner").then_some(profile.level)
    })
    .await
    .expect("calibrated level");
    assert_eq!(level, "intermediate");
    assert_eq!(host.get_learner_profile().await.unwrap().unwrap().level, "intermediate");
    // The editor still shows what was stored.
    let stored = dispatch_command(&state, "get_learner_profile", json!({})).await.unwrap();
    assert_eq!(stored["level"], "beginner");

    dispatch_command(&state, "update_learner_profile", json!({ "level": "expert" })).await.unwrap();
    assert_eq!(didactum_desktop_lib::steward::effective_profile(&state.db()).level, "expert", "a saved calibration yields to an edit");
    quiz(&state, &id, 10, &[]).await;
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(didactum_desktop_lib::steward::effective_profile(&state.db()).level, "expert");
    state.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}
