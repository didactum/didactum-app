//! The supervisor driving a stub `oxil-server` through the real watchdog.

mod common;

use std::path::Path;
use std::time::Duration;

use common::{recorder, script, Route, Server};
use omlx::{EngineKind, OmlxConfig, OmlxSupervisor, OxilInstaller};
use serde_json::{json, Value};

/// Both engines in one file, told apart by the command line. `/health` says loading until
/// `<base>/ready` exists. `MODE` is `managed`, or `legacy` for OXIL 0.2.3: no key, no
/// model status.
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
key = os.environ["OMLX_API_KEY" if omlx else "OXIL_API_KEY"]
loaded = set()

def log(line):
    with open(os.path.join(base, "calls.log"), "a") as f:
        f.write(line + "\n")

log("start " + ("omlx" if omlx else "oxil"))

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
        legacy = MODE == "legacy" and not omlx
        if self.path == "/health":
            if omlx or legacy or os.path.exists(os.path.join(base, "ready")):
                self.reply(200, {"status": "ok", "loaded_model": None})
            else:
                self.reply(503, {"status": "loading"})
        elif legacy:
            self.reply(404, {})
        elif not self.allowed():
            self.reply(401, {})
        elif self.path == "/v1/models/status":
            ids = ["Qwen3-4B", "gemma-4-12b"]
            self.reply(200, {"models": [{"id": i, "loaded": i in loaded} for i in ids]})
        else:
            self.reply(404, {})

    def do_POST(self):
        if not self.allowed():
            return self.reply(401, {})
        log(("omlx " if omlx else "oxil ") + self.path)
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
    let (omlx, oxil) = (root.join("stub-omlx"), root.join("oxil-server"));
    script(&omlx, &body);
    script(&oxil, &body);
    let mut config = OmlxConfig::new(root.join("base"), root.join("models"));
    config.port = 0;
    config.binary_override = Some(omlx);
    OmlxSupervisor::new(config)
        .with_oxil_binary(oxil)
        .with_timeouts(Duration::from_secs(30), Duration::from_millis(500))
}

fn calls(root: &Path) -> Vec<String> {
    std::fs::read_to_string(root.join("base/calls.log"))
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect()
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
async fn oxil_runs_from_loading_through_load_and_unload_to_stopped() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let supervisor = supervisor(root, "managed");
    supervisor.restore_active_model(Some("Qwen3-4B".into()));

    let status = supervisor.start().await.unwrap();
    assert!(status.running && status.loading, "{status:?}");
    assert_eq!(status.install_source.as_deref(), Some("override"));
    assert_eq!(status.omlx_version, None);
    assert_eq!(supervisor.running_engine(), Some(EngineKind::Oxil));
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
            "start oxil",
            // With nothing loaded every listed model is swapped out first, as with oMLX.
            "oxil /v1/models/gemma-4-12b/unload",
            "oxil /v1/models/Qwen3-4B/load",
            "oxil /v1/models/Qwen3-4B/unload"
        ]
    );

    let (watchdog, server) = supervisor.process_ids().unwrap();
    supervisor.stop().await.unwrap();
    assert!(!alive(watchdog) && !alive(server));
    assert_eq!(supervisor.running_engine(), None);
}

#[tokio::test]
async fn switching_to_a_model_oxil_cannot_serve_moves_to_omlx_and_back() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::create_dir_all(root.join("base")).unwrap();
    std::fs::write(root.join("base/ready"), "").unwrap();
    let supervisor = supervisor(root, "managed");

    supervisor.set_active_model("Qwen3-4B").await.unwrap();
    assert_eq!(supervisor.running_engine(), Some(EngineKind::Oxil));
    supervisor.set_active_model("gemma-4-12b").await.unwrap();
    assert_eq!(supervisor.running_engine(), Some(EngineKind::Omlx));
    assert_eq!(args(root)[..2], ["serve", "--headless"]);
    supervisor.set_active_model("Qwen3-4B").await.unwrap();
    assert_eq!(supervisor.running_engine(), Some(EngineKind::Oxil));
    supervisor.stop().await.unwrap();
}

#[tokio::test]
async fn a_build_without_keys_or_model_status_falls_back_to_omlx() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let supervisor = supervisor(root, "legacy");
    supervisor.restore_active_model(Some("Qwen3-4B".into()));

    let status = supervisor.start().await.unwrap();
    assert!(status.running && status.last_error.is_none(), "{status:?}");
    assert_eq!(supervisor.running_engine(), Some(EngineKind::Omlx));
    assert_eq!(calls(root), ["start oxil", "start omlx"]);

    // It is not tried again.
    supervisor.stop().await.unwrap();
    supervisor.start().await.unwrap();
    assert_eq!(calls(root), ["start oxil", "start omlx", "start omlx"]);
    supervisor.stop().await.unwrap();
}

#[tokio::test]
async fn installs_only_a_verified_tarball_whose_server_runs() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let folder = "oxil-v9.9.9-macos-arm64";
    std::fs::create_dir_all(root.join(folder)).unwrap();
    script(
        &root.join(folder).join("oxil-server"),
        "#!/bin/sh\n[ \"$1\" = --check-mlx ]\n",
    );
    let archive = format!("{folder}.tar.gz");
    let packed = std::process::Command::new("/usr/bin/tar")
        .current_dir(root)
        .args(["-czf", &archive, folder])
        .status()
        .unwrap();
    assert!(packed.success());
    let bytes = std::fs::read(root.join(&archive)).unwrap();
    let digest = std::process::Command::new("/usr/bin/shasum")
        .args(["-a", "256"])
        .arg(root.join(&archive))
        .output()
        .unwrap();
    let digest = String::from_utf8(digest.stdout).unwrap()[..64].to_string();

    let server = Server::start().await;
    let release = |assets: Vec<Value>| server.json("/release", json!({ "assets": assets }));
    let asset = |name: &str, size: usize| json!({ "name": name, "size": size, "browser_download_url": format!("{}/{name}", server.url) });
    let sidecar = format!("{archive}.sha256");
    server.put(&format!("/{archive}"), Route::Body(bytes.clone()));

    let mut installer = OxilInstaller::new(root.join("base"));
    installer.release_url = format!("{}/release", server.url);
    installer.xattr_cmd = "/usr/bin/true".into();
    let (progress, _) = recorder();
    let installed = root.join("base/bin/oxil-server");

    release(vec![asset(&archive, bytes.len())]);
    assert!(installer.install(progress.clone()).await.is_err());

    release(vec![asset(&archive, bytes.len()), asset(&sidecar, 0)]);
    let wrong = format!("{}  {archive}\n", "0".repeat(64));
    server.put(&format!("/{sidecar}"), Route::Body(wrong.into_bytes()));
    assert!(installer.install(progress.clone()).await.is_err());
    assert!(!installed.exists());

    let right = format!("{digest}  {archive}\n");
    server.put(&format!("/{sidecar}"), Route::Body(right.into_bytes()));
    for _ in 0..3 {
        let found = installer.install(progress.clone()).await.unwrap();
        assert_eq!(
            (found.source, found.path),
            ("oxil-managed", installed.clone())
        );
    }
    let left: Vec<_> = std::fs::read_dir(root.join("base"))
        .unwrap()
        .flatten()
        .collect();
    assert_eq!(left.len(), 1, "staging is removed: {left:?}");
}
