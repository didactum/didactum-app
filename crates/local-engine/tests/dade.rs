//! The supervisor driving a stub `dade-server` through the real watchdog.

mod common;

use std::path::Path;
use std::time::Duration;

use common::{recorder, script, Route, Server};
use local_engine::hardware::GpuProfile;
use local_engine::{classify_hardware, EngineKind, LocalEngineConfig, LocalEngineSupervisor};
use protocol::ModelCatalogItem;
use serde_json::{json, Value};

/// `/health` says loading until `<base>/ready` exists. `MODE` is `managed`; `open`, whose
/// model status ignores the key; or `nostatus`, which checks the key but has no model status.
const STUB: &str = r#"#!/usr/bin/env python3
import http.server, json, os, socketserver, sys, threading

expiry = threading.Timer(90, os._exit, [3])
expiry.daemon = True
expiry.start()

MODE = "@MODE@"
base = "@BASE@"
argv = sys.argv[1:]
flags = {a: b for a, b in zip(argv, argv[1:]) if a.startswith("--")}
panel = flags.get("--model-dir", "").endswith("/panel")
key = os.environ["DADE_API_KEY"]
loaded = set()

if panel:
    loaded.add("panel")

def log(line):
    with open(os.path.join(base, "calls.log"), "a") as f:
        f.write(line + "\n")

log("start dade")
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
        status = self.path == "/v1/models/status"
        if self.path == "/health":
            if MODE != "managed" or os.path.exists(os.path.join(base, "ready")):
                self.reply(200, {"status": "ok", "loaded_model": "panel" if panel else None})
            else:
                self.reply(503, {"status": "loading"})
        elif not self.allowed() and not (status and MODE == "open"):
            self.reply(401, {})
        elif status and MODE != "nostatus":
            ids = ["panel"] if panel else ["Qwen3-4B", "gemma-4-12b"]
            self.reply(200, {"models": [{"id": i, "loaded": i in loaded} for i in ids]})
        else:
            self.reply(404, {})

    def do_POST(self):
        if not self.allowed():
            return self.reply(401, {})
        log("dade " + self.path)
        parts = self.path.split("/")
        if panel and parts[-1] == "load" and parts[-2] != "panel":
            return self.reply(404, {})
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

fn supervisor(root: &Path, mode: &str) -> LocalEngineSupervisor {
    model(root, "Qwen3-4B", "qwen3");
    model(root, "gemma-4-12b", "gemma4");
    std::fs::create_dir_all(root.join("base")).unwrap();
    let body = STUB
        .replace("@MODE@", mode)
        .replace("@BASE@", &root.join("base").display().to_string());
    let dade = root.join("dade-server");
    script(&dade, &body);
    let mut config = LocalEngineConfig::new(root.join("base"), root.join("models"));
    config.port = 0;
    config.binary_override = Some(dade);
    LocalEngineSupervisor::new(config).with_timeouts(Duration::from_secs(30), Duration::from_millis(500))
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
    assert_eq!(status.local_engine_version, None);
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
            // With nothing loaded every listed model is swapped out first.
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
async fn status_reports_the_dade_server_that_is_running() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let supervisor = supervisor(root, "managed");
    std::fs::write(root.join("base/ready"), "").unwrap();
    supervisor.set_active_model("Qwen3-4B").await.unwrap();

    // The model on disk changes under the server to one it could not load.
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
    let config = br#"{"model_type":"qwen4_moe"}"#;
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

/// A Mac with the engine installed in its engine folder.
fn installed(root: &Path, mode: &str) -> LocalEngineSupervisor {
    model(root, "Qwen3-4B", "qwen3");
    model(root, "gemma-4-12b", "gemma4");
    std::fs::create_dir_all(root.join("base/bin")).unwrap();
    let body = STUB
        .replace("@MODE@", mode)
        .replace("@BASE@", &root.join("base").display().to_string());
    script(&root.join("base/bin/dade-server"), &body);
    let mut config = LocalEngineConfig::new(root.join("base"), root.join("models"));
    config.port = 0;
    config.binary_override = Some(root.join("base/bin/dade-server"));
    LocalEngineSupervisor::new(config).with_timeouts(Duration::from_secs(30), Duration::from_millis(500))
}

const UNSUPPORTED: &str = "Didactum Engine cannot run Gemma 4 yet; choose another model";

#[tokio::test]
async fn a_model_the_engine_cannot_run_is_refused_and_the_running_one_stays() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let supervisor = installed(root, "managed");
    std::fs::write(root.join("base/ready"), "").unwrap();

    // Refused while stopped too, and the choice is not recorded.
    let error = supervisor
        .set_active_model("gemma-4-12b")
        .await
        .unwrap_err();
    assert_eq!(error.to_string(), UNSUPPORTED);
    assert_eq!(supervisor.status().active_model, None);
    assert!(supervisor.process_ids().is_none());

    supervisor.restore_active_model(Some("gemma-4-12b".into()));
    assert!(supervisor.status().installed);
    let error = supervisor.start().await.unwrap_err();
    assert_eq!(error.to_string(), UNSUPPORTED);

    supervisor.set_active_model("Qwen3-4B").await.unwrap();
    let before = supervisor.process_ids();
    let error = supervisor
        .set_active_model("gemma-4-12b")
        .await
        .unwrap_err();
    assert_eq!(error.to_string(), UNSUPPORTED);
    assert_eq!(supervisor.process_ids(), before);
    assert_eq!(supervisor.status().loaded_models, ["Qwen3-4B"]);
    supervisor.stop().await.unwrap();
}

