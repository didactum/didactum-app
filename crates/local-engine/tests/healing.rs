//! Self-healing: downloads that survive dropped connections and server hiccups, and an
//! engine supervisor that restarts a crashed server without ever overriding the user.

mod common;

use std::collections::{HashMap, VecDeque};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use common::{recorder, script};
use local_engine::bundle::CodeSign;
use local_engine::supervisor::{HealOutcome, HealPolicy, RetryPolicy};
use local_engine::{EngineRelease, LocalEngineConfig, LocalEngineError, LocalEngineFault, LocalEngineSupervisor};
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

const WEIGHTS: &[u8] = b"weights-one-0123456789";
const WEIGHTS_SHA256: &str = "5353dcfa1050460149bd88cdf1eb796a122f732e8174408a67007e2309d17306";
const WEIGHTS_PATH: &str = "/org/model/resolve/abc123/model.safetensors";

#[derive(Clone)]
enum Reply {
    /// The body, honouring `Range: bytes=N-`.
    Body(Vec<u8>),
    /// Promise the (ranged) body, send only `send` bytes of it, then hang up.
    CutShort { body: Vec<u8>, send: usize },
    /// A bare status, with extra header lines.
    Status(u16, &'static str),
}

/// A loopback server that plays a script of replies per path; the last reply repeats.
struct Scripted {
    url: String,
    script: Arc<Mutex<HashMap<String, VecDeque<Reply>>>>,
    /// `path` or `path bytes=N-`, in arrival order.
    requests: Arc<Mutex<Vec<String>>>,
}

impl Scripted {
    async fn start() -> Self {
        Self::serve(TcpListener::bind("127.0.0.1:0").await.unwrap())
    }

    fn serve(listener: TcpListener) -> Self {
        let url = format!("http://{}", listener.local_addr().unwrap());
        let script: Arc<Mutex<HashMap<String, VecDeque<Reply>>>> = Arc::default();
        let requests: Arc<Mutex<Vec<String>>> = Arc::default();
        let (plays, log) = (script.clone(), requests.clone());
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let mut head = Vec::new();
                let mut buffer = [0u8; 4096];
                while !head.windows(4).any(|w| w == b"\r\n\r\n") {
                    match stream.read(&mut buffer).await {
                        Ok(n) if n > 0 => head.extend_from_slice(&buffer[..n]),
                        _ => break,
                    }
                }
                let head = String::from_utf8_lossy(&head).to_ascii_lowercase();
                let path = head.split_whitespace().nth(1).unwrap_or("/").to_string();
                let from: usize = head
                    .lines()
                    .find_map(|l| l.strip_prefix("range: bytes=")?.strip_suffix('-')?.parse().ok())
                    .unwrap_or(0);
                log.lock().unwrap().push(match from {
                    0 => path.clone(),
                    n => format!("{path} bytes={n}-"),
                });
                let reply = plays.lock().unwrap().get_mut(&path).and_then(|queue| {
                    if queue.len() > 1 {
                        queue.pop_front()
                    } else {
                        queue.front().cloned()
                    }
                });
                let ranged = |body: &[u8]| match from {
                    n if n > 0 && n < body.len() => (
                        "206 Partial Content".to_string(),
                        format!("Content-Range: bytes {n}-{}/{}\r\n", body.len() - 1, body.len()),
                        body[n..].to_vec(),
                    ),
                    _ => ("200 OK".to_string(), String::new(), body.to_vec()),
                };
                let (status, extra, body, send) = match reply {
                    Some(Reply::Body(body)) => {
                        let (status, extra, body) = ranged(&body);
                        let send = body.len();
                        (status, extra, body, send)
                    }
                    Some(Reply::CutShort { body, send }) => {
                        let (status, extra, body) = ranged(&body);
                        (status, extra, body, send)
                    }
                    Some(Reply::Status(code, extra)) => {
                        (format!("{code} Scripted"), extra.to_string(), Vec::new(), 0)
                    }
                    None => ("404 Not Found".to_string(), String::new(), Vec::new(), 0),
                };
                let header = format!(
                    "HTTP/1.1 {status}\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(header.as_bytes()).await;
                let _ = stream.write_all(&body[..send]).await;
                let _ = stream.shutdown().await;
            }
        });
        Self {
            url,
            script,
            requests,
        }
    }

    fn play(&self, path: &str, replies: impl IntoIterator<Item = Reply>) {
        self.script
            .lock()
            .unwrap()
            .insert(path.to_string(), replies.into_iter().collect());
    }

    fn requests_for(&self, path: &str) -> Vec<String> {
        let requests = self.requests.lock().unwrap();
        requests
            .iter()
            .filter(|r| r.split(' ').next() == Some(path))
            .cloned()
            .collect()
    }
}

fn json_body(value: serde_json::Value) -> Reply {
    Reply::Body(value.to_string().into_bytes())
}

