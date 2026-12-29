//! Connecting to a model server that is already running.

mod common;

use common::{recorder, Server};
use local_engine::{LocalEngineConfig, LocalEngineSupervisor};
use serde_json::json;

#[tokio::test]
async fn uses_a_running_server_to_load_and_download_models() {
    let root = tempfile::tempdir().unwrap();
    let server = Server::start().await;
    server.json("/health", json!({"status": "healthy"}));
    server.json(
        "/v1/models/status",
        json!({"models": [{"id": "tiny", "loaded": true}, {"id": "other", "loaded": false}]}),
    );
    server.json("/v1/models/tiny/load", json!({"status": "ok"}));
    server.json("/admin/api/hf/download", json!({"task": {"task_id": "t1"}}));
    server.json(
        "/admin/api/hf/tasks",
        json!({"tasks": [{"task_id": "t1", "repo_id": "org/model", "status": "completed"}]}),
    );
    let mut config = LocalEngineConfig::new(root.path().join("local-engine"), root.path().join("models"));
    // Users often paste the OpenAI-style URL.
    config.external_base_url = Some(format!("{}/v1/", server.url));
    config.external_api_key = Some("their-key".into());
    let supervisor = LocalEngineSupervisor::new(config);

    // Selecting a model works before anything has probed the server.
    let status = supervisor.set_active_model("tiny").await.unwrap();
    assert!(status.running && !status.loading, "{status:?}");
    assert_eq!(status.base_url, Some(server.url.clone()));
    assert_eq!(status.loaded_models, ["tiny"]);
    assert_eq!(status.active_model.as_deref(), Some("tiny"));
    assert_eq!(status.served_model_name.as_deref(), Some("tiny"));

    let (progress, events) = recorder();
    supervisor
        .download_model("org/model", progress)
        .await
        .unwrap();
    assert!(events.lock().unwrap().last().unwrap().done);

    supervisor.stop().await.unwrap();
    let heads = server.heads.lock().unwrap();
    for line in ["post /v1/models/tiny/load ", "post /admin/api/hf/download "] {
        let head = heads.iter().find(|h| h.starts_with(line)).expect(line);
        assert!(head.contains("authorization: bearer their-key"), "{head}");
    }
}

#[tokio::test]
async fn lazy_load_exposes_qwen4_and_updates_stale_active_model() {
    let root = tempfile::tempdir().unwrap();
    let server = Server::start().await;
    server.json("/health", json!({"status": "healthy"}));
    server.json(
        "/v1/models/status",
        json!({
            "models": [
                {"id": "helper-ocr", "loaded": false, "is_helper": true},
                {"id": "other-custom", "loaded": false},
                {"id": "Qwen4-35B-A3B-oQ4e-mtp", "loaded": false}
            ]
        }),
    );
    let mut config = LocalEngineConfig::new(root.path().join("local-engine"), root.path().join("models"));
    config.external_base_url = Some(server.url.clone());
    let supervisor = LocalEngineSupervisor::new(config);

    let status = supervisor.refresh_health().await;
    assert_eq!(
        status.loaded_models,
        ["other-custom", "Qwen4-35B-A3B-oQ4e-mtp"]
    );
    // Preference order selects Qwen4/Inkling over generic models.
    assert_eq!(
        status.active_model.as_deref(),
        Some("Qwen4-35B-A3B-oQ4e-mtp")
    );

    // Server switches to Inkling; stale active_model updates automatically.
    server.json(
        "/v1/models/status",
        json!({"models": [{"id": "Inkling-2-Mini-oQ4e-mtp", "loaded": true}]}),
    );
    let status = supervisor.refresh_health().await;
    assert_eq!(
        status.active_model.as_deref(),
        Some("Inkling-2-Mini-oQ4e-mtp")
    );
}

#[tokio::test]
async fn late_rediscovery_picks_up_server_started_after_launch() {
    let root = tempfile::tempdir().unwrap();
    let mut config = LocalEngineConfig::new(root.path().join("local-engine"), root.path().join("models"));
    config.auto_discover = true;

    let server = Server::start().await;
    server.json(
        "/health",
        json!({"status": "healthy", "default_model": "Qwen4-35B-A3B-oQ4e-mtp"}),
    );
    server.json(
        "/v1/models/status",
        json!({"models": [{"id": "Qwen4-35B-A3B-oQ4e-mtp", "loaded": true}]}),
    );

    let supervisor = LocalEngineSupervisor::new(config).with_discovery_candidates(vec![
        local_engine::DiscoveryCandidate {
            base_url: server.url.clone(),
            api_keys: Vec::new(),
            source: "late server".to_string(),
        },
    ]);

    let status = supervisor.refresh_health().await;
    assert!(status.running);
    assert_eq!(status.base_url.as_deref(), Some(server.url.as_str()));
    assert_eq!(
        status.active_model.as_deref(),
        Some("Qwen4-35B-A3B-oQ4e-mtp")
    );
}

#[tokio::test]
async fn overlapping_health_refreshes_share_one_probe() {
    let root = tempfile::tempdir().unwrap();
    let server = Server::start().await;
    server.json("/health", json!({"status": "healthy"}));
    let mut config = LocalEngineConfig::new(root.path().join("local-engine"), root.path().join("models"));
    config.external_base_url = Some(server.url.clone());
    let supervisor = LocalEngineSupervisor::new(config);

    let (a, b, c, d) = tokio::join!(
        supervisor.refresh_health(),
        supervisor.refresh_health(),
        supervisor.refresh_health(),
        supervisor.refresh_health(),
    );
    assert!([a, b, c, d].iter().all(|status| status.running));
    let heads = server.heads.lock().unwrap();
    let probes = heads.iter().filter(|h| h.starts_with("get /health ")).count();
    assert_eq!(probes, 1);
}