#[tokio::test]
async fn a_build_that_breaks_the_server_contract_is_stopped_and_tried_again() {
    for mode in ["open", "nostatus"] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let supervisor = installed(root, mode);

        for _ in 0..2 {
            assert!(supervisor.start().await.is_err(), "{mode}");
            let status = supervisor.status();
            assert!(status.installed && !status.running, "{mode}: {status:?}");
            assert!(!alive(dade_pid(root)), "{mode}");
        }
        assert_eq!(calls(root), ["start dade", "start dade"], "{mode}");
    }
}

const SERVED: &str = "Qwen4-35B-A3B-oQ4e-mtp";

/// A `dade` someone else runs, holding one model that is not on this Mac.
async fn dade_elsewhere() -> Server {
    let server = Server::start().await;
    server.json(
        "/health",
        json!({ "status": "ok", "version": "0.2.3", "loaded_model": SERVED }),
    );
    server.json(
        "/v1/models/status",
        json!({ "models": [{ "id": SERVED, "loaded": true }] }),
    );
    server.json(&format!("/v1/models/{SERVED}/load"), json!({}));
    server
}

/// A Mac set up to use `server`; its engine is whatever `base/bin` holds, if anything.
fn attached(root: &Path, server: &Server) -> LocalEngineSupervisor {
    model(root, "Qwen3-4B", "qwen3");
    model(root, "gemma-4-12b", "gemma4");
    std::fs::create_dir_all(root.join("base/bin")).unwrap();
    std::fs::write(root.join("base/ready"), "").unwrap();
    let mut config = LocalEngineConfig::new(root.join("base"), root.join("models"));
    config.port = 0;
    config.external_base_url = Some(server.url.clone());
    config.binary_override = Some(root.join("base/bin/dade-server"));
    LocalEngineSupervisor::new(config).with_timeouts(Duration::from_secs(30), Duration::from_millis(500))
}

fn install_stub(root: &Path, at: &str) {
    let stub = STUB
        .replace("@MODE@", "managed")
        .replace("@BASE@", &root.join("base").display().to_string());
    std::fs::create_dir_all(root.join(at)).unwrap();
    script(&root.join(at).join("dade-server"), &stub);
}

