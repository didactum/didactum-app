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
    let supervisor = LocalEngineSupervisor::new(LocalEngineConfig::new(root.path().join("local-engine"), &models))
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

#[tokio::test]
async fn cancel_download_aborts_in_flight_transfer_and_delete_refuses_conflict() {
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let (stalled_tx, stalled_rx) = tokio::sync::oneshot::channel::<()>();
    let stalled_tx = Arc::new(Mutex::new(Some(stalled_tx)));

    let server_task = tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((mut stream, _)) = listener.accept().await {
            let mut buf = [0u8; 4096];
            let n = stream.read(&mut buf).await.unwrap_or(0);
            let head = String::from_utf8_lossy(&buf[..n]);
            let path = head.split_whitespace().nth(1).unwrap_or("");
            if path == "/api/models/org/slow-model/revision/main" {
                let body = r#"{"sha":"1234abcd"}"#;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(resp.as_bytes()).await;
                let _ = stream.shutdown().await;
            } else if path == "/api/models/org/slow-model/tree/1234abcd?recursive=true" {
                let body = r#"[{"type":"file","path":"config.json","size":16},{"type":"file","path":"model.safetensors","size":1048576}]"#;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(resp.as_bytes()).await;
                let _ = stream.shutdown().await;
            } else if path.ends_with("/config.json") {
                let body = r#"{"model":"test"}"#;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(resp.as_bytes()).await;
                let _ = stream.shutdown().await;
            } else {
                let resp = "HTTP/1.1 200 OK\r\nContent-Length: 1048576\r\n\r\nchunk";
                let _ = stream.write_all(resp.as_bytes()).await;
                let _ = stream.flush().await;
                if let Some(tx) = stalled_tx.lock().unwrap().take() {
                    let _ = tx.send(());
                }
                held.push(stream);
            }
        }
    });

    let root = tempfile::tempdir().unwrap();
    let models = root.path().join("models");
    let supervisor =
        LocalEngineSupervisor::new(LocalEngineConfig::new(root.path().join("local-engine"), &models))
            .with_hf_endpoint(&endpoint);

    let (progress, events) = recorder();
    let sup_clone = supervisor.clone();
    let dl_task = tokio::spawn(async move { sup_clone.download_model("org/slow-model", progress).await });

    tokio::time::timeout(Duration::from_secs(5), stalled_rx)
        .await
        .expect("server received weights request")
        .unwrap();

    // Deleting a downloading model or all models while downloading must fail with Conflict.
    assert!(matches!(
        supervisor.delete_model("org/slow-model").await,
        Err(LocalEngineError::Conflict(_))
    ));
    assert!(matches!(
        supervisor.delete_model("slow-model").await,
        Err(LocalEngineError::Conflict(_))
    ));
    assert!(matches!(
        supervisor.delete_all_models().await,
        Err(LocalEngineError::Conflict(_))
    ));

    // Cancelling a non-matching repo returns false; cancelling the active repo returns true.
    assert!(!supervisor.cancel_download(Some("other/repo")));
    assert!(!supervisor.cancel_download(Some("other/slow-model")));
    let t0 = Instant::now();
    assert!(supervisor.cancel_download(Some("ORG/SLOW-MODEL")));

    let result = tokio::time::timeout(Duration::from_secs(2), dl_task)
        .await
        .expect("download task aborts promptly")
        .unwrap();
    assert!(t0.elapsed() < Duration::from_secs(2));
    assert!(
        matches!(result, Err(LocalEngineError::Cancelled(_))),
        "expected Cancelled, got {result:?}"
    );
    assert!(!models.join(".downloads/org--slow-model").exists());

    let last = events.lock().unwrap().last().cloned().expect("cancelled event");
    assert_eq!(last.stage, "cancelled");
    assert!(last.done);
    assert!(last.error.is_none());

    // After cancellation finishes, cancel_download returns false.
    assert!(!supervisor.cancel_download(None));
    server_task.abort();
}

#[tokio::test]
async fn cancel_download_cleans_up_paused_staging_directory() {
    let root = tempfile::tempdir().unwrap();
    let models = root.path().join("models");
    let staging = models.join(".downloads/org--paused-model");
    std::fs::create_dir_all(&staging).unwrap();
    std::fs::write(staging.join(".revision"), "abc123").unwrap();
    std::fs::write(staging.join("model.safetensors.part"), vec![0u8; 4096]).unwrap();

    let supervisor =
        LocalEngineSupervisor::new(LocalEngineConfig::new(root.path().join("local-engine"), &models));

    // A non-matching repo id leaves the paused partial staging directory alone.
    assert!(!supervisor.cancel_download(Some("other/paused-model")));
    assert!(staging.exists());

    // Cancelling the paused repo cleans up its partial staging directory and returns true.
    assert!(supervisor.cancel_download(Some("ORG/PAUSED-MODEL")));
    assert!(!staging.exists());
    assert!(!models.join(".downloads").exists());

    // Once removed, a repeated cancel returns false.
    assert!(!supervisor.cancel_download(Some("org/paused-model")));

    // Wildcard cancel (None) also removes any lingering paused partial staging directories.
    let other_staging = models.join(".downloads/org--another-model");
    std::fs::create_dir_all(&other_staging).unwrap();
    std::fs::write(other_staging.join("model.safetensors.part"), b"partial").unwrap();
    assert!(supervisor.cancel_download(None));
    assert!(!other_staging.exists());
    assert!(!supervisor.cancel_download(None));
}

