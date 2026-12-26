//! The supervisor driving a stub `dade-server` through the real watchdog.

mod common;

use std::path::Path;
use std::time::Duration;

use common::{recorder, script, Route, Server};
use omlx::{classify_hardware, EngineKind, OmlxConfig, OmlxSupervisor, PickerModel};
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
panel = flags.get("--model-dir", "").endswith("/panel")
key = os.environ["OMLX_API_KEY" if omlx else "DADE_API_KEY"]
loaded = set()

if panel:
    loaded.add("panel")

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
                self.reply(200, {"status": "ok", "loaded_model": "panel" if panel else None})
            else:
                self.reply(503, {"status": "loading"})
        elif not self.allowed() and not (status and mode == "open"):
            self.reply(401, {})
        elif status and mode != "nostatus":
            ids = ["panel"] if panel else ["Qwen3-4B", "gemma-4-12b"]
            self.reply(200, {"models": [{"id": i, "loaded": i in loaded} for i in ids]})
        else:
            self.reply(404, {})

    def do_POST(self):
        if not self.allowed():
            return self.reply(401, {})
        log(("omlx " if omlx else "dade ") + self.path)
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

/// A Mac with `base/` and no oMLX at all.
fn dade_only(root: &Path, mode: &str) -> OmlxSupervisor {
    model(root, "Qwen3-4B", "qwen3");
    model(root, "gemma-4-12b", "gemma4");
    std::fs::create_dir_all(root.join("base/bin")).unwrap();
    let body = STUB
        .replace("@MODE@", mode)
        .replace("@BASE@", &root.join("base").display().to_string());
    script(&root.join("base/bin/dade-server"), &body);
    let mut config = OmlxConfig::new(root.join("base"), root.join("models"));
    config.port = 0;
    config.auto_discover = false;
    config.binary_override = Some(root.join("no-omlx"));
    OmlxSupervisor::new(config)
        .with_dade_binary(root.join("base/bin/dade-server"))
        .with_engine_preference(None)
        .with_timeouts(Duration::from_secs(30), Duration::from_millis(500))
}

#[tokio::test]
async fn without_omlx_a_model_dade_cannot_run_is_refused_and_dade_stays_installed() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let supervisor = dade_only(root, "managed");
    std::fs::write(root.join("base/ready"), "").unwrap();

    // Refused while stopped too, and the choice is not recorded.
    let error = supervisor
        .set_active_model("gemma-4-12b")
        .await
        .unwrap_err();
    assert!(error.to_string().contains("install oMLX"), "{error}");
    assert_eq!(supervisor.status().active_model, None);
    assert!(supervisor.process_ids().is_none());

    supervisor.restore_active_model(Some("gemma-4-12b".into()));
    assert!(supervisor.status().installed);
    let error = supervisor.start().await.unwrap_err().to_string();
    assert!(error.contains("install oMLX"), "{error}");

    supervisor.set_active_model("Qwen3-4B").await.unwrap();
    let before = supervisor.process_ids();
    let error = supervisor
        .set_active_model("gemma-4-12b")
        .await
        .unwrap_err();
    assert!(error.to_string().contains("install oMLX"), "{error}");
    assert_eq!(supervisor.process_ids(), before);
    assert_eq!(supervisor.status().loaded_models, ["Qwen3-4B"]);
    supervisor.stop().await.unwrap();
}

#[tokio::test]
async fn without_omlx_a_failed_start_is_tried_again() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let supervisor = dade_only(root, "open");

    for _ in 0..2 {
        assert!(supervisor.start().await.is_err());
        let status = supervisor.status();
        assert!(status.installed && !status.running, "{status:?}");
        assert!(!alive(dade_pid(root)));
    }
    assert_eq!(calls(root), ["start dade", "start dade"]);
}

#[tokio::test]
async fn an_omlx_only_model_is_not_downloaded_onto_an_dade_only_mac() {
    let dir = tempfile::tempdir().unwrap();
    let supervisor = dade_only(dir.path(), "managed");
    assert!(supervisor.is_dade_only());
    let (progress, _) = recorder();
    let error = supervisor
        .download_model("mlx-community/Inkling-2-Mini-oQ4e-mtp", progress)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("install oMLX"), "{error}");
}