/// A one-model repository whose weights are scripted by each test.
fn repository(server: &Scripted, weights: impl IntoIterator<Item = Reply>) {
    let config = br#"{"model_type":"inkling2_loop"}"#;
    server.play(
        "/api/models/org/model/revision/main",
        [json_body(json!({"sha": "abc123"}))],
    );
    server.play(
        "/api/models/org/model/tree/abc123?recursive=true",
        [json_body(json!([
            {"type": "file", "path": "config.json", "size": config.len()},
            {"type": "file", "path": "model.safetensors", "size": 134,
             "lfs": {"oid": WEIGHTS_SHA256, "size": WEIGHTS.len()}},
        ]))],
    );
    server.play(
        "/org/model/resolve/abc123/config.json",
        [Reply::Body(config.to_vec())],
    );
    server.play(WEIGHTS_PATH, weights);
}

/// Production schedules with millisecond waits; `Retry-After` keeps its 30 s ceiling.
const FAST_FILES: RetryPolicy = RetryPolicy {
    first_backoff: Duration::from_millis(10),
    ..RetryPolicy::DOWNLOAD
};
const FAST_METADATA: RetryPolicy = RetryPolicy {
    first_backoff: Duration::from_millis(10),
    ..RetryPolicy::METADATA
};

fn downloader(root: &Path, server: &Scripted) -> LocalEngineSupervisor {
    LocalEngineSupervisor::new(LocalEngineConfig::new(root.join("local-engine"), root.join("models")))
        .with_hf_endpoint(&server.url)
}

#[tokio::test]
async fn a_cut_short_transfer_and_a_503_resume_from_the_partial_file_and_verify() {
    let root = tempfile::tempdir().unwrap();
    let server = Scripted::start().await;
    repository(
        &server,
        [
            Reply::CutShort {
                body: WEIGHTS.to_vec(),
                send: 8,
            },
            Reply::Status(503, "Retry-After: 1\r\n"),
            Reply::Body(WEIGHTS.to_vec()),
        ],
    );
    // A metadata hiccup is retried too.
    server.play(
        "/api/models/org/model/revision/main",
        [
            Reply::Status(502, ""),
            json_body(json!({"sha": "abc123"})),
        ],
    );
    let supervisor = downloader(root.path(), &server).with_retry_policies(FAST_FILES, FAST_METADATA);

    let started = Instant::now();
    let (progress, _) = recorder();
    supervisor
        .download_model("org/model", progress)
        .await
        .unwrap();

    let model = root.path().join("models/org/model");
    assert_eq!(std::fs::read(model.join("model.safetensors")).unwrap(), WEIGHTS);
    assert_eq!(
        server.requests_for(WEIGHTS_PATH),
        [
            WEIGHTS_PATH.to_string(),
            format!("{WEIGHTS_PATH} bytes=8-"),
            format!("{WEIGHTS_PATH} bytes=8-"),
        ],
        "every retry resumes after the 8 bytes that arrived"
    );
    assert_eq!(server.requests_for("/api/models/org/model/revision/main").len(), 2);
    assert!(
        started.elapsed() >= Duration::from_secs(1),
        "the 503's Retry-After was honoured"
    );
}

#[tokio::test]
async fn corrupt_bytes_are_discarded_and_fetched_again_from_byte_zero() {
    let root = tempfile::tempdir().unwrap();
    let server = Scripted::start().await;
    repository(
        &server,
        [
            Reply::Body(vec![b'x'; WEIGHTS.len()]),
            Reply::Body(WEIGHTS.to_vec()),
        ],
    );
    let supervisor = downloader(root.path(), &server).with_retry_policies(FAST_FILES, FAST_METADATA);

    let (progress, _) = recorder();
    supervisor
        .download_model("org/model", progress)
        .await
        .unwrap();

    let model = root.path().join("models/org/model");
    assert_eq!(std::fs::read(model.join("model.safetensors")).unwrap(), WEIGHTS);
    assert_eq!(
        server.requests_for(WEIGHTS_PATH),
        [WEIGHTS_PATH, WEIGHTS_PATH],
        "the re-fetch starts from byte 0, not from the corrupt file"
    );
}

#[tokio::test]
async fn a_rate_limited_download_waits_resumes_and_still_checks_every_shard() {
    let root = tempfile::tempdir().unwrap();
    let server = Scripted::start().await;
    let half = Reply::CutShort { body: WEIGHTS.to_vec(), send: 8 };
    // The file that is resumed is not the one that was cut short.
    let mut other = WEIGHTS.to_vec();
    other[9] ^= 1;
    repository(
        &server,
        [half, Reply::Status(429, "Retry-After: 1\r\n"), Reply::Status(529, ""), Reply::Body(other), Reply::Body(WEIGHTS.to_vec())],
    );
    let supervisor = downloader(root.path(), &server).with_retry_policies(FAST_FILES, FAST_METADATA);

    let started = Instant::now();
    let (progress, _) = recorder();
    supervisor.download_model("org/model", progress).await.unwrap();

    let model = root.path().join("models/org/model");
    assert_eq!(std::fs::read(model.join("model.safetensors")).unwrap(), WEIGHTS);
    let resumed = format!("{WEIGHTS_PATH} bytes=8-");
    assert_eq!(
        server.requests_for(WEIGHTS_PATH),
        [WEIGHTS_PATH, &resumed, &resumed, &resumed, WEIGHTS_PATH],
        "resumed until the digest failed, then fetched whole"
    );
    assert!(started.elapsed() >= Duration::from_secs(1), "the 429's Retry-After was honoured");
}