async fn row(supervisor: &LocalEngineSupervisor, id: &str) -> Option<ModelCatalogItem> {
    let models = supervisor.picker_models(None, None, |_| true).await;
    assert!(
        models.iter().all(|m| m.display_name != "Gemma 4 · E4B" && m.display_name != "DeepSeek V4.1 · Flash"),
        "what nothing here runs, or no Mac holds, is not offered"
    );
    models.into_iter().find(|m| m.id == id)
}

#[tokio::test]
async fn an_on_device_pick_leaves_the_server_and_a_server_pick_returns_to_it() {
    let server = dade_elsewhere().await;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let supervisor = attached(root, &server);
    install_stub(root, "base/bin");
    supervisor.refresh_health().await;
    assert!(row(&supervisor, "Qwen3-4B").await.is_some());

    // What the server has stays there.
    supervisor.set_active_model(SERVED).await.unwrap();
    assert!(supervisor.is_external() && calls(root).is_empty());

    let status = supervisor.set_active_model("Qwen3-4B").await.unwrap();
    assert!(!supervisor.is_external() && status.last_error.is_none(), "{status:?}");
    assert_eq!(supervisor.running_engine(), Some(EngineKind::Dade));
    assert_eq!(status.active_model.as_deref(), Some("Qwen3-4B"));
    // The server's model is still offered, as the server's.
    let served = row(&supervisor, SERVED).await.unwrap();
    assert!(served.installed, "{served:?}");
    assert_eq!(served.fit_label, "Ready on Didactum Engine");
    // It runs in the server's memory, so this Mac's does not rule it out.
    assert!(!served.short_of_ram && !served.tier_picks.is_empty(), "{served:?}");

    // The choice holds at the next launch.
    supervisor.stop().await.unwrap();
    let relaunched = attached(root, &server);
    relaunched.restore_active_model(Some("Qwen3-4B".into()));
    assert!(!relaunched.is_external());

    let status = supervisor.set_active_model(SERVED).await.unwrap();
    assert!(supervisor.is_external() && status.running, "{status:?}");
    assert_eq!(status.base_url.as_deref(), Some(server.url.as_str()));
    assert_eq!(status.active_model.as_deref(), Some(SERVED));
    assert_eq!(supervisor.running_engine(), None);

    let relaunched = attached(root, &server);
    relaunched.restore_active_model(Some(SERVED.into()));
    assert!(relaunched.is_external());
}

#[tokio::test]
async fn a_model_the_engine_cannot_run_is_left_out_and_leaves_the_server_answering() {
    let server = dade_elsewhere().await;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let supervisor = attached(root, &server);
    install_stub(root, "base/bin");
    supervisor.refresh_health().await;

    assert!(row(&supervisor, "gemma-4-12b").await.is_none());

    let error = supervisor.set_active_model("gemma-4-12b").await.unwrap_err();
    assert_eq!(error.to_string(), UNSUPPORTED);
    assert!(supervisor.is_external());
    let error = supervisor.set_active_model("no-such-model").await.unwrap_err();
    assert_eq!(
        error.to_string(),
        "Connected external Didactum Engine has no model named no-such-model"
    );
}

#[tokio::test]
async fn a_move_that_fails_leaves_the_server_answering() {
    let server = dade_elsewhere().await;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let supervisor = attached(root, &server);
    script(&root.join("base/bin/dade-server"), "#!/bin/sh\nexit 1\n");
    supervisor.refresh_health().await;

    supervisor.set_active_model("Qwen3-4B").await.unwrap_err();
    assert!(supervisor.is_external());
    let status = supervisor.status();
    assert!(status.running, "{status:?}");
    assert_eq!(status.active_model.as_deref(), Some(SERVED));
}

#[tokio::test]
async fn choosing_a_local_model_returns_missing_engine_when_no_engine_is_here() {
    let server = dade_elsewhere().await;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let supervisor = attached(root, &server);
    supervisor.refresh_health().await;

    let error = supervisor.use_model("Qwen3-4B").await.unwrap_err();
    assert_eq!(
        error.to_string(),
        "This copy of Didactum is missing the engine that runs Qwen. Reinstall Didactum."
    );
    assert!(supervisor.is_external() && calls(root).is_empty());
}

