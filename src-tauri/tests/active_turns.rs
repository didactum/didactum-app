use std::sync::Arc;

use didactum_desktop_lib::commands::dispatch_command;
use didactum_desktop_lib::state::{ActiveTurn, AppState, AppStateConfig};
use serde_json::json;
use tutor::CancelToken;

#[tokio::test]
async fn finishing_older_turn_never_evicts_newer_turns_token() {
    let dir = std::env::temp_dir().join(format!("didactum-active-turns-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("temp dir");
    let state = Arc::new(AppState::init(AppStateConfig {
        data_dir: dir.clone(),
        extra_app_origins: Vec::new(),
        external_server_url: Some("http://127.0.0.1:9".to_string()),
        external_server_api_key: None,
        local_engine_binary_override: None,
    })
    .await
    .expect("init state"));

    let turn_a = CancelToken::new();
    state.register_turn("conv", ActiveTurn::new("turn-1", turn_a.clone()));
    let turn_b = CancelToken::new();
    state.register_turn("conv", ActiveTurn::new("turn-2", turn_b.clone()));
    assert!(turn_a.is_cancelled(), "replacing a turn cancels the old one");

    // Turn A winds down after Turn B started: B must stay registered and cancellable.
    state.finish_turn("conv", &turn_a);
    assert!(state.is_generating());
    assert!(state.active_turns.lock().unwrap().get("conv").is_some_and(|t| t.cancel.same_as(&turn_b)));

    // Nor does a Stop meant for A end B.
    let stop = |turn: Option<&str>| dispatch_command(&state, "stop_chat_generation", json!({ "conversationId": "conv", "turnId": turn }));
    assert_eq!(stop(Some("turn-1")).await.unwrap()["stopped"], false);
    assert!(!turn_b.is_cancelled() && state.has_active_turn("conv"));
    assert_eq!(stop(Some("turn-2")).await.unwrap()["stopped"], true);
    assert!(turn_b.is_cancelled() && !state.has_active_turn("conv"));

    // An older page does not say which turn it means.
    let turn_c = CancelToken::new();
    state.register_turn("conv", ActiveTurn::new("turn-3", turn_c.clone()));
    assert_eq!(stop(None).await.unwrap()["stopped"], true);
    assert!(turn_c.is_cancelled());

    let turn_d = CancelToken::new();
    state.register_turn("conv", ActiveTurn::new("turn-4", turn_d.clone()));
    state.finish_turn("conv", &turn_d);
    assert!(!state.is_generating());
    let _ = std::fs::remove_dir_all(&dir);
}
