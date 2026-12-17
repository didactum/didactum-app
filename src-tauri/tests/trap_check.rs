//! Trap Check over the command layer: a lesson sees only its own open traps, and resolving closes one.

use std::sync::Arc;

use didactum_desktop_lib::commands::dispatch_command;
use didactum_desktop_lib::state::{AppState, AppStateConfig};
use didactum_desktop_lib::tutor_host::AppTutorHost;
use protocol::{Difficulty, ExplainerKind};
use serde_json::json;
use tutor::{CreateExplainerRequest, TutorHost};

#[tokio::test]
async fn trap_check_commands_scope_to_the_lesson_and_resolve() {
    let dir = std::env::temp_dir().join(format!("didactum-trap-check-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("temp dir");
    let state = Arc::new(
        AppState::init(AppStateConfig {
            data_dir: dir.clone(),
            extra_app_origins: Vec::new(),
            external_omlx_url: Some("http://127.0.0.1:9".to_string()),
            external_omlx_api_key: None,
            omlx_binary_override: None,
        })
        .await
        .expect("init state"),
    );
    let host = AppTutorHost::new(Arc::clone(&state));
    let mut ids = Vec::new();
    for slug in ["gravity", "optics"] {
        let created = host
            .create_explainer(CreateExplainerRequest {
                title: slug.into(),
                slug: slug.into(),
                kind: ExplainerKind::Explainer,
                difficulty: Difficulty::Introductory,
                summary: "s".into(),
                subject_name: None,
                topic_name: None,
                tags: Vec::new(),
                html: "<!doctype html><html><body>v1</body></html>".into(),
                version_note: "first".into(),
            })
            .await
            .expect("create");
        state
            .db()
            .record_misconception(&created.explainer_id, slug, "wrong", "right")
            .expect("record");
        ids.push(created.explainer_id);
    }

    let scoped = json!({ "explainerId": ids[0] });
    let exam = dispatch_command(&state, "forge_trap_exam", scoped.clone())
        .await
        .expect("forge");
    assert_eq!(exam.as_array().map(Vec::len), Some(1));
    let id = exam[0]["misconceptionId"].clone();
    dispatch_command(&state, "resolve_misconception", json!({ "id": id }))
        .await
        .expect("resolve");
    let open = dispatch_command(&state, "list_open_misconceptions", scoped)
        .await
        .expect("list");
    assert_eq!(open, json!([]));
    let all = dispatch_command(&state, "list_open_misconceptions", json!({}))
        .await
        .expect("list all");
    assert_eq!(all.as_array().map(Vec::len), Some(1));

    // The practice exam reads quizzes out of the stored lesson files.
    host.create_explainer(CreateExplainerRequest {
        title: "tides".into(),
        slug: "tides".into(),
        kind: ExplainerKind::Quiz,
        difficulty: Difficulty::Introductory,
        summary: "s".into(),
        subject_name: None,
        topic_name: None,
        tags: Vec::new(),
        html: r#"<!doctype html><html><body><didactum-quiz><script type="application/json">[{"q":"What raises tides?","options":["Moon","Wind"],"answer":0}]</script></didactum-quiz></body></html>"#.into(),
        version_note: "first".into(),
    })
    .await
    .expect("create quiz");
    let paper = dispatch_command(&state, "forge_subject_exam", json!({ "seed": 1 }))
        .await
        .expect("forge exam");
    let asked = paper.as_array().expect("questions");
    let tides = asked.iter().find(|q| q["prompt"] == "What raises tides?").expect("stored quiz asked");
    let graded = dispatch_command(
        &state,
        "submit_subject_exam",
        json!({ "answers": [{ "id": tides["id"], "choice": "Moon" }] }),
    )
    .await
    .expect("submit exam");
    assert_eq!((&graded["correct"], &graded["total"]), (&json!(1), &json!(1)));

    let _ = std::fs::remove_dir_all(&dir);
}