#[tokio::test]
async fn a_listed_model_behind_a_router_needs_no_load_route() {
    let server = Server::start().await;
    server.json("/health", json!({ "status": "ok" }));
    server.json("/v1/models", json!({ "data": [{ "id": SERVED }] }));
    let dir = tempfile::tempdir().unwrap();
    let supervisor = attached(dir.path(), &server);

    let status = supervisor.set_active_model(SERVED).await.unwrap();
    assert_eq!(status.active_model.as_deref(), Some(SERVED));
    assert!(supervisor.is_external());
}

/// `Qwen3-4B` is active again and was loaded a second time, into the restarted engine.
fn assert_answering_again(supervisor: &LocalEngineSupervisor, root: &Path) {
    let status = supervisor.status();
    assert_eq!(status.active_model.as_deref(), Some("Qwen3-4B"));
    let log = calls(root);
    let loads = log
        .iter()
        .filter(|call| *call == "dade /v1/models/Qwen3-4B/load")
        .count();
    assert_eq!(loads, 2, "{log:?}");
}

#[tokio::test]
async fn a_failed_return_to_the_server_reloads_the_model_that_was_answering() {
    let server = dade_elsewhere().await;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let supervisor = attached(root, &server);
    install_stub(root, "base/bin");
    supervisor.refresh_health().await;
    supervisor.set_active_model("Qwen3-4B").await.unwrap();

    // Still listed there, but something else is loaded now and it refuses to load.
    server.json(
        "/health",
        json!({ "status": "ok", "version": "0.2.3", "loaded_model": "other" }),
    );
    server.json(
        "/v1/models/status",
        json!({ "models": [{ "id": SERVED, "loaded": false }, { "id": "other", "loaded": true }] }),
    );
    server.put(
        &format!("/v1/models/{SERVED}/load"),
        Route::Status("500 Internal Server Error", b"{}".to_vec()),
    );
    supervisor.set_active_model(SERVED).await.unwrap_err();

    assert!(!supervisor.is_external() && supervisor.prefers_managed());
    assert_eq!(supervisor.running_engine(), Some(EngineKind::Dade));
    assert_answering_again(&supervisor, root);
    supervisor.stop().await.unwrap();
}

#[tokio::test]
async fn a_discovered_server_that_drops_during_the_return_stays_set_aside() {
    // One dade cannot run here, so only the server could have served it.
    let only_there = "gemma-4-31b";
    let server = Server::start().await;
    server.json("/health", json!({ "status": "ok", "loaded_model": only_there }));
    server.json(
        "/v1/models/status",
        json!({ "models": [{ "id": only_there, "loaded": true }] }),
    );
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    model(root, "Qwen3-4B", "qwen3");
    std::fs::create_dir_all(root.join("base")).unwrap();
    std::fs::write(root.join("base/ready"), "").unwrap();
    install_stub(root, "base/bin");
    let mut config = LocalEngineConfig::new(root.join("base"), root.join("models"));
    config.port = 0;
    config.binary_override = Some(root.join("base/bin/dade-server"));
    let supervisor = LocalEngineSupervisor::new(config)
        .with_timeouts(Duration::from_secs(30), Duration::from_millis(500))
        .with_discovered_server(local_engine::DiscoveredServer {
            base_url: server.url.clone(),
            api_key: None,
            source: "local router".into(),
            version: None,
            engine: Some(EngineKind::Dade),
        });
    supervisor.set_active_model("Qwen3-4B").await.unwrap();
    assert!(!supervisor.is_external());

    server.put(
        "/health",
        Route::Status("500 Internal Server Error", b"{}".to_vec()),
    );
    supervisor.set_active_model(only_there).await.unwrap_err();

    assert!(!supervisor.is_external() && supervisor.prefers_managed());
    assert_eq!(supervisor.running_engine(), Some(EngineKind::Dade));
    assert_answering_again(&supervisor, root);
    supervisor.stop().await.unwrap();
}

