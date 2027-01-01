//! The supervisor driving a mock `dade-server` through the real watchdog.

mod common;

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use common::{recorder, script, Route, Server};
use local_engine::{LocalEngineConfig, LocalEngineSupervisor};
use serde_json::{json, Value};

/// Accepts only a `dade-server` command line. `/health` says loading until `<base>/ready`
/// exists. It also leaves a child that ignores SIGTERM.
const MOCK_DADE: &str = r#"#!/usr/bin/env python3
import http.server, json, os, socketserver, subprocess, sys, threading

# Never outlive a broken test run by long.
expiry = threading.Timer(90, os._exit, [3])
expiry.daemon = True
expiry.start()

argv = sys.argv[1:]
flags = {a: b for a, b in zip(argv, argv[1:]) if a.startswith("--")}
if "--model-dir" not in flags or "--no-ssd-cache" not in argv:
    sys.exit("unknown command line: %r" % argv)
host, port = flags["--host"], int(flags["--port"])
base = os.path.join(os.path.dirname(os.path.abspath(__file__)), "base")
key = os.environ["DADE_API_KEY"]
stubborn = subprocess.Popen(["/bin/sh", "-c", "trap '' TERM; exec /bin/sleep 120"])

class Handler(http.server.BaseHTTPRequestHandler):
    def reply(self, status, body):
        data = json.dumps(body).encode()
        self.send_response(status)
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def do_GET(self):
        if self.path == "/health":
            ready = os.path.exists(os.path.join(base, "ready"))
            self.reply(200 if ready else 503, {"status": "ok" if ready else "loading"})
        elif self.headers.get("Authorization") != "Bearer " + key:
            self.reply(401, {})
        elif self.path == "/v1/models/status":
            self.reply(200, {"models": [{"id": "qwen3-tiny", "loaded": True}]})
        else:
            self.reply(404, {})

class Server(socketserver.ThreadingMixIn, socketserver.TCPServer):
    daemon_threads = True

server = Server((host, port), Handler)
with open(os.path.join(base, "mock.tmp"), "w") as f:
    json.dump({"pid": os.getpid(), "stubborn": stubborn.pid, "args": argv, "key": key}, f)
os.rename(os.path.join(base, "mock.tmp"), os.path.join(base, "mock.json"))
server.serve_forever()
"#;

fn supervisor(root: &Path) -> LocalEngineSupervisor {
    let binary = root.join("mock-dade");
    if !binary.exists() {
        script(&binary, MOCK_DADE);
    }
    let mut config = LocalEngineConfig::new(root.join("base"), root.join("models"));
    config.port = 0;
    config.binary_override = Some(binary);
    LocalEngineSupervisor::new(config).with_timeouts(Duration::from_secs(30), Duration::from_millis(500))
}

fn mock_report(root: &Path) -> Value {
    serde_json::from_slice(&std::fs::read(root.join("base/mock.json")).unwrap()).unwrap()
}

/// Watchdog, mock server and the mock's own child.
fn tree(supervisor: &LocalEngineSupervisor, root: &Path) -> [u32; 3] {
    let (watchdog, local_engine) = supervisor.process_ids().unwrap();
    let report = mock_report(root);
    assert_eq!(report["pid"], local_engine);
    [watchdog, local_engine, report["stubborn"].as_u64().unwrap() as u32]
}

#[allow(unsafe_code)]
fn alive(pid: u32) -> bool {
    // SAFETY: signal 0 only tests for existence.
    unsafe { libc::kill(pid as i32, 0) == 0 }
}

fn wait_until(what: &str, mut condition: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !condition() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[tokio::test]
async fn runs_the_server_from_loading_to_stopped_without_leftovers() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let supervisor = supervisor(root);

    let status = supervisor.start().await.unwrap();
    assert!(status.running && status.loading, "{status:?}");
    // 503 "loading" is preloading, not a failure.
    let status = supervisor.refresh_health().await;
    assert!(
        status.running && status.loading && status.last_error.is_none(),
        "{status:?}"
    );

    std::fs::write(root.join("base/ready"), "").unwrap();
    let status = supervisor.refresh_health().await;
    assert!(status.running && !status.loading, "{status:?}");
    // Needs the right bearer key, so this also proves the key was accepted.
    assert_eq!(status.loaded_models, ["qwen3-tiny"]);

    let key = supervisor.api_key().unwrap();
    let report = mock_report(root);
    assert!(key.len() > 40);
    assert_eq!(report["key"], key.as_str());
    assert!(!report["args"].to_string().contains(&key));
    let first = tree(&supervisor, root);

    // Going online leaves the engine running: nothing about it changes.
    supervisor.set_offline_mode(false).await.unwrap();
    assert_eq!(tree(&supervisor, root), first);

    // Every launch mints a new key.
    supervisor.stop().await.unwrap();
    std::fs::remove_file(root.join("base/mock.json")).unwrap();
    supervisor.start().await.unwrap();
    wait_until("restarted mock", || root.join("base/mock.json").exists());
    assert!(
        first.iter().all(|&pid| !alive(pid)),
        "restart left {first:?}"
    );
    assert_ne!(mock_report(root)["key"], key.as_str());

    let second = tree(&supervisor, root);
    assert!(second.iter().all(|&pid| alive(pid)));
    supervisor.stop().await.unwrap();
    // No polling: when stop returns, everything is already gone.
    assert!(
        second.iter().all(|&pid| !alive(pid)),
        "orphans of {second:?}"
    );
    let status = supervisor.status();
    assert!(!status.running && status.base_url.is_none() && supervisor.api_key().is_none());
}

