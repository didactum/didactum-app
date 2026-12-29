//! Trap Check over the command layer: a lesson sees only its own open traps, and resolving closes one.

use std::sync::Arc;

use didactum_desktop_lib::commands::dispatch_command;
use didactum_desktop_lib::state::{AppState, AppStateConfig};
use didactum_desktop_lib::tutor_host::AppTutorHost;
use protocol::{Difficulty, ExplainerKind};
use serde_json::json;
use tutor::{
    CreateExplainerRequest, LogMasteryRequest, MisconceptionNote, TutorHost,
};

#[tokio::test]
async fn trap_check_commands_scope_to_the_lesson_and_resolve() {
    let dir = std::env::temp_dir().join(format!("didactum-trap-check-{}", std::process::id()));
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

    // Solve trap misses via explainer_action persist into misconceptions and surface in Trap Check.
    let trap_payload = json!({
        "explainerId": ids[1],
        "name": "quiz_submit",
        "payload": {
            "correctCount": 0,
            "totalCount": 1,
            "missedConcepts": ["binomial expansion"],
            "traps": [{
                "concept": "binomial expansion",
                "wrongBelief": "x^2 + 9",
                "correction": "Try x = 1: (1+3)^2 = 16, not 10."
            }]
        }
    });
    dispatch_command(&state, "explainer_action", trap_payload.clone())
        .await
        .expect("first trap miss");
    let second = dispatch_command(&state, "explainer_action", trap_payload)
        .await
        .expect("recurring trap miss");
    assert_eq!(second["result"]["recordedTraps"][0]["hits"], 2);

    let traps_open = dispatch_command(&state, "list_open_misconceptions", json!({ "explainerId": ids[1] }))
        .await
        .expect("list solve traps");
    let binomial = traps_open
        .as_array()
        .expect("array")
        .iter()
        .find(|m| m["concept"] == "binomial expansion")
        .expect("persisted solve trap");
    assert_eq!(binomial["hits"], 2);
    assert_eq!(binomial["wrongBelief"], "x^2 + 9");

    let trap_exam = dispatch_command(&state, "forge_trap_exam", json!({ "explainerId": ids[1], "seed": 1 }))
        .await
        .expect("forge trap exam");
    let trap_q = trap_exam
        .as_array()
        .expect("exam array")
        .iter()
        .find(|q| q["concept"] == "binomial expansion")
        .expect("solve trap in Trap Check");
    assert!(trap_q["options"]
        .as_array()
        .expect("opts")
        .iter()
        .any(|o| o["text"] == "x^2 + 9" && o["isTrap"] == true));

    // TutorHost::log_mastery records misconceptions, surfaces IDs in list_library_outline, and clears repaired ones.
    let logged = host
        .log_mastery(LogMasteryRequest {
            explainer_id: ids[0].clone(),
            mastery_score: 0.45,
            notes: None,
            missed_concepts: vec![],
            misconceptions: vec![MisconceptionNote {
                concept: "Free fall".into(),
                wrong_belief: "Heavy falls faster".into(),
                correction: "All objects share g in vacuum".into(),
            }],
            resolved_misconceptions: vec![],
        })
        .await
        .expect("log misconception");
    assert_eq!(logged.misconceptions_recorded, 1);
    assert_eq!(logged.misconceptions_resolved, 0);

    let outline = host.list_library_outline().await.expect("outline");
    let open_m = outline
        .active_misconceptions
        .iter()
        .find(|m| m.concept == "Free fall")
        .expect("open misconception in outline");
    assert!(!open_m.id.is_empty());

    let repaired = host
        .log_mastery(LogMasteryRequest {
            explainer_id: ids[0].clone(),
            mastery_score: 0.9,
            notes: None,
            missed_concepts: vec![],
            misconceptions: vec![],
            resolved_misconceptions: vec![open_m.id.clone()],
        })
        .await
        .expect("resolve via log_mastery");
    assert_eq!(repaired.misconceptions_resolved, 1);
    assert_eq!(
        state.db().list_open_misconceptions(Some(&ids[0])).expect("open").len(),
        0
    );
    assert!(
        (state.db().get_explainer(&ids[0]).expect("explainer").summary.mastery_score - 0.9).abs()
            < 1e-6
    );

    let _ = std::fs::remove_dir_all(&dir);
}