/// A 16 GB Mac holding a Qwen and a Llama beside a fitted panel folder.
fn panel_mac(root: &Path, opted_in: bool, fitted: bool) -> LocalEngineSupervisor {
    model(root, "Qwen3-4B", "qwen3");
    model(root, "gemma-4-12b", "gemma4");
    model(root, "Llama-3.2-3B", "llama");
    std::fs::create_dir_all(root.join("base/panel")).unwrap();
    std::fs::write(root.join("base/ready"), "").unwrap();
    if fitted {
        std::fs::write(root.join("base/panel/panel_fit.json"), "{}").unwrap();
    }
    install_stub(root, "base/bin");
    let mut config = LocalEngineConfig::new(root.join("base"), root.join("models"));
    config.port = 0;
    config.binary_override = Some(root.join("base/bin/dade-server"));
    let hardware = classify_hardware("arm64", "26.1", 16 << 30, Some(0), 500 << 30);
    LocalEngineSupervisor::with_hardware(config, hardware)
        .with_panel(opted_in)
        .with_timeouts(Duration::from_secs(30), Duration::from_millis(500))
}

fn served_dir(root: &Path) -> String {
    let args = args(root);
    let at = args.iter().position(|a| a == "--model-dir").unwrap();
    args[at + 1].clone()
}

#[tokio::test]
async fn a_panel_is_served_only_when_opted_in_and_fitted() {
    for (opted_in, fitted) in [(true, true), (false, true), (true, false)] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let supervisor = panel_mac(root, opted_in, fitted);
        supervisor.start().await.unwrap();

        let serves_panel = opted_in && fitted;
        let want = root.join(if serves_panel { "base/panel" } else { "models" });
        let case = (opted_in, fitted);
        assert_eq!(served_dir(root), want.display().to_string(), "{case:?}");
        assert_eq!(args(root).contains(&"--no-load".into()), !serves_panel);
        // A restart finds its engine again, whatever the server last said was active.
        supervisor.stop().await.unwrap();
        supervisor.start().await.unwrap();
        assert_eq!(served_dir(root), want.display().to_string(), "{case:?}");
        supervisor.stop().await.unwrap();
    }
}

#[tokio::test]
async fn picking_a_single_model_leaves_the_panel() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let supervisor = panel_mac(root, true, true);
    let status = supervisor.start().await.unwrap();
    assert_eq!(status.active_model.as_deref(), Some("panel"), "{status:?}");

    let status = supervisor.set_active_model("Qwen3-4B").await.unwrap();
    assert_eq!(status.active_model.as_deref(), Some("Qwen3-4B"));
    assert_eq!(status.loaded_models, ["Qwen3-4B"]);
    let models = root.join("models").display().to_string();
    assert_eq!(served_dir(root), models);

    // A later start keeps the choice.
    supervisor.stop().await.unwrap();
    supervisor.start().await.unwrap();
    assert_eq!(served_dir(root), models);
    supervisor.stop().await.unwrap();
}