#[tokio::test]
async fn closing_the_watchdog_pipe_takes_the_whole_tree_down() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let supervisor = supervisor(root);
    supervisor.start().await.unwrap();
    let pids = tree(&supervisor, root);
    assert!(pids.iter().all(|&pid| alive(pid)));

    supervisor.close_watchdog_stdin();

    wait_until("the tree to exit", || {
        supervisor.status(); // reaps the watchdog
        pids.iter().all(|&pid| !alive(pid))
    });
    let status = supervisor.status();
    assert!(!status.running && status.last_error.is_some(), "{status:?}");
}

#[tokio::test]
async fn stop_cancels_a_start_that_is_still_waiting() {
    let dir = tempfile::tempdir().unwrap();
    // Never opens its port, like an engine stuck while loading.
    script(
        &dir.path().join("mock-dade"),
        "#!/bin/sh\nexec /bin/sleep 60\n",
    );
    let supervisor = supervisor(dir.path());
    let starting = tokio::spawn({
        let supervisor = supervisor.clone();
        async move { supervisor.start().await }
    });
    while supervisor.process_ids().is_none() {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let (watchdog, local_engine) = supervisor.process_ids().unwrap();

    let stopped = tokio::time::timeout(Duration::from_secs(15), supervisor.stop()).await;

    stopped
        .expect("stop waited for the start to time out")
        .unwrap();
    assert!(!alive(watchdog) && !alive(local_engine));
    assert!(starting.await.unwrap().is_err());
    let status = supervisor.status();
    assert!(!status.running && status.last_error.is_none(), "{status:?}");
}

/// The real scar: the app is SIGKILLed and runs no cleanup of its own. This test
/// re-runs itself as that app.
#[tokio::test]
async fn sigkill_of_the_app_leaves_no_orphans() {
    const APP_ROOT: &str = "LOCAL_ENGINE_TEST_APP_ROOT";
    if let Some(root) = std::env::var_os(APP_ROOT).map(PathBuf::from) {
        let supervisor = supervisor(&root);
        supervisor.start().await.unwrap();
        let pids = serde_json::to_string(&tree(&supervisor, &root)).unwrap();
        std::fs::write(root.join("pids.tmp"), pids).unwrap();
        std::fs::rename(root.join("pids.tmp"), root.join("pids.json")).unwrap();
        // Bounded, in case the parent test dies before killing us.
        tokio::time::sleep(Duration::from_secs(60)).await;
        return;
    }

    let dir = tempfile::tempdir().unwrap();
    let mut app = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "sigkill_of_the_app_leaves_no_orphans"])
        .env(APP_ROOT, dir.path())
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let report = dir.path().join("pids.json");
    wait_until("the app to start the engine", || report.exists());
    let pids: [u32; 3] = serde_json::from_slice(&std::fs::read(report).unwrap()).unwrap();
    assert!(pids.iter().all(|&pid| alive(pid)));

    app.kill().unwrap(); // SIGKILL
    app.wait().unwrap();

    wait_until("the orphans to exit", || {
        pids.iter().all(|&pid| !alive(pid))
    });
}

fn launches(base: &Path) -> Vec<Value> {
    std::fs::read_to_string(base.join("launches.jsonl"))
        .unwrap_or_default()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

/// Writes 40 lines (one quoting its API key) and exits 7 before ever listening.
const CRASHING_DADE: &str = "#!/bin/sh\ni=0\nwhile [ $i -lt 40 ]; do echo \"boot step $i\" >&2; i=$((i+1)); done\necho \"Traceback: key=$DADE_API_KEY\" >&2\nexit 7\n";

#[tokio::test]
async fn a_crash_hands_the_observer_the_last_30_log_lines() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let binary = root.join("crashing-dade");
    script(&binary, CRASHING_DADE);
    let mut config = LocalEngineConfig::new(root.join("base"), root.join("models"));
    config.port = 0;
    config.binary_override = Some(binary);
    let supervisor =
        LocalEngineSupervisor::new(config).with_timeouts(Duration::from_secs(30), Duration::from_millis(500));
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    {
        let (seen, ring) = (seen.clone(), supervisor.log_ring());
        supervisor.set_fault_observer(std::sync::Arc::new(move |fault| {
            seen.lock().unwrap().push((fault, ring.snapshot()));
        }));
    }

    assert!(supervisor.start().await.is_err());

    let seen = seen.lock().unwrap();
    let (fault, lines) = seen.first().expect("the crash was reported");
    assert!(matches!(fault, local_engine::LocalEngineFault::CrashExit { exit_code: Some(7), .. }), "{fault:?}");
    assert_eq!(lines.len(), local_engine::LOG_RING_LINES);
    let exited = format!("{} {} Engine exited: code=7 signal=- uptime_s=0", protocol::brand::MARK, protocol::brand::DISPLAY);
    assert_eq!(*lines.last().unwrap(), exited);
    assert_eq!(lines[lines.len() - 2], "Traceback: key=<api-key>", "the minted key never survives");
    assert!(lines.iter().any(|l| l == "boot step 39"));
    assert_eq!(supervisor.recent_logs(), *lines);
}

const SWAP_DADE: &str = r#"#!/usr/bin/env python3
import http.server, json, os, socketserver, sys, threading

t = threading.Timer(30, os._exit, [3])
t.daemon = True
t.start()

argv = sys.argv[1:]
flags = {a: b for a, b in zip(argv, argv[1:]) if a.startswith("--")}
if "--model-dir" not in flags or "--no-ssd-cache" not in argv:
    sys.exit("unknown command line: %r" % argv)