#[tokio::test]
async fn delete_active_model_stops_managed_server_first_and_clears_active_model() {
    use common::script;
    use std::time::Duration;

    const MOCK_DADE: &str = r#"#!/usr/bin/env python3
import http.server, json, os, socketserver, sys, threading

expiry = threading.Timer(60, os._exit, [3])
expiry.daemon = True
expiry.start()

argv = sys.argv[1:]
flags = {a: b for a, b in zip(argv, argv[1:]) if a.startswith("--")}
host, port = flags["--host"], int(flags["--port"])
key = os.environ["DADE_API_KEY"]

class Handler(http.server.BaseHTTPRequestHandler):
    def reply(self, status, body):
        data = json.dumps(body).encode()
        self.send_response(status)
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def do_GET(self):
        if self.path == "/health":
            self.reply(200, {"status": "ok"})
        elif self.headers.get("Authorization") != "Bearer " + key:
            self.reply(401, {})
        elif self.path == "/v1/models/status":
            self.reply(200, {"models": [
                {"id": "ActiveModel", "loaded": True}, {"id": "IdleModel", "loaded": False}]})
        else:
            self.reply(404, {})

class Server(socketserver.ThreadingMixIn, socketserver.TCPServer):
    daemon_threads = True

Server((host, port), Handler).serve_forever()
"#;

    let root = tempfile::tempdir().unwrap();
    let base = root.path().join("base");
    let models = root.path().join("models");
    for name in ["org/ActiveModel", "org/IdleModel"] {
        let model_dir = models.join(name);
        std::fs::create_dir_all(&model_dir).unwrap();
        std::fs::write(model_dir.join("config.json"), br#"{"model_type":"qwen3"}"#).unwrap();
        std::fs::write(model_dir.join("model.safetensors"), vec![1u8; 200]).unwrap();
    }

    let binary = root.path().join("mock-dade");
    script(&binary, MOCK_DADE);

    let mut config = LocalEngineConfig::new(&base, &models);
    config.port = 0;
    config.binary_override = Some(binary);
    let supervisor = LocalEngineSupervisor::new(config)
        .with_timeouts(Duration::from_secs(30), Duration::from_millis(500));

    let status = supervisor.start().await.unwrap();
    assert!(status.running, "{status:?}");
    let status = supervisor.refresh_health().await;
    assert!(status.running, "{status:?}");
    assert_eq!(status.loaded_models, ["ActiveModel"]);

    // An id that names nothing here never costs the learner the running engine.
    let pids = supervisor.process_ids();
    for bad in ["../ActiveModel", "ActiveModel/", "other-org/ActiveModel", "Missing"] {
        let refused = supervisor.delete_model(bad).await;
        assert!(
            matches!(refused, Err(LocalEngineError::InvalidInput(_) | LocalEngineError::NotFound(_))),
            "{bad}: {refused:?}"
        );
        assert_eq!(supervisor.process_ids(), pids, "{bad} stopped the engine");
    }
    assert_eq!(supervisor.status().active_model.as_deref(), Some("ActiveModel"));

    // Another model goes without a stop, and stays gone though this engine cannot rescan.
    supervisor.delete_model("org/IdleModel").await.unwrap();
    assert_eq!(supervisor.process_ids(), pids);
    assert_eq!(supervisor.server_models(), ["ActiveModel"]);
    supervisor.refresh_health().await;
    assert_eq!(supervisor.server_models(), ["ActiveModel"]);

    // Delete the currently served model: server must stop cleanly and active_model must clear.
    let report = supervisor.delete_model("ActiveModel").await.unwrap();
    assert_eq!(report.removed_count, 1);
    assert!(report.reclaimed_bytes >= 200);
    let after = supervisor.status();
    assert!(!after.running, "managed server must be stopped: {after:?}");
    assert!(after.active_model.is_none(), "active_model must be cleared: {after:?}");
    assert!(!models.join("org/ActiveModel").exists());
    assert!(!models.join("org").exists());
}
