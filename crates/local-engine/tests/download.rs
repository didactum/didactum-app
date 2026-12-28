//! Direct Hugging Face downloads against a loopback endpoint.

mod common;

use common::{recorder, Route, Server};
use local_engine::{LocalEngineConfig, LocalEngineError, LocalEngineSupervisor};
use serde_json::json;

const WEIGHTS: &[u8] = b"weights-one-0123456789";
const WEIGHTS_SHA256: &str = "5353dcfa1050460149bd88cdf1eb796a122f732e8174408a67007e2309d17306";

fn repository(server: &Server) {
    let config = br#"{"model_type":"inkling2_loop"}"#;
    server.json(
        "/api/models/org/model/revision/main",
        json!({"sha": "abc123"}),
    );
    server.json(
        "/api/models/org/model/tree/abc123?recursive=true",
        json!([
            {"type": "file", "path": ".gitattributes", "size": 4},
            {"type": "file", "path": "config.json", "size": config.len()},
            {"type": "file", "path": "model.safetensors", "size": 134,
             "lfs": {"oid": WEIGHTS_SHA256, "size": WEIGHTS.len()}},
        ]),
    );
    // Hugging Face redirects small files with a relative location.
    server.put(
        "/org/model/resolve/abc123/config.json",
        Route::Redirect("/cache/config".into()),
    );
    server.put("/cache/config", Route::Body(config.to_vec()));
}

#[tokio::test]
async fn downloads_resume_are_verified_and_appear_only_when_complete() {
    let root = tempfile::tempdir().unwrap();
    let models = root.path().join("models");
    let server = Server::start().await;
    repository(&server);
    let weights_path = "/org/model/resolve/abc123/model.safetensors";
    let supervisor = LocalEngineSupervisor::new(LocalEngineConfig::new(root.path().join("omlx"), &models))
        .with_hf_endpoint(&server.url);
    let finished = models.join("org/model");

    // Corrupt content is rejected and never becomes a model.
    server.put(weights_path, Route::Body(vec![b'x'; WEIGHTS.len()]));
    let (progress, _) = recorder();
    let result = supervisor.download_model("org/model", progress).await;
    assert!(matches!(result, Err(LocalEngineError::Integrity(_))), "{result:?}");
    assert!(!finished.exists());

    // An interrupted transfer resumes where it stopped.
    let part = models.join(".downloads/org--model/model.safetensors.part");
    std::fs::write(&part, &WEIGHTS[..8]).unwrap();
    server.put(weights_path, Route::Body(WEIGHTS.to_vec()));
    let (progress, events) = recorder();
    supervisor
        .download_model("org/model", progress)
        .await
        .unwrap();

    assert_eq!(
        std::fs::read(finished.join("model.safetensors")).unwrap(),
        WEIGHTS
    );
    assert!(finished.join("config.json").is_file());
    assert!(!finished.join(".gitattributes").exists() && !finished.join(".revision").exists());
    assert!(server
        .requests
        .lock()
        .unwrap()
        .contains(&format!("{weights_path} bytes=8-")));
    assert!(events.lock().unwrap().last().unwrap().done);

    let (progress, _) = recorder();
    let escape = supervisor.download_model("../escape", progress).await;
    assert!(matches!(escape, Err(LocalEngineError::InvalidInput(_))));
}