#[tokio::test]
async fn asking_for_omlx_never_falls_back_to_dade() {
    let dir = tempfile::tempdir().unwrap();
    let supervisor =
        dade_only(dir.path(), "managed").with_engine_preference(Some(EngineKind::Omlx));
    assert!(!supervisor.is_dade_only());
    let status = supervisor.status();
    assert!(
        !status.installed && status.binary_path.is_none(),
        "{status:?}"
    );
    let error = supervisor.start().await.unwrap_err().to_string();
    assert!(error.contains("oMLX is not installed"), "{error}");
    assert!(calls(dir.path()).is_empty());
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

/// A Mac with no oMLX, set up to use `server`; `dade` is wherever `base/bin` has it.
fn attached(root: &Path, server: &Server) -> OmlxSupervisor {
    model(root, "Qwen3-4B", "qwen3");
    model(root, "gemma-4-12b", "gemma4");
    std::fs::create_dir_all(root.join("base/bin")).unwrap();
    std::fs::write(root.join("base/ready"), "").unwrap();
    let mut config = OmlxConfig::new(root.join("base"), root.join("models"));
    config.port = 0;
    config.external_base_url = Some(server.url.clone());
    config.binary_override = Some(root.join("no-omlx"));
    OmlxSupervisor::new(config)
        .with_dade_binary(root.join("base/bin/dade-server"))
        .with_engine_preference(None)
        .with_timeouts(Duration::from_secs(30), Duration::from_millis(500))
}

fn install_stub(root: &Path, at: &str) {
    let stub = STUB
        .replace("@MODE@", "managed")
        .replace("@BASE@", &root.join("base").display().to_string());
    std::fs::create_dir_all(root.join(at)).unwrap();
    script(&root.join(at).join("dade-server"), &stub);
}

async fn row(supervisor: &OmlxSupervisor, id: &str) -> PickerModel {
    supervisor
        .picker_models(None, None, |_| true)
        .await
        .into_iter()
        .find(|m| m.item.id == id)
        .unwrap_or_else(|| panic!("{id} is not in the picker"))
}

#[tokio::test]
async fn an_on_device_pick_leaves_the_server_and_a_server_pick_returns_to_it() {
    let server = dade_elsewhere().await;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let supervisor = attached(root, &server);
    install_stub(root, "base/bin");
    supervisor.refresh_health().await;
    assert_eq!(row(&supervisor, "Qwen3-4B").await.needs_engine, None);

    // What the server has stays there.
    supervisor.set_active_model(SERVED).await.unwrap();
    assert!(supervisor.is_external() && calls(root).is_empty());

    let status = supervisor.set_active_model("Qwen3-4B").await.unwrap();
    assert!(!supervisor.is_external() && status.last_error.is_none(), "{status:?}");
    assert_eq!(supervisor.running_engine(), Some(EngineKind::Dade));
    assert_eq!(status.active_model.as_deref(), Some("Qwen3-4B"));
    // The server's model is still offered, as the server's.
    let served = row(&supervisor, SERVED).await;
    assert!(served.item.installed, "{served:?}");
    assert_eq!(served.item.fit_label, "Ready on Didactum Engine");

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
async fn a_model_nothing_here_can_run_is_marked_and_never_blamed_on_omlx() {
    let server = dade_elsewhere().await;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let supervisor = attached(root, &server).with_hf_endpoint(&server.url);
    install_stub(root, "base/bin");
    supervisor.refresh_health().await;

    let inkling = "Inkling-2-Mini-oQ4e-mtp";
    assert_eq!(row(&supervisor, inkling).await.needs_engine, Some("oMLX"));
    let local = row(&supervisor, "gemma-4-12b").await;
    assert!(local.item.installed, "{local:?}");
    assert_eq!(local.needs_engine, Some("oMLX"));

    let error = supervisor.set_active_model("gemma-4-12b").await.unwrap_err();
    assert_eq!(
        error.to_string(),
        "Didactum's engine cannot run Gemma 4 yet; choose another model or install oMLX"
    );
    assert!(supervisor.is_external());
    // Not even fetched: an engine elsewhere cannot run it either.
    let (progress, _) = recorder();
    let error = supervisor
        .download_model(&format!("mlx-community/{inkling}"), progress)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("install oMLX"), "{error}");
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
async fn a_discovered_dade_is_not_mistaken_for_an_outdated_omlx() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().join("base");
    let cli = base.join("oMLX.app/Contents/MacOS/omlx-cli");
    std::fs::create_dir_all(cli.parent().unwrap()).unwrap();
    std::fs::write(
        base.join("oMLX.app/Contents/Info.plist"),
        "<plist><dict><key>CFBundleShortVersionString</key><string>0.8.6</string></dict></plist>",
    )
    .unwrap();
    script(&cli, "#!/bin/sh\n");
    let found = |engine| {
        let config = OmlxConfig::new(&base, dir.path().join("models"));
        OmlxSupervisor::new(config).with_discovered_server(omlx::DiscoveredServer {
            base_url: "http://127.0.0.1:9".into(),
            api_key: None,
            source: "local router".into(),
            version: Some("0.2.3".into()),
            engine,
        })
    };
    assert!(!found(Some(EngineKind::Omlx)).is_external());
    assert!(found(Some(EngineKind::Dade)).is_external());
}

#[tokio::test]
async fn an_unidentified_server_is_not_assumed_to_be_omlx() {
    // A router or proxy: healthy, with nothing that says which engine is behind it.
    let server = dade_elsewhere().await;
    server.json("/health", json!({ "status": "ok" }));
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let supervisor = attached(root, &server).with_hf_endpoint(&server.url);
    install_stub(root, "base/bin");

    let inkling = "Inkling-2-Mini-oQ4e-mtp";
    let repo = format!("mlx-community/{inkling}");
    // Before the first probe and after it, only a proven oMLX would fetch this.
    for probed in [false, true] {
        if probed {
            supervisor.refresh_health().await;
        }
        let row = row(&supervisor, inkling).await;
        assert_eq!(row.needs_engine, Some("oMLX"), "probed={probed}");
        let (progress, _) = recorder();
        let error = supervisor.download_model(&repo, progress).await.unwrap_err();
        assert!(error.to_string().contains("install oMLX"), "{error}");
    }
    let requests = server.requests.lock().unwrap();
    assert!(!requests.iter().any(|r| r.starts_with("/api/models/")), "{requests:?}");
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
fn assert_answering_again(supervisor: &OmlxSupervisor, root: &Path) {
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
    let mut config = OmlxConfig::new(root.join("base"), root.join("models"));
    config.port = 0;
    config.binary_override = Some(root.join("no-omlx"));
    let supervisor = OmlxSupervisor::new(config)
        .with_dade_binary(root.join("base/bin/dade-server"))
        .with_engine_preference(None)
        .with_timeouts(Duration::from_secs(30), Duration::from_millis(500))
        .with_discovered_server(omlx::DiscoveredServer {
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
fn panel_mac(root: &Path, opted_in: bool, fitted: bool) -> OmlxSupervisor {
    model(root, "Qwen3-4B", "qwen3");
    model(root, "gemma-4-12b", "gemma4");
    model(root, "Llama-3.2-3B", "llama");
    std::fs::create_dir_all(root.join("base/panel")).unwrap();
    std::fs::write(root.join("base/ready"), "").unwrap();
    if fitted {
        std::fs::write(root.join("base/panel/panel_fit.json"), "{}").unwrap();
    }
    install_stub(root, "base/bin");
    let mut config = OmlxConfig::new(root.join("base"), root.join("models"));
    config.port = 0;
    config.auto_discover = false;
    config.binary_override = Some(root.join("no-omlx"));
    let hardware = classify_hardware("arm64", "26.1", 16 << 30, Some(0), 500 << 30);
    OmlxSupervisor::with_hardware(config, hardware)
        .with_dade_binary(root.join("base/bin/dade-server"))
        .with_engine_preference(None)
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