#[tokio::test]
async fn a_model_installed_or_served_under_another_name_has_one_card() {
    const CARD: &str = "Gemma 4 · 26B";
    const SEAT: &str = "gemma-4-26b";
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let install = |name: &str| {
        model(root, name, "gemma4");
        let config = json!({ "model_type": "gemma4", "text_config": { "enable_moe_block": true } });
        std::fs::write(root.join("models").join(name).join("config.json"), config.to_string()).unwrap();
    };
    let cards = |models: Vec<ModelCatalogItem>| {
        let mut cards: Vec<(String, String, bool)> = models
            .into_iter()
            .filter(|m| m.display_name.starts_with(CARD))
            .map(|m| (m.display_name, m.id, m.installed))
            .collect();
        cards.sort();
        cards
    };
    let card = |name: &str, id: &str| (name.to_string(), id.to_string(), true);

    // Another publisher's copy fills the catalog card; a second precision is told apart.
    const COPY: &str = "gemma-4-26B-A4B-it-MLX-4bit";
    install(&format!("lmstudio-community/{COPY}"));
    install("lmstudio-community/gemma-4-26B-A4B-it-MLX-8bit");
    std::fs::create_dir_all(root.join("base")).unwrap();
    install_stub(root, "base/bin");
    let local = LocalEngineSupervisor::new(LocalEngineConfig::new(root.join("base"), root.join("models")));
    let eight = format!("{CARD} · 8-bit");
    assert_eq!(
        cards(local.picker_models(None, None, |_| true).await),
        [card(CARD, COPY), card(&eight, "gemma-4-26B-A4B-it-MLX-8bit")]
    );

    // A server's seat of the same model joins the card instead of adding one.
    let server = Server::start().await;
    server.json("/health", json!({ "status": "ok", "default_model": SEAT }));
    server.json("/v1/models", json!({ "data": [{ "id": SEAT }] }));
    let listed = [(SEAT, true), ("other/gemma-4-26b", false)];
    let listed = listed.map(|(id, loaded)| json!({ "id": id, "loaded": loaded }));
    server.json("/v1/models/status", json!({ "models": listed }));
    let supervisor = attached(root, &server);
    supervisor.refresh_health().await;
    let models = supervisor.picker_models(None, None, |_| true).await;
    let seat = models.iter().find(|m| m.id == SEAT).unwrap();
    // The server's model is not the copy on disk, so the card offers nothing to delete.
    assert_eq!((&seat.local_path, &seat.local_id), (&None, &None));
    assert!(seat.fit_label.starts_with("Loaded"), "{}", seat.fit_label);
    assert_eq!(cards(models), [card(CARD, SEAT), card(&eight, "gemma-4-26B-A4B-it-MLX-8bit")]);

    // The catalog's card takes a name without a precision before an 8-bit copy on disk does.
    std::fs::remove_dir_all(root.join("models/lmstudio-community").join(COPY)).unwrap();
    assert_eq!(
        cards(supervisor.picker_models(None, None, |_| true).await),
        [card(CARD, SEAT), card(&eight, "gemma-4-26B-A4B-it-MLX-8bit")]
    );

    // With nothing on disk the seat takes the download card's place.
    std::fs::remove_dir_all(root.join("models")).unwrap();
    assert_eq!(cards(supervisor.picker_models(None, None, |_| true).await), [card(CARD, SEAT)]);
}

/// The names a server gives catalog models that their repositories spell differently.
#[tokio::test]
async fn a_server_name_matches_the_card_that_reads_the_same() {
    const NAMES: [&str; 3] = ["mistral-7b", "mistral-small-24b", "mistral-5-95b"];
    let dir = tempfile::tempdir().unwrap();
    let server = Server::start().await;
    server.json("/health", json!({ "status": "ok" }));
    server.json("/v1/models", json!({ "data": NAMES.map(|id| json!({ "id": id })) }));
    let supervisor = attached(dir.path(), &server);
    supervisor.refresh_health().await;
    let mut cards: Vec<String> = supervisor
        .picker_models(None, None, |_| true)
        .await
        .into_iter()
        .filter(|m| m.display_name.starts_with("Mistral"))
        .map(|m| m.id)
        .collect();
    cards.sort();
    // The preview is another build, which that server does not have.
    assert_eq!(
        cards,
        ["NemoChonk-Nano-95B-A7B-Preview", "mistral-5-95b", "mistral-7b", "mistral-small-24b"]
    );
}