#[tokio::test]
async fn a_partial_file_the_server_cannot_continue_is_fetched_whole() {
    let root = tempfile::tempdir().unwrap();
    let server = Scripted::start().await;
    repository(
        &server,
        [
            Reply::CutShort { body: WEIGHTS.to_vec(), send: 8 },
            Reply::Status(416, ""),
            Reply::Body(WEIGHTS.to_vec()),
        ],
    );
    let supervisor = downloader(root.path(), &server).with_retry_policies(FAST_FILES, FAST_METADATA);
    let (progress, _) = recorder();
    supervisor.download_model("org/model", progress).await.unwrap();
    let resumed = format!("{WEIGHTS_PATH} bytes=8-");
    assert_eq!(server.requests_for(WEIGHTS_PATH), [WEIGHTS_PATH, &resumed, WEIGHTS_PATH]);
}

#[tokio::test]
async fn a_404_fails_at_once_without_retrying() {
    let root = tempfile::tempdir().unwrap();
    let server = Scripted::start().await;
    repository(&server, [Reply::Status(404, "")]);
    // Production policy: a retry would show as a second request after a 1 s wait.
    let supervisor = downloader(root.path(), &server);

    let started = Instant::now();
    let (progress, _) = recorder();
    let result = supervisor.download_model("org/model", progress).await;

    assert!(
        matches!(&result, Err(LocalEngineError::Unavailable(why)) if why.contains("HTTP 404")),
        "{result:?}"
    );
    assert_eq!(server.requests_for(WEIGHTS_PATH).len(), 1);
    assert!(started.elapsed() < Duration::from_secs(1));
}

/// A `dade-server` that answers health and model listings, and records loads.
const MOCK_DADE: &str = r#"#!/usr/bin/env python3
import http.server, json, os, socketserver, sys, threading

# Never outlive a broken test run by long.
expiry = threading.Timer(90, os._exit, [3])
expiry.daemon = True
expiry.start()

argv = sys.argv[1:]
if argv == ["--version"]:
    print("dade-server @VERSION@")
    sys.exit(0)
flags = {a: b for a, b in zip(argv, argv[1:]) if a.startswith("--")}
if "--model-dir" not in flags or "--no-ssd-cache" not in argv:
    sys.exit("unknown command line: %r" % argv)
host, port = flags["--host"], int(flags["--port"])
base = os.path.join(os.path.dirname(os.path.abspath(__file__)), "base")
key = os.environ["DADE_API_KEY"]

class Handler(http.server.BaseHTTPRequestHandler):
    def reply(self, status, body):
        data = json.dumps(body).encode()
        self.send_response(status)
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def do_POST(self):
        if self.path.endswith("/load"):
            with open(os.path.join(base, "loads.log"), "a") as f:
                f.write(self.path + "\n")
            self.reply(200, {})
        else:
            self.reply(404, {})

    def do_GET(self):
        if self.path == "/v1/models/status" and self.headers.get("Authorization") != "Bearer " + key:
            return self.reply(401, {})
        if self.path == "/health":
            stalled = os.path.exists(os.path.join(base, "gpu-stalled")) and "--no-dflash" not in argv
            self.reply(200, {"status": "healthy", "version": "@VERSION@", "gpu_stalled": stalled})
        elif self.path == "/v1/models/status":
            self.reply(200, {"models": [{"id": "qwen3-tiny", "loaded": True}]})
        else:
            self.reply(404, {})

    def log_message(self, *args):
        pass

class Server(socketserver.ThreadingMixIn, socketserver.TCPServer):
    daemon_threads = True

Server((host, port), Handler).serve_forever()
"#;

/// Restarts at once, so the circuit breaker is what the test observes.
fn managed(root: &Path) -> LocalEngineSupervisor {
    let binary = root.join("mock-dade");
    script(&binary, &MOCK_DADE.replace("@VERSION@", "0.2.3"));
    let mut config = LocalEngineConfig::new(root.join("base"), root.join("models"));
    config.port = 0;
    config.binary_override = Some(binary);
    LocalEngineSupervisor::new(config)
        .with_timeouts(Duration::from_secs(30), Duration::from_millis(500))
        .with_heal_policy(HealPolicy {
            backoff: vec![Duration::ZERO],
            ..HealPolicy::default()
        })
}

fn record_faults(supervisor: &LocalEngineSupervisor) -> Arc<Mutex<Vec<LocalEngineFault>>> {
    let faults: Arc<Mutex<Vec<LocalEngineFault>>> = Arc::default();
    let sink = faults.clone();
    supervisor.set_fault_observer(Arc::new(move |fault| sink.lock().unwrap().push(fault)));
    faults
}

fn engine_pid(supervisor: &LocalEngineSupervisor) -> u32 {
    supervisor.process_ids().expect("the engine is running").1
}

/// SIGKILL exactly the managed engine, as a crash would.
fn kill(pid: u32) {
    let status = std::process::Command::new("/bin/kill")
        .args(["-KILL", &pid.to_string()])
        .status()
        .unwrap();
    assert!(status.success());
}