host, port = flags["--host"], int(flags["--port"])
base = os.path.join(os.path.dirname(os.path.abspath(__file__)), "base")
key = os.environ["DADE_API_KEY"]
state = {"loaded": ["qwen3-a"]}
log_path = os.path.join(base, "requests.jsonl")

def record(method, path):
    with open(log_path, "a") as f:
        f.write(json.dumps({"method": method, "path": path}) + "\n")

class H(http.server.BaseHTTPRequestHandler):
    def reply(self, status, body):
        data = json.dumps(body).encode()
        self.send_response(status)
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)
    def do_GET(self):
        if self.path == "/health":
            self.reply(200, {"status": "healthy"})
        elif self.headers.get("Authorization") != "Bearer " + key:
            self.reply(401, {})
        elif self.path == "/v1/models/status":
            self.reply(200, {"models": [{"id": m, "loaded": True} for m in state["loaded"]]})
        elif self.path.endswith("/plan") and os.path.exists(os.path.join(base, "plans")):
            with open(os.path.join(base, "plans")) as f:
                self.reply(200, json.loads(f.read() or "{}"))
        else:
            self.reply(404, {})
    def do_POST(self):
        if self.headers.get("Authorization") != "Bearer " + key:
            self.reply(401, {})
            return
        record("POST", self.path)
        if self.path.startswith("/v1/models/") and self.path.endswith("/unload"):
            mid = self.path[len("/v1/models/"):-len("/unload")]
            state["loaded"] = [m for m in state["loaded"] if m != mid]
            self.reply(200, {"status": "unloaded", "model": mid})
        elif self.path.startswith("/v1/models/") and self.path.endswith("/load"):
            mid = self.path[len("/v1/models/"):-len("/load")]
            if mid == "qwen3-broken":
                self.reply(500, {"detail": "broken weights"})
                return
            if mid not in state["loaded"]:
                state["loaded"].append(mid)
            self.reply(200, {"status": "loaded", "model": mid})
        else:
            self.reply(404, {})

class S(socketserver.ThreadingMixIn, socketserver.TCPServer):
    daemon_threads = True

S((host, port), H).serve_forever()
"#;

#[tokio::test]
async fn set_active_model_auto_starts_and_unloads_previous_model_before_loading_new_one() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let base = root.join("base");
    let models = root.join("models");
    let binary = root.join("swap-mock-dade");
    script(&binary, SWAP_DADE);

    let mut config = LocalEngineConfig::new(&base, &models);
    config.port = 0;
    config.binary_override = Some(binary);
    let sup = LocalEngineSupervisor::new(config)
        .with_timeouts(Duration::from_secs(30), Duration::from_millis(500));

    // Auto-start: calling set_active_model while stopped launches the engine and loads qwen3-a.
    assert!(!sup.status().running);
    let status = sup.set_active_model("qwen3-a").await.unwrap();
    assert!(status.running);
    assert_eq!(status.active_model.as_deref(), Some("qwen3-a"));
    assert_eq!(status.loaded_models, ["qwen3-a"]);

    // Switching from qwen3-a -> qwen3-b MUST unload qwen3-a BEFORE loading qwen3-b.
    let status = sup.set_active_model("qwen3-b").await.unwrap();
    assert_eq!(status.active_model.as_deref(), Some("qwen3-b"));
    assert_eq!(status.loaded_models, ["qwen3-b"]);

    let reqs: Vec<String> = std::fs::read_to_string(base.join("requests.jsonl"))
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str::<Value>(l).unwrap()["path"].as_str().unwrap().to_string())
        .collect();
    let unload_pos = reqs
        .iter()
        .position(|p| p == "/v1/models/qwen3-a/unload")
        .expect("must unload qwen3-a before loading qwen3-b");
    let load_b_pos = reqs
        .iter()
        .position(|p| p == "/v1/models/qwen3-b/load")
        .expect("must load qwen3-b");
    assert!(
        unload_pos < load_b_pos,
        "unload ({unload_pos}) must happen before load ({load_b_pos}): {reqs:?}"
    );

    sup.stop().await.unwrap();
}

#[tokio::test]
async fn a_failed_switch_puts_back_only_what_was_taken_out() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().join("base");
    let binary = dir.path().join("swap-mock-dade");
    script(&binary, SWAP_DADE);
    let mut config = LocalEngineConfig::new(&base, dir.path().join("models"));
    config.port = 0;
    config.binary_override = Some(binary);
    let sup = LocalEngineSupervisor::new(config)
        .with_timeouts(Duration::from_secs(30), Duration::from_millis(500));
    sup.set_active_model("qwen3-a").await.unwrap();

    let log = base.join("requests.jsonl");
    let (unload, broken, load) =
        ("/v1/models/qwen3-a/unload", "/v1/models/qwen3-broken/load", "/v1/models/qwen3-a/load");
    // An older engine has no plan to ask for; one that plans keeps answering with the model it has.
    for (plans, expected) in [(false, vec![unload, broken, load]), (true, vec![broken])] {
        if plans {
            std::fs::write(base.join("plans"), "").unwrap();
        }
        std::fs::write(&log, "").unwrap();
        sup.set_active_model("qwen3-broken").await.unwrap_err();
        let text = std::fs::read_to_string(&log).unwrap();
        let asked: Vec<Value> = text.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
        let asked: Vec<&str> = asked.iter().map(|r| r["path"].as_str().unwrap()).collect();
        assert_eq!(asked, expected, "plans: {plans}");
    }
    sup.stop().await.unwrap();
}

