//! A wedged or stalled engine never holds a learner up.

mod common;

use std::time::{Duration, Instant};

use common::{recorder, Route, Server};
use local_engine::{LocalEngineConfig, LocalEngineError, LocalEngineSupervisor};
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

const WEIGHTS: &[u8] = b"weights-one-0123456789";
const WEIGHTS_SHA256: &str = "5353dcfa1050460149bd88cdf1eb796a122f732e8174408a67007e2309d17306";

#[tokio::test]
async fn a_stalled_server_download_is_cancelled_and_resumed_directly() {
    let root = tempfile::tempdir().unwrap();
    let models = root.path().join("models");
    let server = Server::start().await;
    server.json("/health", json!({"status": "healthy"}));
    server.json("/admin/api/hf/download", json!({"task": {"task_id": "t1"}}));
    server.json(
        "/admin/api/hf/tasks",
        json!({"tasks": [{"task_id": "t1", "repo_id": "org/model", "status": "downloading",
                          "downloaded_size": 8, "total_size": 22, "progress": 36.0}]}),
    );
    server.json("/admin/api/hf/cancel/t1", json!({"success": true}));
    server.json("/api/models/org/model/revision/main", json!({"sha": "abc123"}));
    let config = br#"{"model_type":"inkling2_loop"}"#;
    server.json(
        "/api/models/org/model/tree/abc123?recursive=true",
        json!([
            {"type": "file", "path": "config.json", "size": config.len()},
            {"type": "file", "path": "model.safetensors", "size": 134,
             "lfs": {"oid": WEIGHTS_SHA256, "size": WEIGHTS.len()}},
        ]),
    );
    server.put("/org/model/resolve/abc123/config.json", Route::Body(config.to_vec()));
    server.put("/org/model/resolve/abc123/model.safetensors", Route::Body(WEIGHTS.to_vec()));
    // Bytes an earlier direct attempt left behind.
    let staging = models.join(".downloads/org--model");
    std::fs::create_dir_all(&staging).unwrap();
    std::fs::write(staging.join(".revision"), "abc123").unwrap();
    std::fs::write(staging.join("model.safetensors.part"), &WEIGHTS[..8]).unwrap();
    // And the unfinished folder the server was writing.
    std::fs::create_dir_all(models.join("org/model")).unwrap();
    std::fs::write(models.join("org/model/partial"), "x").unwrap();

    let mut local_engine = LocalEngineConfig::new(root.path().join("local-engine"), &models);
    local_engine.external_base_url = Some(server.url.clone());
    let supervisor = LocalEngineSupervisor::new(local_engine)
        .with_hf_endpoint(&server.url)
        .with_deadlines(Duration::from_secs(8), Duration::from_millis(1500));

    let (progress, events) = recorder();
    tokio::time::timeout(
        Duration::from_secs(20),
        supervisor.download_model("org/model", progress),
    )
    .await
    .expect("a stalled task is given up on")
    .unwrap();

    assert_eq!(std::fs::read(models.join("org/model/model.safetensors")).unwrap(), WEIGHTS);
    assert!(events.lock().unwrap().last().unwrap().done);
    let requests = server.requests.lock().unwrap();
    assert!(requests.iter().any(|r| r == "/admin/api/hf/cancel/t1"), "{requests:?}");
    assert!(requests.iter().any(|r| r.ends_with("model.safetensors bytes=8-")), "{requests:?}");
}

#[tokio::test]
async fn cancelling_a_download_the_server_already_had_stops_its_task() {
    let root = tempfile::tempdir().unwrap();
    let server = Server::start().await;
    // Joined by repository: the server never says which task it is.
    server.put(
        "/admin/api/hf/download",
        Route::Status("400 Bad Request", br#"{"detail":"already in progress"}"#.to_vec()),
    );
    let tasks = |status: &str| {
        json!({"tasks": [
            {"task_id": "t9", "repo_id": "org/model", "status": status},
            {"task_id": "t2", "repo_id": "org/other", "status": "downloading"},
        ]})
    };
    server.json("/admin/api/hf/tasks", tasks("downloading"));
    server.json("/admin/api/hf/cancel/t9", json!({"success": true}));
    let mut config = LocalEngineConfig::new(root.path().join("local-engine"), root.path().join("models"));
    config.external_base_url = Some(server.url.clone());
    let supervisor = LocalEngineSupervisor::new(config);

    let (progress, _) = recorder();
    let downloader = supervisor.clone();
    let download = tokio::spawn(async move { downloader.download_model("org/model", progress).await });
    // Before the first poll would have found the task.
    while !server.requests.lock().unwrap().iter().any(|r| r == "/admin/api/hf/download") {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(supervisor.cancel_download(Some("org/model")));
    let outcome = download.await.unwrap();
    assert!(matches!(outcome, Err(LocalEngineError::Cancelled(_))), "{outcome:?}");
    let requests = server.requests.lock().unwrap().clone();
    assert!(requests.iter().any(|r| r == "/admin/api/hf/cancel/t9"), "{requests:?}");

    // Cancelled on the server itself is a cancellation too, not a failure.
    server.json("/admin/api/hf/tasks", tasks("cancelled"));
    let (progress, _) = recorder();
    let outcome = supervisor.download_model("org/model", progress).await;
    assert!(matches!(outcome, Err(LocalEngineError::Cancelled(_))), "{outcome:?}");
}

#[tokio::test]
async fn a_wedged_model_listing_does_not_stall_a_health_refresh() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        // Answers `/health`; every other request is held open forever.
        let mut held = Vec::new();
        while let Ok((mut stream, _)) = listener.accept().await {
            let mut buffer = [0u8; 4096];
            let n = stream.read(&mut buffer).await.unwrap_or(0);
            if buffer[..n].starts_with(b"GET /health ") {
                let _ = stream
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}")
                    .await;
            } else {
                held.push(stream);
            }
        }
    });
    let root = tempfile::tempdir().unwrap();
    let mut config = LocalEngineConfig::new(root.path().join("local-engine"), root.path().join("models"));
    config.external_base_url = Some(url);
    let supervisor = LocalEngineSupervisor::new(config)
        .with_deadlines(Duration::from_millis(600), Duration::from_secs(120));

    let started = Instant::now();
    let status = supervisor.refresh_health().await;
    assert!(started.elapsed() < Duration::from_secs(4), "{:?}", started.elapsed());
    assert!(status.running, "{status:?}");
}