async fn until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(15);
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting until {what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Kill the server and wait until the supervisor has noticed.
async fn crash(supervisor: &LocalEngineSupervisor) {
    kill(engine_pid(supervisor));
    until("the crash is noticed", || !supervisor.status().running).await;
}

#[tokio::test]
async fn a_crashed_server_heals_three_times_then_the_circuit_opens() {
    let root = tempfile::tempdir().unwrap();
    let supervisor = managed(root.path());
    let faults = record_faults(&supervisor);
    assert_eq!(supervisor.heal_if_crashed().await, HealOutcome::NotManaged);

    supervisor.start().await.unwrap();
    assert_eq!(supervisor.heal_if_crashed().await, HealOutcome::Healthy);
    for attempt in 1..=3 {
        let before = engine_pid(&supervisor);
        crash(&supervisor).await;
        assert_eq!(supervisor.heal_if_crashed().await, HealOutcome::Healed { attempt });
        assert!(supervisor.status().running);
        assert_ne!(engine_pid(&supervisor), before);
    }

    crash(&supervisor).await;
    assert_eq!(supervisor.heal_if_crashed().await, HealOutcome::CircuitOpen);
    assert_eq!(supervisor.heal_if_crashed().await, HealOutcome::CircuitOpen);
    assert!(!supervisor.status().running);

    let faults = faults.lock().unwrap().clone();
    let healed: Vec<_> = faults
        .iter()
        .filter_map(|f| match f {
            LocalEngineFault::SelfHealed { attempt } => Some(*attempt),
            _ => None,
        })
        .collect();
    assert_eq!(healed, [1, 2, 3]);
    let opened = faults
        .iter()
        .filter(|f| **f == LocalEngineFault::HealCircuitOpen { restarts: 3 })
        .count();
    assert_eq!(opened, 1, "the open circuit is reported once: {faults:?}");
    let crashes = faults
        .iter()
        .filter(|f| matches!(f, LocalEngineFault::CrashExit { .. }))
        .count();
    assert_eq!(crashes, 4);
}

#[tokio::test]
async fn a_turn_right_after_a_crash_gets_a_live_server_from_one_restart() {
    let root = tempfile::tempdir().unwrap();
    // One restart allowed: a second one for the same crash would trip the circuit.
    let supervisor = managed(root.path()).with_heal_policy(HealPolicy {
        max_restarts: 1,
        backoff: vec![Duration::ZERO],
        ..HealPolicy::default()
    });
    let faults = record_faults(&supervisor);
    supervisor.start().await.unwrap();
    let before = engine_pid(&supervisor);
    let dead = supervisor.base_url().unwrap();

    kill(before);
    until("the dead server is no longer offered", || {
        supervisor.base_url().is_none_or(|url| url != dead)
    })
    .await;

    // The turn and the heal loop notice the same crash.
    let (ready, _) = tokio::join!(
        supervisor.await_ready(Duration::from_secs(20)),
        supervisor.heal_if_crashed()
    );
    assert!(ready);
    assert_ne!(engine_pid(&supervisor), before);
    let faults = faults.lock().unwrap().clone();
    assert!(faults.contains(&LocalEngineFault::SelfHealed { attempt: 1 }), "{faults:?}");
    assert!(
        !faults.iter().any(|f| matches!(f, LocalEngineFault::HealCircuitOpen { .. })),
        "{faults:?}"
    );
    supervisor.stop().await.unwrap();
    assert!(!supervisor.await_ready(Duration::from_secs(20)).await, "a user stop stays stopped");
}

fn loads(root: &Path) -> String {
    std::fs::read_to_string(root.join("base/loads.log")).unwrap_or_default()
}

#[tokio::test]
async fn a_healed_server_reloads_the_model_the_learner_was_on() {
    let root = tempfile::tempdir().unwrap();
    let supervisor = managed(root.path());
    supervisor.restore_active_model(Some("qwen3-learner".into()));
    assert!(supervisor.ensure_started().await.unwrap());
    assert_eq!(loads(root.path()), "/v1/models/qwen3-learner/load\n");
    assert_eq!(supervisor.status().active_model.as_deref(), Some("qwen3-learner"));

    crash(&supervisor).await;
    assert!(matches!(supervisor.heal_if_crashed().await, HealOutcome::Healed { .. }));
    assert_eq!(
        loads(root.path()),
        "/v1/models/qwen3-learner/load\n/v1/models/qwen3-learner/load\n"
    );
    assert_eq!(supervisor.status().active_model.as_deref(), Some("qwen3-learner"));

    supervisor.stop().await.unwrap();
    assert!(!supervisor.ensure_started().await.unwrap(), "a user stop stays stopped");
}

#[tokio::test]
async fn the_heal_loop_restarts_a_crash_but_never_a_server_the_user_stopped() {
    let root = tempfile::tempdir().unwrap();
    let supervisor = managed(root.path());
    supervisor.start().await.unwrap();
    let (cancel, cancelled) = tokio::sync::oneshot::channel::<()>();
    let healer = supervisor.clone();
    let heard: Arc<Mutex<Vec<(bool, bool)>>> = Arc::default();
    let hears = heard.clone();
    let looping = tokio::spawn(async move {
        let changed = |s: protocol::LocalEngineStatus| hears.lock().unwrap().push((s.running, s.safe_mode));
        healer
            .run_self_heal_loop(Duration::from_millis(50), changed, async {
                let _ = cancelled.await;
            })
            .await;
    });

    let before = engine_pid(&supervisor);
    kill(before);
    until("the loop restarts the engine", || {
        supervisor.process_ids().is_some_and(|(_, pid)| pid != before) && supervisor.status().running
    })
    .await;

    // Nobody asks for its health here: the loop itself finds the GPU that no longer answers.
    let hung = engine_pid(&supervisor);
    std::fs::write(root.path().join("base/gpu-stalled"), "").unwrap();
    until("the loop replaces the hung engine", || {
        supervisor.process_ids().is_some_and(|(_, pid)| pid != hung) && supervisor.status().running
    })
    .await;
    until("the app hears of safe mode", || heard.lock().unwrap().contains(&(true, true))).await;

    supervisor.stop().await.unwrap();
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(supervisor.process_ids().is_none(), "a stopped server stays stopped");
    assert!(!supervisor.status().running);
    assert_eq!(supervisor.heal_if_crashed().await, HealOutcome::UserStopped);

    cancel.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(5), looping)
        .await
        .expect("the loop ends when cancelled")
        .unwrap();
}