#[tokio::test]
async fn a_switch_the_server_has_no_room_for_leaves_the_answering_model_alone() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().join("base");
    let binary = dir.path().join("swap-mock-dade");
    script(&binary, SWAP_DADE);
    let mut config = LocalEngineConfig::new(&base, dir.path().join("models"));
    config.port = 0;
    config.binary_override = Some(binary);
    let sup = LocalEngineSupervisor::new(config)
        .with_timeouts(Duration::from_secs(30), Duration::from_millis(500));
    sup.set_active_model("qwen3-a").await.unwrap();

    let log = base.join("requests.jsonl");
    std::fs::write(&log, "").unwrap();
    let said = "Model 'qwen3-b' (21.92GB) does not fit under the dynamic memory ceiling (15.06GB).";
    for plan in [
        json!({ "fit_class": "needs_more_memory", "reason": said }),
        json!({ "fits": false, "detail": said }),
        json!({ "can_load": false, "message": said }),
    ] {
        std::fs::write(base.join("plans"), plan.to_string()).unwrap();
        let refused = sup.set_active_model("qwen3-b").await.unwrap_err().to_string();
        assert!(refused.contains("needs 21.9 GB, 15.1 GB available"), "{plan}: {refused}");
    }
    assert_eq!(std::fs::read_to_string(&log).unwrap(), "", "nothing was unloaded or loaded");
    let status = sup.refresh_health().await;
    assert_eq!(status.active_model.as_deref(), Some("qwen3-a"));
    assert_eq!(status.loaded_models, ["qwen3-a"]);

    // A plan that fits goes ahead, and the server makes the room.
    std::fs::write(base.join("plans"), json!({ "fit_class": "fits", "fits": true }).to_string()).unwrap();
    sup.set_active_model("qwen3-b").await.unwrap();
    assert!(!std::fs::read_to_string(&log).unwrap().contains("/unload"));
    sup.stop().await.unwrap();
}

#[tokio::test]
async fn set_active_model_retries_once_after_507_oom_by_unloading_previous_model() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let base_url = format!("http://{addr}");

    let events = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let unloaded_a = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let events_srv = std::sync::Arc::clone(&events);
    let unloaded_srv = std::sync::Arc::clone(&unloaded_a);

    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let ev = std::sync::Arc::clone(&events_srv);
            let unloaded = std::sync::Arc::clone(&unloaded_srv);
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).await.unwrap_or(0);
                if n == 0 {
                    return;
                }
                let head = String::from_utf8_lossy(&buf[..n]);
                let first = head.lines().next().unwrap_or("");
                let mut parts = first.split_whitespace();
                let method = parts.next().unwrap_or("");
                let path = parts.next().unwrap_or("");
                let (code, reason, body) = match (method, path) {
                    ("GET", "/health") => (200, "OK", r#"{"status":"healthy"}"#.to_string()),
                    ("GET", "/v1/models/status") => {
                        let loaded = if unloaded.load(std::sync::atomic::Ordering::SeqCst) {
                            "model-b"
                        } else {
                            "model-a"
                        };
                        (
                            200,
                            "OK",
                            format!(r#"{{"models":[{{"id":"{loaded}","loaded":true}}]}}"#),
                        )
                    }
                    ("POST", "/v1/models/model-a/unload") => {
                        ev.lock().unwrap().push("unload:model-a".to_string());
                        unloaded.store(true, std::sync::atomic::Ordering::SeqCst);
                        (200, "OK", r#"{"status":"unloaded"}"#.to_string())
                    }
                    ("POST", "/v1/models/model-b/load") => {
                        if !unloaded.load(std::sync::atomic::Ordering::SeqCst) {
                            ev.lock().unwrap().push("load:model-b:507".to_string());
                            (
                                507,
                                "Insufficient Storage",
                                r#"{"detail":"not enough memory while model-a is loaded"}"#
                                    .to_string(),
                            )
                        } else {
                            ev.lock().unwrap().push("load:model-b:200".to_string());
                            (200, "OK", r#"{"status":"loaded"}"#.to_string())
                        }
                    }
                    _ => (404, "Not Found", r#"{}"#.to_string()),
                };
                let resp = format!(
                    "HTTP/1.1 {code} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes()).await;
            });
        }
    });

    let root = tempfile::tempdir().unwrap();
    let mut cfg = LocalEngineConfig::new(root.path().join("base"), root.path().join("models"));
    cfg.external_base_url = Some(base_url);
    let sup = LocalEngineSupervisor::new(cfg);

    // Seed initial active/loaded model as model-a.
    let initial = sup.refresh_health().await;
    assert_eq!(initial.active_model.as_deref(), Some("model-a"));

    // Switching to model-b hits 507 first, unloads model-a, and succeeds on retry.
    let switched = sup.set_active_model("model-b").await.unwrap();
    assert_eq!(switched.active_model.as_deref(), Some("model-b"));
    assert_eq!(switched.loaded_models, ["model-b"]);
    assert_eq!(
        *events.lock().unwrap(),
        vec!["load:model-b:507", "unload:model-a", "load:model-b:200"]
    );
}

