use didactum_desktop_lib::state::{AppState, AppStateConfig};
use tutor::CancelToken;

#[tokio::test]
async fn finishing_older_turn_never_evicts_newer_turns_token() {
    let dir = std::env::temp_dir().join(format!("didactum-active-turns-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("temp dir");
    let state = AppState::init(AppStateConfig {
        data_dir: dir.clone(),
        extra_app_origins: Vec::new(),
        external_server_url: Some("http://127.0.0.1:9".to_string()),
        external_server_api_key: None,
        local_engine_binary_override: None,
    })
    .await
    .expect("init state");

    let turn_a = CancelToken::new();
    state.register_turn("conv", &turn_a);
    let turn_b = CancelToken::new();
    state.register_turn("conv", &turn_b);
    assert!(turn_a.is_cancelled(), "replacing a turn cancels the old one");

    // Turn A winds down after Turn B started: B must stay registered and cancellable.
    state.finish_turn("conv", &turn_a);
    assert!(state.is_generating());
    assert!(state.active_turns.lock().unwrap().get("conv").is_some_and(|t| t.same_as(&turn_b)));

    state.finish_turn("conv", &turn_b);
    assert!(!state.is_generating());
    let _ = std::fs::remove_dir_all(&dir);
}
