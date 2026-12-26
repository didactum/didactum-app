//! The supervisor driving a stub `dade-server` through the real watchdog.

mod common;

use std::path::Path;
use std::time::Duration;

use common::{recorder, script, Route, Server};
use omlx::{EngineKind, OmlxConfig, OmlxSupervisor};
use serde_json::{json, Value};

/// Both engines in one file, told apart by the command line. `/health` says loading until
/// `<base>/ready` exists. `MODE` is `managed`; `open`, whose model status ignores the key;
/// or `nostatus`, which checks the key but has no model status.
const STUB: &str = r#"#!/usr/bin/env python3
import http.server, json, os, socketserver, sys, threading

expiry = threading.Timer(90, os._exit, [3])
expiry.daemon = True
expiry.start()

MODE = "@MODE@"
base = "@BASE@"
argv = sys.argv[1:]
omlx = argv[:1] == ["serve"]
if argv == ["serve", "--help"]:
    sys.exit(0)
flags = {a: b for a, b in zip(argv, argv[1:]) if a.startswith("--")}
key = os.environ["OMLX_API_KEY" if omlx else "DADE_API_KEY"]
loaded = set()

def log(line):
    with open(os.path.join(base, "calls.log"), "a") as f:
        f.write(line + "\n")

log("start " + ("omlx" if omlx else "dade"))
if not omlx:
    with open(os.path.join(base, "dade.pid"), "w") as f:
        f.write(str(os.getpid()))

class Handler(http.server.BaseHTTPRequestHandler):
    def reply(self, status, body):
        data = json.dumps(body).encode()
        self.send_response(status)
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def allowed(self):
        return self.headers.get("Authorization") == "Bearer " + key

    def do_GET(self):
        mode = "managed" if omlx else MODE
        status = self.path == "/v1/models/status"
        if self.path == "/health":
            if omlx or mode != "managed" or os.path.exists(os.path.join(base, "ready")):
                self.reply(200, {"status": "ok", "loaded_model": None})
            else:
                self.reply(503, {"status": "loading"})
        elif not self.allowed() and not (status and mode == "open"):
            self.reply(401, {})
        elif status and mode != "nostatus":
            ids = ["Qwen3-4B", "gemma-4-12b"]
            self.reply(200, {"models": [{"id": i, "loaded": i in loaded} for i in ids]})
        else:
            self.reply(404, {})

    def do_POST(self):
        if not self.allowed():
            return self.reply(401, {})
        log(("omlx " if omlx else "dade ") + self.path)
        parts = self.path.split("/")
        if parts[-1] == "load":
            loaded.add(parts[-2])
        elif parts[-1] == "unload":
            loaded.discard(parts[-2])
        self.reply(200, {})

class Server(socketserver.ThreadingMixIn, socketserver.TCPServer):
    daemon_threads = True

server = Server(("127.0.0.1", int(flags["--port"])), Handler)
with open(os.path.join(base, "stub.tmp"), "w") as f:
    json.dump({"pid": os.getpid(), "args": argv}, f)
os.rename(os.path.join(base, "stub.tmp"), os.path.join(base, "stub.json"))
server.serve_forever()
"#;

fn model(root: &Path, name: &str, model_type: &str) {
    let dir = root.join("models").join(name);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("config.json"),
        json!({ "model_type": model_type }).to_string(),
    )
    .unwrap();
    std::fs::write(dir.join("model.safetensors"), b"stub").unwrap();
}

fn supervisor(root: &Path, mode: &str) -> OmlxSupervisor {
    model(root, "Qwen3-4B", "qwen3");
    model(root, "gemma-4-12b", "gemma4");
    std::fs::create_dir_all(root.join("base")).unwrap();
    let body = STUB
        .replace("@MODE@", mode)
        .replace("@BASE@", &root.join("base").display().to_string());
    let (omlx, dade) = (root.join("stub-omlx"), root.join("dade-server"));
    script(&omlx, &body);
    script(&dade, &body);
    let mut config = OmlxConfig::new(root.join("base"), root.join("models"));
    config.port = 0;
    config.binary_override = Some(omlx);
    OmlxSupervisor::new(config)
        .with_dade_binary(dade)
        .with_engine_preference(None)
        .with_timeouts(Duration::from_secs(30), Duration::from_millis(500))
}

fn calls(root: &Path) -> Vec<String> {
    std::fs::read_to_string(root.join("base/calls.log"))
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect()
}

fn dade_pid(root: &Path) -> u32 {
    let pid = std::fs::read_to_string(root.join("base/dade.pid")).unwrap();
    pid.parse().unwrap()
}

fn args(root: &Path) -> Vec<String> {
    let report: Value =
        serde_json::from_slice(&std::fs::read(root.join("base/stub.json")).unwrap()).unwrap();
    serde_json::from_value(report["args"].clone()).unwrap()
}

#[allow(unsafe_code)]
fn alive(pid: u32) -> bool {
    // SAFETY: signal 0 only tests for existence.
    unsafe { libc::kill(pid as i32, 0) == 0 }
}