#[tokio::test]
async fn two_crashes_in_a_minute_restart_it_in_safe_mode_until_the_learner_asks() {
    let root = tempfile::tempdir().unwrap();
    let supervisor = managed(root.path());
    let faults = record_faults(&supervisor);
    supervisor.start().await.unwrap();
    assert_eq!(supervisor.engine_version().as_deref(), Some("0.2.3"));

    crash(&supervisor).await;
    supervisor.heal_if_crashed().await;
    assert!(!supervisor.status().safe_mode, "one crash is no pattern");
    // A GPU that never answers again counts as a crash: the engine itself lives on.
    std::fs::write(root.path().join("base/gpu-stalled"), "").unwrap();
    let hung = engine_pid(&supervisor);
    supervisor.refresh_health().await;
    assert!(matches!(supervisor.heal_if_crashed().await, HealOutcome::Healed { .. }));
    assert_ne!(engine_pid(&supervisor), hung);
    assert!(supervisor.refresh_health().await.running, "without its fastest paths it does not hang");
    assert!(supervisor.status().safe_mode);

    let seen = faults.lock().unwrap().clone();
    let killed = |f: &LocalEngineFault| matches!(f, LocalEngineFault::CrashExit { signal: Some(9), safe_mode: false, .. });
    assert!(seen.iter().any(killed), "{seen:?}");
    assert!(seen.iter().any(|f| matches!(f, LocalEngineFault::GpuHang { safe_mode: false, .. })), "{seen:?}");

    std::fs::remove_file(root.path().join("base/gpu-stalled")).unwrap();
    let careful = engine_pid(&supervisor);
    let status = supervisor.retry_full_speed().await.unwrap();
    assert!(status.running && !status.safe_mode);
    assert_ne!(engine_pid(&supervisor), careful, "restarted at full speed");
}

/// A supervisor whose engine sits where the app's own would, so an update can replace it.
fn updatable(root: &Path) -> LocalEngineSupervisor {
    let bin = root.join("base/bin");
    std::fs::create_dir_all(&bin).unwrap();
    script(&bin.join("dade-server"), &engine_script(root, "0.2.3"));
    let mut config = LocalEngineConfig::new(root.join("base"), root.join("models"));
    config.port = 0;
    LocalEngineSupervisor::new(config).with_timeouts(Duration::from_secs(30), Duration::from_millis(500))
}

fn engine_script(root: &Path, version: &str) -> String {
    let base = r#"os.path.join(os.path.dirname(os.path.abspath(__file__)), "base")"#;
    MOCK_DADE.replace("@VERSION@", version).replace(base, &format!("{:?}", root.join("base")))
}

/// Stage an engine archive as the updater does once it has verified it.
async fn stage(supervisor: &LocalEngineSupervisor, root: &Path, body: &str, version: &str) -> EngineRelease {
    let folder = tempfile::tempdir_in(root).unwrap();
    script(&folder.path().join("dade-server"), body);
    let archive = root.join("engine.tar.gz");
    let packed = std::process::Command::new("/usr/bin/tar")
        .arg("-czf").arg(&archive).arg("-C").arg(folder.path()).arg("dade-server")
        .status()
        .unwrap();
    assert!(packed.success());
    let release = EngineRelease { version: version.into(), sha256: format!("{version:0>64}") };
    assert!(supervisor.wants_engine(&release).await);
    let signed = CodeSign { tool: "/usr/bin/true".into(), team_id: None };
    supervisor.stage_engine(&archive, &release, &signed).await.unwrap();
    release
}