/// A folder under two publishers, and the Mac's engine to serve it.
fn published_twice(root: &Path, name: &str, types: [&str; 2]) -> LocalEngineSupervisor {
    for (org, model_type) in ["org-a", "org-b"].into_iter().zip(types) {
        model(root, &format!("{org}/{name}"), model_type);
    }
    std::fs::create_dir_all(root.join("base")).unwrap();
    std::fs::write(root.join("base/ready"), "").unwrap();
    install_stub(root, "base/bin");
    let mut config = LocalEngineConfig::new(root.join("base"), root.join("models"));
    config.port = 0;
    LocalEngineSupervisor::new(config).with_timeouts(Duration::from_secs(30), Duration::from_millis(500))
}

#[tokio::test]
async fn a_card_is_deleted_by_its_folder_when_two_publishers_share_the_name() {
    // Fills the catalog's Gemma 3 card from under either publisher.
    const COPY: &str = "gemma-3-12b-it-4bit";
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let supervisor = published_twice(root, COPY, ["gemma3", "gemma3"]);
    let card = row(&supervisor, COPY).await.unwrap();
    assert_eq!(card.local_id.as_deref(), Some(format!("org-a/{COPY}").as_str()));

    assert!(supervisor.delete_model(COPY).await.is_err(), "the bare name is two folders");
    supervisor.delete_model(card.local_id.as_deref().unwrap()).await.unwrap();
    assert!(!root.join("models/org-a").join(COPY).exists());
    assert!(root.join("models/org-b").join(COPY).exists());
}

#[tokio::test]
async fn an_unrunnable_copy_does_not_hide_the_one_that_runs() {
    // The stub engine lists this bare name, which is org-a's folder.
    const NAME: &str = "Qwen3-4B";
    let dir = tempfile::tempdir().unwrap();
    let supervisor = published_twice(dir.path(), NAME, ["mllama", "qwen3"]);
    let runnable = format!("org-b/{NAME}");
    supervisor.start().await.unwrap();
    supervisor.refresh_health().await;
    assert!(supervisor.server_models().iter().any(|m| m == NAME), "the engine lists it");

    let card = row(&supervisor, &runnable).await.expect("the copy that runs is offered");
    assert_eq!(card.local_id.as_deref(), Some(runnable.as_str()));
    assert!(card.local_path.is_some());
    supervisor.set_active_model(&card.id).await.unwrap();
    supervisor.stop().await.unwrap();
}

/// A connected server has a model under the name of a folder here: they are still two models.
#[tokio::test]
async fn a_servers_model_is_never_taken_for_the_folder_of_the_same_name() {
    const NAME: &str = "gemma-3-12b-it-4bit";
    let repo = format!("mlx-community/{NAME}");
    let server = Server::start().await;
    server.json("/health", json!({ "status": "ok", "version": "0.2.3", "loaded_model": NAME }));
    server.json("/v1/models/status", json!({ "models": [{ "id": NAME, "loaded": true }] }));
    let dir = tempfile::tempdir().unwrap();
    model(dir.path(), &repo, "gemma3");
    let supervisor = attached(dir.path(), &server);
    supervisor.refresh_health().await;
    supervisor.update_pace(|pace| {
        pace.gpu = GpuProfile { chip: "Apple M5 Pro".into(), gpu_cores: Some(20), probed_gb_s: None };
        pace.own = vec![(repo.clone(), 35.0)];
        pace.served = vec![("http://elsewhere:1".into(), NAME.into(), 900.0)];
    });

    let card = row(&supervisor, NAME).await.unwrap();
    assert_eq!((&card.local_path, &card.local_id, card.installed), (&None, &None, true));
    // This Mac's own speed, its memory and another server's replies say nothing about it.
    assert_eq!((card.decode_tok_s, card.estimated_decode_tok_s, card.speed_measured), (None, None, false));

    supervisor.update_pace(|pace| pace.served.push((server.url.clone(), NAME.into(), 72.0)));
    let card = row(&supervisor, NAME).await.unwrap();
    assert_eq!((card.decode_tok_s, card.estimated_decode_tok_s, card.speed_measured), (Some(72.0), None, true));
}