#[tokio::test]
async fn dade_runs_from_loading_through_load_and_unload_to_stopped() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let supervisor = supervisor(root, "managed");
    supervisor.restore_active_model(Some("Qwen3-4B".into()));

    let status = supervisor.start().await.unwrap();
    assert!(status.running && status.loading, "{status:?}");
    assert_eq!(status.install_source.as_deref(), Some("override"));
    assert_eq!(status.omlx_version, None);
    assert_eq!(supervisor.running_engine(), Some(EngineKind::Dade));
    assert!(args(root).contains(&"--no-load".to_string()));

    std::fs::write(root.join("base/ready"), "").unwrap();
    let status = supervisor.refresh_health().await;
    assert!(!status.loading && status.last_error.is_none(), "{status:?}");
    assert_eq!(supervisor.server_models(), ["Qwen3-4B", "gemma-4-12b"]);

    let status = supervisor.set_active_model("Qwen3-4B").await.unwrap();
    assert_eq!(status.active_model.as_deref(), Some("Qwen3-4B"));
    assert_eq!(status.loaded_models, ["Qwen3-4B"]);
    supervisor.reclaim_memory("some-other-model").await;
    assert_eq!(
        calls(root),
        [
            "start dade",
            // With nothing loaded every listed model is swapped out first, as with oMLX.
            "dade /v1/models/gemma-4-12b/unload",
            "dade /v1/models/Qwen3-4B/load",
            "dade /v1/models/Qwen3-4B/unload"
        ]
    );

    let (watchdog, server) = supervisor.process_ids().unwrap();
    supervisor.stop().await.unwrap();
    assert!(!alive(watchdog) && !alive(server));
    assert_eq!(supervisor.running_engine(), None);
}

#[tokio::test]
async fn switching_to_a_model_dade_cannot_serve_moves_to_omlx_and_back() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::create_dir_all(root.join("base")).unwrap();
    std::fs::write(root.join("base/ready"), "").unwrap();
    let supervisor = supervisor(root, "managed");

    supervisor.set_active_model("Qwen3-4B").await.unwrap();
    assert_eq!(supervisor.running_engine(), Some(EngineKind::Dade));
    supervisor.set_active_model("gemma-4-12b").await.unwrap();
    assert_eq!(supervisor.running_engine(), Some(EngineKind::Omlx));
    assert_eq!(args(root)[..2], ["serve", "--headless"]);
    supervisor.set_active_model("Qwen3-4B").await.unwrap();
    assert_eq!(supervisor.running_engine(), Some(EngineKind::Dade));
    supervisor.stop().await.unwrap();
}

async fn falls_back_to_omlx(mode: &str) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let supervisor = supervisor(root, mode);
    supervisor.restore_active_model(Some("Qwen3-4B".into()));

    let status = supervisor.start().await.unwrap();
    assert!(status.running && status.last_error.is_none(), "{status:?}");
    assert_eq!(supervisor.running_engine(), Some(EngineKind::Omlx));
    assert_eq!(calls(root), ["start dade", "start omlx"]);
    assert!(
        !alive(dade_pid(root)),
        "the rejected server is still running"
    );

    // It is not tried again.
    supervisor.stop().await.unwrap();
    supervisor.start().await.unwrap();
    assert_eq!(calls(root), ["start dade", "start omlx", "start omlx"]);
    supervisor.stop().await.unwrap();
}

#[tokio::test]
async fn a_build_that_lists_models_without_the_key_falls_back_to_omlx() {
    falls_back_to_omlx("open").await;
}

#[tokio::test]
async fn a_build_without_model_status_falls_back_to_omlx() {
    falls_back_to_omlx("nostatus").await;
}

#[tokio::test]
async fn status_reports_the_dade_server_that_is_running() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let supervisor = supervisor(root, "managed");
    std::fs::write(root.join("base/ready"), "").unwrap();
    supervisor.set_active_model("Qwen3-4B").await.unwrap();

    // The model on disk changes under the server, so routing would now choose oMLX.
    model(root, "Qwen3-4B", "gemma4");
    let status = supervisor.status();
    let binary = root.join("dade-server").display().to_string();
    assert_eq!(status.binary_path, Some(binary), "{status:?}");
    supervisor.stop().await.unwrap();
}

#[tokio::test]
async fn downloading_a_qwen4_model_leaves_dade_running() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let hub = Server::start().await;
    let config = br#"{"model_type":"qwen4"}"#;
    hub.json(
        "/api/models/org/Qwen4-4B/revision/main",
        json!({ "sha": "abc123" }),
    );
    hub.json(
        "/api/models/org/Qwen4-4B/tree/abc123?recursive=true",
        json!([
            {"type": "file", "path": "config.json", "size": config.len()},
            {"type": "file", "path": "model.safetensors", "size": 4},
        ]),
    );
    for (file, body) in [("config.json", &config[..]), ("model.safetensors", b"stub")] {
        let path = format!("/org/Qwen4-4B/resolve/abc123/{file}");
        hub.put(&path, Route::Body(body.to_vec()));
    }
    let supervisor = supervisor(root, "managed").with_hf_endpoint(&hub.url);
    std::fs::write(root.join("base/ready"), "").unwrap();
    supervisor.set_active_model("Qwen3-4B").await.unwrap();
    let before = supervisor.process_ids();

    let (progress, _) = recorder();
    supervisor
        .download_model("org/Qwen4-4B", progress)
        .await
        .unwrap();

    assert!(root.join("models/org/Qwen4-4B/config.json").is_file());
    assert_eq!(supervisor.process_ids(), before);
    assert_eq!(supervisor.running_engine(), Some(EngineKind::Dade));
    supervisor.stop().await.unwrap();
}