#[tokio::test]
async fn an_engine_update_is_swapped_in_and_one_that_fails_is_taken_out_for_good() {
    let root = tempfile::tempdir().unwrap();
    let supervisor = updatable(root.path());
    supervisor.restore_active_model(Some("qwen3-learner".into()));
    assert!(supervisor.ensure_started().await.unwrap());
    let version = |s: &LocalEngineSupervisor| s.engine_version();
    let older = EngineRelease { version: "0.2.2".into(), sha256: "a".repeat(64) };
    assert!(!supervisor.wants_engine(&older).await);

    let good = stage(&supervisor, root.path(), &engine_script(root.path(), "0.3.0"), "0.3.0").await;
    let serving = engine_pid(&supervisor);
    assert!(!supervisor.swap_engine(|| true).await.unwrap(), "a turn has just begun");
    assert_eq!(engine_pid(&supervisor), serving);
    assert!(supervisor.swap_engine(|| false).await.unwrap());
    assert_eq!(version(&supervisor).as_deref(), Some("0.3.0"));
    assert!(!supervisor.engine_staged() && !supervisor.wants_engine(&good).await);
    assert_eq!(loads(root.path()).lines().count(), 2, "the learner's model is loaded again");

    // Reports its version, then dies: the one before it is back and answering.
    let broken = "#!/bin/sh\n[ \"$1\" = --version ] && echo dade-server 0.4.0 && exit 0\nexit 3\n";
    let bad = stage(&supervisor, root.path(), broken, "0.4.0").await;
    assert!(supervisor.swap_engine(|| false).await.is_err());
    assert!(supervisor.status().running);
    assert_eq!(version(&supervisor).as_deref(), Some("0.3.0"));
    assert!(!supervisor.wants_engine(&bad).await, "never fetched again");

    // A swap that never happened says nothing against either engine.
    let folder = root.path().join("base/engine");
    let mode = |mode| std::fs::set_permissions(&folder, std::os::unix::fs::PermissionsExt::from_mode(mode)).unwrap();
    let next = stage(&supervisor, root.path(), &engine_script(root.path(), "0.5.0"), "0.5.0").await;
    mode(0o555);
    let stuck = supervisor.swap_engine(|| false).await;
    mode(0o755);
    assert!(stuck.is_err());
    assert_eq!(version(&supervisor).as_deref(), Some("0.3.0"));
    assert!(supervisor.status().running && supervisor.wants_engine(&next).await);

    // One that starts well and then keeps crashing is taken out too, before safe mode is tried.
    for _ in 0..2 {
        crash(&supervisor).await;
        supervisor.await_ready(Duration::from_secs(20)).await;
    }
    assert_eq!(version(&supervisor).as_deref(), Some("0.2.3"), "the app's own engine");
    assert!(!supervisor.status().safe_mode && !supervisor.wants_engine(&good).await);
}

#[tokio::test]
async fn deleting_models_calls_off_the_restart_a_crash_has_pending() {
    for everything in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let model = root.path().join("models/org/qwen3-tiny");
        std::fs::create_dir_all(&model).unwrap();
        std::fs::write(model.join("config.json"), br#"{"model_type":"qwen3"}"#).unwrap();
        std::fs::write(model.join("model.safetensors"), WEIGHTS).unwrap();
        let supervisor = managed(root.path()).with_heal_policy(HealPolicy {
            backoff: vec![Duration::from_secs(2)],
            ..HealPolicy::default()
        });
        supervisor.start().await.unwrap();
        supervisor.refresh_health().await;
        crash(&supervisor).await;
        let healer = supervisor.clone();
        let healing = tokio::spawn(async move { healer.heal_if_crashed().await });
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(!healing.is_finished(), "the restart is waiting out its backoff");

        let report = match everything {
            true => supervisor.delete_all_models().await,
            false => supervisor.delete_model("org/qwen3-tiny").await,
        };
        assert_eq!(report.unwrap().removed_count, 1);

        let outcome = tokio::time::timeout(Duration::from_secs(1), healing)
            .await
            .expect("the pending restart ends at once")
            .unwrap();
        assert_eq!(outcome, HealOutcome::UserStopped);
        assert!(supervisor.process_ids().is_none());
        assert_eq!(supervisor.status().active_model, None);
        assert_eq!(supervisor.heal_if_crashed().await, HealOutcome::UserStopped);
    }
}

#[tokio::test]
async fn an_external_server_is_reattached_when_it_comes_back() {
    let root = tempfile::tempdir().unwrap();
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let mut config = LocalEngineConfig::new(root.path().join("base"), root.path().join("models"));
    config.external_base_url = Some(format!("http://127.0.0.1:{port}"));
    let supervisor = LocalEngineSupervisor::new(config);
    assert!(matches!(supervisor.heal_if_crashed().await, HealOutcome::Failed(_)));

    let server = Scripted::serve(TcpListener::bind(("127.0.0.1", port)).await.unwrap());
    server.play("/health", [json_body(json!({"status": "healthy"}))]);
    assert_eq!(supervisor.heal_if_crashed().await, HealOutcome::Reattached);
    assert!(supervisor.status().running);
    assert_eq!(supervisor.heal_if_crashed().await, HealOutcome::Healthy);

    supervisor.stop().await.unwrap();
    assert_eq!(supervisor.heal_if_crashed().await, HealOutcome::UserStopped);

    // Strict Offline Mode (the default) keeps the loop off anything but loopback.
    let mut remote = LocalEngineConfig::new(root.path().join("base"), root.path().join("models"));
    remote.external_base_url = Some("http://engine.example:8000".into());
    assert_eq!(LocalEngineSupervisor::new(remote).heal_if_crashed().await, HealOutcome::Offline);
}