#[tokio::test]
async fn set_active_model_507_retry_unloads_all_other_loaded_models_on_external_server() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let base_url = format!("http://{addr}");

    let unloaded = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let unloaded_srv = std::sync::Arc::clone(&unloaded);

    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let unloaded = std::sync::Arc::clone(&unloaded_srv);
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).await.unwrap_or(0);
                if n == 0 {
                    return;
                }
                let head = String::from_utf8_lossy(&buf[..n]);
                let first = head.lines().next().unwrap_or("");
                let mut parts = first.split_whitespace();
                let method = parts.next().unwrap_or("");
                let path = parts.next().unwrap_or("");
                let (code, reason, body) = match (method, path) {
                    ("GET", "/health") => (200, "OK", r#"{"status":"healthy"}"#.to_string()),
                    ("GET", "/v1/models/status") => {
                        let done = {
                            let u = unloaded.lock().unwrap();
                            u.iter().any(|m| m == "model-a") && u.iter().any(|m| m == "model-c")
                        };
                        let models = if done {
                            r#"[{"id":"model-b","loaded":true}]"#
                        } else {
                            r#"[{"id":"model-a","loaded":true},{"id":"model-c","loaded":true}]"#
                        };
                        (200, "OK", format!(r#"{{"models":{models}}}"#))
                    }
                    ("POST", "/v1/models/model-a/unload") => {
                        unloaded.lock().unwrap().push("model-a".into());
                        (200, "OK", r#"{"status":"unloaded"}"#.to_string())
                    }
                    ("POST", "/v1/models/model-c/unload") => {
                        unloaded.lock().unwrap().push("model-c".into());
                        (200, "OK", r#"{"status":"unloaded"}"#.to_string())
                    }
                    ("POST", "/v1/models/model-b/load") => {
                        let freed_both = {
                            let u = unloaded.lock().unwrap();
                            u.iter().any(|m| m == "model-a") && u.iter().any(|m| m == "model-c")
                        };
                        if freed_both {
                            (200, "OK", r#"{"status":"loaded"}"#.to_string())
                        } else {
                            (
                                507,
                                "Insufficient Storage",
                                r#"{"detail":"both model-a and model-c must be unloaded"}"#
                                    .to_string(),
                            )
                        }
                    }
                    _ => (404, "Not Found", r#"{}"#.to_string()),
                };
                let resp = format!(
                    "HTTP/1.1 {code} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes()).await;
            });
        }
    });

    let root = tempfile::tempdir().unwrap();
    let mut cfg = LocalEngineConfig::new(root.path().join("base"), root.path().join("models"));
    cfg.external_base_url = Some(base_url);
    let sup = LocalEngineSupervisor::new(cfg);

    let initial = sup.refresh_health().await;
    assert_eq!(initial.loaded_models, ["model-a", "model-c"]);

    let switched = sup.set_active_model("model-b").await.unwrap();
    assert_eq!(switched.active_model.as_deref(), Some("model-b"));
    assert_eq!(switched.loaded_models, ["model-b"]);
    let unloaded = unloaded.lock().unwrap();
    assert!(unloaded.iter().any(|m| m == "model-a"), "{unloaded:?}");
    assert!(unloaded.iter().any(|m| m == "model-c"), "{unloaded:?}");
}

#[tokio::test]
async fn a_connected_server_falls_back_to_direct_download_when_admin_unsupported() {
    let root = tempfile::tempdir().unwrap();
    let models = root.path().join("models");

    // The connected server does NOT expose /admin/api/models/download (returns 404).
    let ext = Server::start().await;
    ext.json("/health", json!({"status": "healthy"}));
    ext.json(
        "/v1/models/status",
        json!({"models": [{"id": "existing-model", "loaded": true}]}),
    );

    // Loopback Hugging Face endpoint serving a small valid model repository.
    let hf = Server::start().await;
    let config_bytes = br#"{"model_type":"gemma4"}"#;
    let weights_bytes = b"gemma4-weights-0123456789";
    hf.json(
        "/api/models/lmstudio-community/gemma-4-12B-it-MLX-4bit/revision/main",
        json!({"sha": "deadbeef"}),
    );
    hf.json(
        "/api/models/lmstudio-community/gemma-4-12B-it-MLX-4bit/tree/deadbeef?recursive=true",
        json!([
            {"type": "file", "path": "config.json", "size": config_bytes.len()},
            {"type": "file", "path": "model.safetensors", "size": weights_bytes.len()},
        ]),
    );
    hf.put(
        "/lmstudio-community/gemma-4-12B-it-MLX-4bit/resolve/deadbeef/config.json",
        Route::Body(config_bytes.to_vec()),
    );
    hf.put(
        "/lmstudio-community/gemma-4-12B-it-MLX-4bit/resolve/deadbeef/model.safetensors",
        Route::Body(weights_bytes.to_vec()),
    );

    let mut cfg = LocalEngineConfig::new(root.path().join("base"), &models);
    cfg.external_base_url = Some(ext.url.clone());
    let sup = LocalEngineSupervisor::new(cfg).with_hf_endpoint(&hf.url);
    assert!(sup.refresh_health().await.running);

    let (progress, events) = recorder();
    sup.download_model("lmstudio-community/gemma-4-12B-it-MLX-4bit", progress)
        .await
        .expect("a connected server should fall back to direct download on AdminOutcome::Unsupported");

    let dest = models.join("lmstudio-community/gemma-4-12B-it-MLX-4bit");
    assert!(dest.join("config.json").is_file());
    assert_eq!(
        std::fs::read(dest.join("model.safetensors")).unwrap(),
        weights_bytes
    );
    assert!(events.lock().unwrap().last().unwrap().done);
}

#[tokio::test]
async fn set_active_model_resolves_owner_prefixed_id_from_v1_models() {
    let root = tempfile::tempdir().unwrap();
    let ext = Server::start().await;
    ext.json("/health", json!({"status": "healthy"}));
    ext.json(
        "/v1/models/status",
        json!({"models": [
            {"id": "Inkling-2-Mini-4bit", "loaded": true},
            {"id": "lmstudio-community/gemma-4-12B-it-MLX-4bit", "loaded": false}
        ]}),
    );
    ext.json(
        "/v1/models",
        json!({"data": [
            {"id": "Inkling-2-Mini-4bit"},
            {"id": "lmstudio-community/gemma-4-12B-it-MLX-4bit"}
        ]}),
    );
    ext.json(
        "/v1/models/lmstudio-community%2Fgemma-4-12B-it-MLX-4bit/load",
        json!({"status": "ok"}),
    );

    let mut cfg = LocalEngineConfig::new(root.path().join("base"), root.path().join("models"));
    cfg.external_base_url = Some(ext.url.clone());
    let sup = LocalEngineSupervisor::new(cfg);
    let status = sup.refresh_health().await;
    assert!(status.running);
    assert_eq!(status.loaded_models, ["Inkling-2-Mini-4bit"]);
    assert_eq!(
        sup.server_models(),
        ["Inkling-2-Mini-4bit", "lmstudio-community/gemma-4-12B-it-MLX-4bit"]
    );

    // Caller passes leaf catalog ID; supervisor resolves canonical owner-prefixed server ID.
    let switched = sup
        .set_active_model("gemma-4-12B-it-MLX-4bit")
        .await
        .expect("should resolve owner-prefixed server model ID");
    let reqs = ext.requests.lock().unwrap().clone();
    assert!(
        reqs.iter()
            .any(|p| p == "/v1/models/lmstudio-community%2Fgemma-4-12B-it-MLX-4bit/load"),
        "expected load of canonical owner-prefixed ID, got requests: {reqs:?}"
    );
    assert!(switched.running);
}

const RELOAD_DENIED_DADE: &str = r#"#!/usr/bin/env python3
import http.server, json, os, socketserver, sys, threading

t = threading.Timer(30, os._exit, [3]); t.daemon = True; t.start()
argv = sys.argv[1:]
flags = {a: b for a, b in zip(argv, argv[1:]) if a.startswith("--")}
if "--model-dir" not in flags or "--no-ssd-cache" not in argv:
    sys.exit("unknown command line: %r" % argv)
host, port = flags["--host"], int(flags["--port"])
base = os.path.join(os.path.dirname(os.path.abspath(__file__)), "base")
key = os.environ["DADE_API_KEY"]
model_dir = flags["--model-dir"]

# Snapshot models visible at startup only (simulating /admin/api/reload returning 401).
discovered = []
for root_d, dirs, files in os.walk(model_dir):
    if "config.json" in files:
        discovered.append(os.path.basename(root_d))
state = {"loaded": discovered[:1] or ["qwen3-local"], "discovered": discovered or ["qwen3-local"]}
with open(os.path.join(base, "launches.jsonl"), "a") as f:
    f.write(json.dumps({"discovered": state["discovered"]}) + "\n")

class H(http.server.BaseHTTPRequestHandler):
    def reply(self, code, body):
        data = json.dumps(body).encode()
        self.send_response(code)
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)
    def do_GET(self):
        if self.path == "/v1/models/status" and self.headers.get("Authorization") != "Bearer " + key:
            return self.reply(401, {})
        if self.path == "/health":
            self.reply(200, {"status": "healthy"})
        elif self.path == "/v1/models/status":
            self.reply(200, {"models": [{"id": m, "loaded": m in state["loaded"]} for m in state["discovered"]]})
        elif self.path == "/v1/models":
            self.reply(200, {"data": [{"id": m} for m in state["discovered"]]})
        else:
            self.reply(404, {})
    def do_POST(self):
        if self.path == "/admin/api/reload":
            self.reply(401, {"detail": "admin auth required"})
            return
        if self.path.startswith("/v1/models/") and self.path.endswith("/load"):
            mid = self.path[len("/v1/models/"):-len("/load")]
            if mid in state["discovered"]:
                state["loaded"] = [mid]
                self.reply(200, {"status": "ok", "model_id": mid})
            else:
                self.reply(404, {"detail": f"Model not found: {mid}"})
        else:
            self.reply(404, {})

class S(socketserver.ThreadingMixIn, socketserver.TCPServer):
    daemon_threads = True
S((host, port), H).serve_forever()
"#;

#[tokio::test]
async fn set_active_model_restarts_the_engine_when_reload_returns_401() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let base = root.join("base");
    let models = root.join("models");
    let binary = root.join("reload-denied-dade");
    script(&binary, RELOAD_DENIED_DADE);

    let mut cfg = LocalEngineConfig::new(&base, &models);
    cfg.port = 0;
    cfg.binary_override = Some(binary);
    let sup = LocalEngineSupervisor::new(cfg)
        .with_timeouts(Duration::from_secs(30), Duration::from_millis(500));

    let started = sup.start().await.unwrap();
    assert!(started.running);
    assert_eq!(launches(&base).len(), 1);

    // Simulate a new model landing in models_dir after boot (e.g., direct HF download).
    let late_dir = models.join("mlx-community/gemma-3-12b-it-4bit");
    std::fs::create_dir_all(&late_dir).unwrap();
    std::fs::write(late_dir.join("config.json"), br#"{"model_type":"gemma3"}"#).unwrap();
    std::fs::write(late_dir.join("model.safetensors"), b"fake-weights").unwrap();

    // /admin/api/reload returns 401 -> the engine restarts, rescans models_dir, and loads 200.
    let switched = sup
        .set_active_model("gemma-3-12b-it-4bit")
        .await
        .expect("the engine should restart to rescan when reload returns 401");
    assert_eq!(launches(&base).len(), 2);
    assert_eq!(
        switched.active_model.as_deref(),
        Some("gemma-3-12b-it-4bit")
    );

    sup.stop().await.unwrap();
}

/* ---- Issue #64: a model server someone else runs, with or without an API key ---- */

/// A running model server on loopback, discovered the way Didactum finds one, with the keys
/// `home` holds (`~/.omlx/settings.json`, ...) and `extra` tried first.
async fn discovered_external(
    server: &Server,
    home: &Path,
    extra: &[&str],
) -> (LocalEngineSupervisor, std::sync::Arc<std::sync::Mutex<Vec<local_engine::LocalEngineFault>>>, tempfile::TempDir) {
    server.json("/health", json!({"status": "healthy", "default_model": "Qwen4-35B-A3B-4bit"}));
    server.json(
        "/v1/models/status",
        json!({"models": [{"id": "Qwen4-35B-A3B-4bit", "loaded": true}]}),
    );
    server.json("/v1/models", json!({"object": "list", "data": [{"id": "Qwen4-35B-A3B-4bit"}]}));
    let mut api_keys: Vec<String> = extra.iter().map(|k| k.to_string()).collect();
    api_keys.extend(local_engine::api_keys_in_home(home));
    let root = tempfile::tempdir().unwrap();
    let mut config = LocalEngineConfig::new(root.path().join("local-engine"), root.path().join("models"));
    config.auto_discover = true;
    let supervisor = LocalEngineSupervisor::new(config).with_discovery_candidates(vec![
        local_engine::DiscoveryCandidate {
            base_url: server.url.clone(),
            api_keys,
            source: "running server".into(),
        },
    ]);
    let faults = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let sink = faults.clone();
    supervisor.set_fault_observer(std::sync::Arc::new(move |f| sink.lock().unwrap().push(f)));
    (supervisor, faults, root)
}

fn server_settings(home: &Path, settings: Value) {
    std::fs::create_dir_all(home.join(".omlx")).unwrap();
    std::fs::write(home.join(".omlx/settings.json"), settings.to_string()).unwrap();
}

#[tokio::test]
async fn external_server_keyed_in_its_settings_authenticates_by_itself() {
    let home = tempfile::tempdir().unwrap();
    server_settings(home.path(), json!({"version": 1, "auth": {"api_key": "sk-local-engine-app"}}));
    std::fs::write(home.path().join(".omlx/lan.key"), "some-other-key\n").unwrap();
    let server = Server::start().await;
    server.require_bearer("sk-local-engine-app");
    // A stale environment key is tried first and refused; the settings key is adopted.
    let (supervisor, faults, _root) =
        discovered_external(&server, home.path(), &["stale-env-key"]).await;

    let status = supervisor.refresh_health().await;
    assert!(status.running && status.last_error.is_none(), "{status:?}");
    assert_eq!(status.active_model.as_deref(), Some("Qwen4-35B-A3B-4bit"));
    assert_eq!(supervisor.api_key().as_deref(), Some("sk-local-engine-app"));
    assert!(faults.lock().unwrap().is_empty());
}

#[tokio::test]
async fn keyless_external_server_is_sent_no_bearer() {
    let home = tempfile::tempdir().unwrap();
    let server = Server::start().await;
    let (supervisor, faults, _root) = discovered_external(&server, home.path(), &[]).await;

    let status = supervisor.refresh_health().await;
    assert!(status.running && status.last_error.is_none(), "{status:?}");
    assert_eq!(supervisor.api_key(), None);
    assert!(faults.lock().unwrap().is_empty());
    let heads = server.heads.lock().unwrap();
    assert!(!heads.is_empty());
    assert!(heads.iter().all(|h| !h.contains("authorization:")), "{heads:?}");
}

#[tokio::test]
async fn external_server_refusing_every_key_reports_auth401_with_a_way_out() {
    let home = tempfile::tempdir().unwrap();
    server_settings(home.path(), json!({"api_key": "sk-old"}));
    let server = Server::start().await;
    server.require_bearer("sk-current");
    let (supervisor, faults, _root) = discovered_external(&server, home.path(), &[]).await;

    let status = supervisor.refresh_health().await;
    // Found, not hidden: the learner sees the server and what to do about the key.
    assert_eq!(status.base_url.as_deref(), Some(server.url.as_str()));
    assert_eq!(status.last_error.as_deref(), Some(local_engine::SERVER_KEY_REJECTED));
    assert!(status.last_error.unwrap().contains("API key"));
    assert!(matches!(faults.lock().unwrap().as_slice(), [local_engine::LocalEngineFault::Auth401]));

    // Reported once, not on every poll.
    supervisor.refresh_health().await;
    assert_eq!(faults.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn a_key_the_user_enters_overrides_discovery() {
    let home = tempfile::tempdir().unwrap();
    server_settings(home.path(), json!({"auth": {"api_key": "sk-old"}}));
    let server = Server::start().await;
    server.require_bearer("sk-entered");
    let (supervisor, _faults, _root) = discovered_external(&server, home.path(), &[]).await;
    assert!(supervisor.refresh_health().await.last_error.is_some());

    supervisor.set_external_api_key(Some("  sk-entered \n".into()));
    let status = supervisor.refresh_health().await;
    assert!(status.running && status.last_error.is_none(), "{status:?}");
    assert_eq!(supervisor.api_key().as_deref(), Some("sk-entered"));
    assert!(supervisor.has_user_api_key());

    // Clearing it goes back to what discovery found.
    supervisor.set_external_api_key(Some("   ".into()));
    assert_eq!(supervisor.api_key().as_deref(), Some("sk-old"));
}

#[tokio::test]
async fn choosing_a_local_model_sets_a_server_aside_and_starts_the_engine() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let base = root.join("base");
    let models = root.join("models");
    let binary = root.join("local-dade");
    script(&binary, SWAP_DADE);

    // A local model the connected server does not know about.
    let qwen_dir = models.join("Qwen4-35B-A3B-oQ4e-mtp");
    std::fs::create_dir_all(&qwen_dir).unwrap();
    std::fs::write(qwen_dir.join("config.json"), r#"{"model_type":"qwen4_moe"}"#).unwrap();
    std::fs::write(qwen_dir.join("model.safetensors"), b"weights").unwrap();
    std::fs::create_dir_all(&base).unwrap();
    std::fs::create_dir_all(base.join("bin")).unwrap();
    script(&base.join("bin/dade-server"), &SWAP_DADE.replace(
        r#"os.path.join(os.path.dirname(os.path.abspath(__file__)), "base")"#,
        r#"os.path.dirname(os.path.dirname(os.path.abspath(__file__)))"#,
    ));

    let external = Server::start().await;
    external.json("/health", json!({"status": "healthy", "default_model": "served-only"}));
    external.json(
        "/v1/models/status",
        json!({"models": [{"id": "served-only", "loaded": true}]}),
    );

    let discovered = local_engine::DiscoveredServer {
        base_url: external.url.clone(),
        api_key: None,
        source: "local router".into(),
        version: None,
        engine: None,
    };
    let candidate = local_engine::DiscoveryCandidate {
        base_url: external.url.clone(),
        source: "local router".into(),
        api_keys: vec![],
    };
    let mut cfg = LocalEngineConfig::new(&base, &models);
    cfg.port = 0;
    cfg.auto_discover = true;
    let sup = LocalEngineSupervisor::new(cfg)
        .with_timeouts(Duration::from_secs(30), Duration::from_millis(500))
        .with_discovered_server(discovered)
        .with_discovery_candidates(vec![candidate]);

    let initial = sup.refresh_health().await;
    assert_eq!(initial.base_url.as_deref(), Some(external.url.as_str()));
    assert_eq!(initial.active_model.as_deref(), Some("served-only"));

    let switched = sup.set_active_model("Qwen4-35B-A3B-oQ4e-mtp").await.unwrap();
    assert!(switched.running && switched.last_error.is_none(), "{switched:?}");
    assert_ne!(switched.base_url.as_deref(), Some(external.url.as_str()));
    assert_eq!(switched.active_model.as_deref(), Some("Qwen4-35B-A3B-oQ4e-mtp"));

    // Later polls stay on the built-in engine.
    let after_poll = sup.refresh_health().await;
    assert_ne!(after_poll.base_url.as_deref(), Some(external.url.as_str()));
    assert_eq!(after_poll.active_model.as_deref(), Some("Qwen4-35B-A3B-oQ4e-mtp"));
    sup.stop().await.unwrap();

    // Choosing an on-device model sets aside a configured server too.
    let mut explicit_cfg = LocalEngineConfig::new(&base, &models);
    explicit_cfg.port = 0;
    explicit_cfg.external_base_url = Some(external.url.clone());
    explicit_cfg.binary_override = Some(binary);
    let explicit_sup = LocalEngineSupervisor::new(explicit_cfg)
        .with_timeouts(Duration::from_secs(30), Duration::from_millis(500));
    let switched = explicit_sup
        .set_active_model("Qwen4-35B-A3B-oQ4e-mtp")
        .await
        .unwrap();
    assert!(!explicit_sup.is_external() && switched.running, "{switched:?}");
    assert_ne!(switched.base_url.as_deref(), Some(external.url.as_str()));
    explicit_sup.stop().await.unwrap();
}

#[tokio::test]
async fn startup_clears_legacy_installs_only_when_the_engine_is_there_to_replace_them() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().join("base");
    let engine = dir.path().join("mock-dade");
    let server = Server::start().await;
    // A connected server: nothing is launched, and the sweep still runs.
    let supervisor = || {
        let mut config = LocalEngineConfig::new(&base, dir.path().join("models"));
        config.external_base_url = Some(server.url.clone());
        config.binary_override = Some(engine.clone());
        LocalEngineSupervisor::new(config)
    };
    let legacy = base.join("venv/bin/omlx");
    std::fs::create_dir_all(legacy.parent().unwrap()).unwrap();
    std::fs::write(&legacy, "old").unwrap();

    supervisor().ensure_started().await.unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(legacy.is_file(), "removed with no engine to replace it");

    script(&engine, "#!/bin/sh\n");
    supervisor().ensure_started().await.unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while base.join("venv").exists() {
        assert!(Instant::now() < deadline, "the legacy install was not removed");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn startup_probe_is_not_repeated_until_the_warm_up_ends() {
    let home = tempfile::tempdir().unwrap();
    let server = Server::start().await;
    let (supervisor, _faults, _root) = discovered_external(&server, home.path(), &[]).await;
    supervisor.note_startup_probe();

    assert!(!supervisor.refresh_health().await.running);

    supervisor.ensure_started().await.unwrap();
    assert!(supervisor.refresh_health().await.running);
}