#[tokio::test]
async fn crash_backoff_does_not_block_external_attach_or_is_serving_and_yields_promptly() {
    let root = tempfile::tempdir().unwrap();
    let base = root.path().join("base");
    let models = root.path().join("models");
    let cli = base.join("bin/dade-server");
    std::fs::create_dir_all(cli.parent().unwrap()).unwrap();
    script(&cli, MOCK_DADE);

    let ext_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ext_port = ext_listener.local_addr().unwrap().port();
    let ext_url = format!("http://127.0.0.1:{ext_port}");
    drop(ext_listener);

    let mut config = LocalEngineConfig::new(&base, &models);
    config.port = 0;
    config.auto_discover = true;
    let supervisor = LocalEngineSupervisor::new(config)
        .with_timeouts(Duration::from_secs(30), Duration::from_millis(500))
        .with_heal_policy(HealPolicy {
            max_restarts: 3,
            backoff: vec![Duration::from_secs(30)],
            ..HealPolicy::default()
        })
        .with_discovery_candidates(vec![local_engine::DiscoveryCandidate {
            base_url: ext_url.clone(),
            api_keys: vec![],
            source: "late external server".into(),
        }]);

    supervisor.start().await.unwrap();
    crash(&supervisor).await;

    let healer = supervisor.clone();
    let heal_task = tokio::spawn(async move { healer.heal_if_crashed().await });
    tokio::time::sleep(Duration::from_millis(80)).await;

    // External engine appears while crash backoff sleep is pending.
    let ext = Scripted::serve(TcpListener::bind(("127.0.0.1", ext_port)).await.unwrap());
    ext.play("/health", [json_body(json!({"status": "healthy"}))]);
    ext.play(
        "/v1/models/status",
        [json_body(json!({"models": [{"id": "qwen3-tiny", "loaded": true}]}))],
    );
    ext.play("/v1/models", [json_body(json!({"data": [{"id": "qwen3-tiny"}]}))]);

    let status = tokio::time::timeout(Duration::from_secs(2), supervisor.refresh_health())
        .await
        .expect("refresh_health must not wait behind 30s crash backoff");
    assert!(status.running);
    assert_eq!(status.base_url.as_deref(), Some(ext_url.as_str()));
    assert!(
        supervisor.is_serving(),
        "is_serving must not be blocked while a stale backoff sleep yields"
    );
    assert!(
        tokio::time::timeout(Duration::from_secs(2), supervisor.await_ready(Duration::from_secs(2)))
            .await
            .expect("await_ready/recover must not block behind backoff")
    );
    let outcome = tokio::time::timeout(Duration::from_secs(2), heal_task)
        .await
        .expect("pending crash backoff must yield promptly when external server attaches")
        .unwrap();
    assert_eq!(outcome, HealOutcome::NotManaged);
}

#[tokio::test]
async fn pending_crash_backoff_cancels_promptly_on_stop_start_and_model_switch() {
    let root = tempfile::tempdir().unwrap();
    let supervisor = managed(root.path()).with_heal_policy(HealPolicy {
        max_restarts: 5,
        backoff: vec![Duration::from_secs(30)],
        ..HealPolicy::default()
    });

    // 1. Explicit stop() cancels pending backoff promptly.
    supervisor.start().await.unwrap();
    crash(&supervisor).await;
    let h_stop = tokio::spawn({
        let s = supervisor.clone();
        async move { s.heal_if_crashed().await }
    });
    tokio::time::sleep(Duration::from_millis(80)).await;
    tokio::time::timeout(Duration::from_secs(2), supervisor.stop())
        .await
        .expect("stop() must not wait on backoff")
        .unwrap();
    let out_stop = tokio::time::timeout(Duration::from_secs(2), h_stop)
        .await
        .expect("heal_if_crashed must wake promptly on stop()")
        .unwrap();
    assert_eq!(out_stop, HealOutcome::UserStopped);

    // 2. Explicit start() cancels pending backoff promptly.
    supervisor.start().await.unwrap();
    crash(&supervisor).await;
    let h_start = tokio::spawn({
        let s = supervisor.clone();
        async move { s.heal_if_crashed().await }
    });
    tokio::time::sleep(Duration::from_millis(80)).await;
    tokio::time::timeout(Duration::from_secs(5), supervisor.start())
        .await
        .expect("start() must not wait on backoff")
        .unwrap();
    let out_start = tokio::time::timeout(Duration::from_secs(2), h_start)
        .await
        .expect("heal_if_crashed must wake promptly on start()")
        .unwrap();
    assert_eq!(out_start, HealOutcome::Healthy);
    assert!(supervisor.status().running);

    // 3. Switching models cancels pending backoff promptly without restoring the stale model.
    supervisor.restore_active_model(Some("qwen3-tiny".into()));
    crash(&supervisor).await;
    let h_model = tokio::spawn({
        let s = supervisor.clone();
        async move { s.heal_if_crashed().await }
    });
    tokio::time::sleep(Duration::from_millis(80)).await;
    let switched = tokio::time::timeout(
        Duration::from_secs(5),
        supervisor.set_active_model("qwen3-tiny"),
    )
    .await
    .expect("set_active_model must not wait on backoff")
    .unwrap();
    assert!(switched.running);
    let out_model = tokio::time::timeout(Duration::from_secs(2), h_model)
        .await
        .expect("heal_if_crashed must wake promptly on set_active_model")
        .unwrap();
    assert_eq!(out_model, HealOutcome::Healthy);
    supervisor.stop().await.unwrap();
}

#[tokio::test]
async fn slow_model_reload_does_not_hold_recovery_mutex_ahead_of_is_serving_or_recover() {
    let slow_mock = r#"#!/usr/bin/env python3
import http.server, json, os, socketserver, sys, threading, time

expiry = threading.Timer(90, os._exit, [3])
expiry.daemon = True
expiry.start()

argv = sys.argv[1:]
if argv == ["--version"]:
    print("dade-server @VERSION@")
    sys.exit(0)
flags = {a: b for a, b in zip(argv, argv[1:]) if a.startswith("--")}
if "--model-dir" not in flags or "--no-ssd-cache" not in argv:
    sys.exit("unknown command line: %r" % argv)
host, port = flags["--host"], int(flags["--port"])
base = os.path.join(os.path.dirname(os.path.abspath(__file__)), "base")
key = os.environ["DADE_API_KEY"]

class Handler(http.server.BaseHTTPRequestHandler):
    def reply(self, status, body):
        data = json.dumps(body).encode()
        self.send_response(status)
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def do_POST(self):
        if self.path.endswith("/load"):
            open(os.path.join(base, "load-started"), "w").close()
            deadline = time.time() + 15
            while not os.path.exists(os.path.join(base, "allow-load")) and time.time() < deadline:
                time.sleep(0.05)
            self.reply(200, {})
        else:
            self.reply(404, {})

    def do_GET(self):
        if self.path == "/v1/models/status" and self.headers.get("Authorization") != "Bearer " + key:
            return self.reply(401, {})
        if self.path == "/health":
            stalled = os.path.exists(os.path.join(base, "gpu-stalled")) and "--no-dflash" not in argv
            self.reply(200, {"status": "healthy", "version": "@VERSION@", "gpu_stalled": stalled})
        elif self.path == "/v1/models/status":
            self.reply(200, {"models": [{"id": "qwen3-slow", "loaded": True}]})
        else:
            self.reply(404, {})

    def log_message(self, *args):
        pass

class Server(socketserver.ThreadingMixIn, socketserver.TCPServer):
    daemon_threads = True

Server((host, port), Handler).serve_forever()
"#;

    let root = tempfile::tempdir().unwrap();
    let binary = root.path().join("slow-mock-dade");
    script(&binary, slow_mock);
    let mut config = LocalEngineConfig::new(root.path().join("base"), root.path().join("models"));
    config.port = 0;
    config.binary_override = Some(binary);
    let supervisor = LocalEngineSupervisor::new(config)
        .with_timeouts(Duration::from_secs(30), Duration::from_millis(500));
    supervisor.restore_active_model(Some("qwen3-slow".into()));

    let warmer = supervisor.clone();
    let warm_task = tokio::spawn(async move { warmer.ensure_started().await });

    until("reload_model HTTP request has started", || {
        root.path().join("base/load-started").exists()
    })
    .await;

    assert!(
        supervisor.is_serving(),
        "is_serving must not be blocked behind reload_model holding recovery mutex"
    );
    assert!(
        tokio::time::timeout(Duration::from_secs(2), supervisor.await_ready(Duration::from_secs(2)))
            .await
            .expect("await_ready/recover must not block behind reload_model"),
        "await_ready should confirm healthy server immediately while reload_model runs"
    );

    std::fs::write(root.path().join("base/allow-load"), "").unwrap();
    assert!(warm_task.await.unwrap().unwrap());
    supervisor.stop().await.unwrap();
}

#[tokio::test]
async fn await_ready_expedites_pending_backoff_sleep_without_double_admission() {
    let root = tempfile::tempdir().unwrap();
    let supervisor = managed(root.path()).with_heal_policy(HealPolicy {
        max_restarts: 1,
        backoff: vec![Duration::from_secs(30)],
        ..HealPolicy::default()
    });
    supervisor.start().await.unwrap();
    let before = engine_pid(&supervisor);
    crash(&supervisor).await;

    let healer = supervisor.clone();
    let heal_task = tokio::spawn(async move { healer.heal_if_crashed().await });
    tokio::time::sleep(Duration::from_millis(80)).await;

    let ready = tokio::time::timeout(
        Duration::from_secs(5),
        supervisor.await_ready(Duration::from_secs(5)),
    )
    .await
    .expect("turn dispatch must not stall behind 30s backoff sleep");
    assert!(ready);
    assert_ne!(engine_pid(&supervisor), before);
    let outcome = tokio::time::timeout(Duration::from_secs(2), heal_task)
        .await
        .expect("expedited heal finishes promptly")
        .unwrap();
    assert_eq!(outcome, HealOutcome::Healed { attempt: 1 });
    supervisor.stop().await.unwrap();
}
