//! The supervisor driving a mock `omlx` through the real watchdog.

mod common;

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use common::{recorder, script, Route, Server};
use omlx::{OmlxConfig, OmlxError, OmlxInstaller, OmlxSupervisor};
use serde_json::{json, Value};

/// Accepts only the command line Didactum sends. Like real oMLX it saves its
/// settings, environment key included. `/health` says loading until
/// `<base>/ready` exists. It also leaves a child that ignores SIGTERM.
const MOCK_OMLX: &str = r#"#!/usr/bin/env python3
import http.server, json, os, socketserver, subprocess, sys, threading

# Never outlive a broken test run by long.
expiry = threading.Timer(90, os._exit, [3])
expiry.daemon = True
expiry.start()

argv = sys.argv[1:]
if argv[:2] != ["serve", "--headless"] or argv[2::2] != [
        "--host", "--port", "--base-path", "--model-dir", "--memory-guard"]:
    sys.exit("unknown command line: %r" % argv)
flags = dict(zip(argv[2::2], argv[3::2]))
base = flags["--base-path"]
key = os.environ["OMLX_API_KEY"]
with open(os.path.join(base, "settings.json"), "w") as f:
    json.dump({"version": 1, "auth": {"api_key": key}}, f)
stubborn = subprocess.Popen(["/bin/sh", "-c", "trap '' TERM; exec /bin/sleep 120"])
names = ["OMLX_API_KEY", "HF_HUB_OFFLINE", "TRANSFORMERS_OFFLINE"]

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
            self.reply(200 if ready else 503, {"status": "healthy" if ready else "loading"})
        elif self.headers.get("Authorization") != "Bearer " + key:
            self.reply(401, {})
        elif self.path == "/v1/models/status":
            self.reply(200, {"models": [{"id": "tiny", "loaded": True}]})
        else:
            self.reply(404, {})

class Server(socketserver.ThreadingMixIn, socketserver.TCPServer):
    daemon_threads = True

server = Server((flags["--host"], int(flags["--port"])), Handler)
with open(os.path.join(base, "mock.tmp"), "w") as f:
    json.dump({"pid": os.getpid(), "stubborn": stubborn.pid, "args": argv,
               "env": {n: os.environ.get(n) for n in names}}, f)
os.rename(os.path.join(base, "mock.tmp"), os.path.join(base, "mock.json"))
server.serve_forever()
"#;

fn supervisor(root: &Path) -> OmlxSupervisor {
    let binary = root.join("mock-omlx");
    if !binary.exists() {
        script(&binary, MOCK_OMLX);
    }
    let mut config = OmlxConfig::new(root.join("base"), root.join("models"));
    config.port = 0;
    config.binary_override = Some(binary);
    OmlxSupervisor::new(config).with_timeouts(Duration::from_secs(30), Duration::from_millis(500))
}

fn mock_report(root: &Path) -> Value {
    serde_json::from_slice(&std::fs::read(root.join("base/mock.json")).unwrap()).unwrap()
}

/// Watchdog, mock omlx and the mock's own child.
fn tree(supervisor: &OmlxSupervisor, root: &Path) -> [u32; 3] {
    let (watchdog, omlx) = supervisor.process_ids().unwrap();
    let report = mock_report(root);
    assert_eq!(report["pid"], omlx);
    [watchdog, omlx, report["stubborn"].as_u64().unwrap() as u32]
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

fn persisted_settings(root: &Path) -> String {
    std::fs::read_to_string(root.join("base/settings.json")).unwrap()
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
    assert_eq!(status.loaded_models, ["tiny"]);

    let key = supervisor.api_key().unwrap();
    let report = mock_report(root);
    assert!(key.len() > 40);
    assert_eq!(report["env"]["OMLX_API_KEY"], key.as_str());
    assert_eq!(report["env"]["HF_HUB_OFFLINE"], "1");
    assert_eq!(report["env"]["TRANSFORMERS_OFFLINE"], "1");
    assert!(!report["args"].to_string().contains(&key));
    assert!(!persisted_settings(root).contains(&key), "key left on disk");
    let first = tree(&supervisor, root);

    // Going online restarts with a new key and without the offline switches.
    std::fs::remove_file(root.join("base/mock.json")).unwrap();
    supervisor.set_offline_mode(false).await.unwrap();
    wait_until("restarted mock", || root.join("base/mock.json").exists());
    assert!(
        first.iter().all(|&pid| !alive(pid)),
        "restart left {first:?}"
    );
    let report = mock_report(root);
    assert_eq!(report["env"]["HF_HUB_OFFLINE"], Value::Null);
    assert_eq!(report["env"]["TRANSFORMERS_OFFLINE"], Value::Null);
    assert_ne!(report["env"]["OMLX_API_KEY"], key.as_str());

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
    assert!(
        !persisted_settings(root).contains("didactum-"),
        "key left on disk"
    );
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
    // Never opens its port, like an oMLX stuck while importing.
    script(
        &dir.path().join("mock-omlx"),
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
    let (watchdog, omlx) = supervisor.process_ids().unwrap();

    let stopped = tokio::time::timeout(Duration::from_secs(15), supervisor.stop()).await;

    stopped
        .expect("stop waited for the start to time out")
        .unwrap();
    assert!(!alive(watchdog) && !alive(omlx));
    assert!(starting.await.unwrap().is_err());
    let status = supervisor.status();
    assert!(!status.running && status.last_error.is_none(), "{status:?}");
}

/// The real scar: the app is SIGKILLed and runs no cleanup of its own. This test
/// re-runs itself as that app.
#[tokio::test]
async fn sigkill_of_the_app_leaves_no_orphans() {
    const APP_ROOT: &str = "OMLX_TEST_APP_ROOT";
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
    wait_until("the app to start oMLX", || report.exists());
    let pids: [u32; 3] = serde_json::from_slice(&std::fs::read(report).unwrap()).unwrap();
    assert!(pids.iter().all(|&pid| alive(pid)));

    app.kill().unwrap(); // SIGKILL
    app.wait().unwrap();

    wait_until("the orphans to exit", || {
        pids.iter().all(|&pid| !alive(pid))
    });
}

fn write_plist(app_dir: &Path, version: &str) {
    let contents = app_dir.join("Contents");
    std::fs::create_dir_all(&contents).unwrap();
    std::fs::write(
        contents.join("Info.plist"),
        format!(
            "<plist version=\"1.0\"><dict><key>CFBundleShortVersionString</key><string>{version}</string></dict></plist>"
        ),
    )
    .unwrap();
}

const UPDATE_MOCK_OMLX: &str = r#"#!/usr/bin/env python3
import http.server, json, os, socketserver, sys, threading

expiry = threading.Timer(60, os._exit, [3])
expiry.daemon = True
expiry.start()

argv = sys.argv[1:]
if argv[:2] == ["serve", "--help"]:
    print("usage: omlx serve [--trust-remote-code]")
    sys.exit(0)
if argv[:2] != ["serve", "--headless"]:
    sys.exit("unexpected args: %r" % argv)
flags = dict(zip(argv[2::2], [argv[i + 1] if i + 1 < len(argv) else "" for i in range(2, len(argv), 2)]))
base = flags["--base-path"]
key = os.environ["OMLX_API_KEY"]

class Handler(http.server.BaseHTTPRequestHandler):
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
            self.reply(200, {"models": [{"id": "tiny", "loaded": True}]})
        else:
            self.reply(404, {})
    def do_POST(self):
        if self.headers.get("Authorization") != "Bearer " + key:
            self.reply(401, {})
        elif self.path == "/v1/models/tiny/load":
            self.reply(200, {"status": "ok"})
        else:
            self.reply(404, {})

class Server(socketserver.ThreadingMixIn, socketserver.TCPServer):
    daemon_threads = True

flags_list = argv[2:]
host = flags_list[flags_list.index("--host") + 1]
port = int(flags_list[flags_list.index("--port") + 1])
srv = Server((host, port), Handler)
srv.serve_forever()
"#;

#[tokio::test]
async fn update_omlx_stages_before_stopping_and_preserves_old_on_failure() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let base = root.join("base");
    let models = root.join("models");
    std::fs::create_dir_all(&models).unwrap();
    std::fs::write(models.join("marker.txt"), "keep-me").unwrap();

    // Install v0.8.4 inside base_dir/oMLX.app.
    let app_dir = base.join("oMLX.app");
    let cli = app_dir.join("Contents/MacOS/omlx-cli");
    std::fs::create_dir_all(cli.parent().unwrap()).unwrap();
    script(&cli, UPDATE_MOCK_OMLX);
    write_plist(&app_dir, "0.8.4");

    let mut config = OmlxConfig::new(&base, &models);
    config.port = 0;
    let supervisor = OmlxSupervisor::new(config)
        .with_timeouts(Duration::from_secs(30), Duration::from_millis(500));

    let status = supervisor.start().await.unwrap();
    assert_eq!(status.omlx_version.as_deref(), Some("0.8.4"));
    assert_eq!(status.active_model.as_deref(), Some("tiny"));
    let (_, old_omlx_pid) = supervisor.process_ids().unwrap();

    // 1. Download failure leaves old server running and v0.8.4 untouched.
    let server = Server::start().await;
    let mut failing = OmlxInstaller::new(&base);
    failing.release_url = format!("{}/missing", server.url);
    let (progress, _) = recorder();
    assert!(supervisor.update_omlx(&failing, progress).await.is_err());
    assert!(alive(old_omlx_pid), "old server must stay running on failure");
    assert_eq!(supervisor.status().omlx_version.as_deref(), Some("0.8.4"));

    // 2. Valid update stages .oMLX.app.new WHILE old server is still alive, then swaps & restarts.
    let dmg_bytes = b"fake-dmg-0.8.5";
    server.json(
        "/release",
        json!({
            "tag_name": "v0.8.5",
            "assets": [{
                "name": "oMLX-0.8.5-macos26-27.dmg",
                "size": dmg_bytes.len(),
                "browser_download_url": format!("{}/dmg", server.url),
            }]
        }),
    );
    server.put("/dmg", Route::Body(dmg_bytes.to_vec()));

    // Stub hdiutil that verifies old_omlx_pid is STILL alive during staging!
    let hdiutil = root.join("hdiutil");
    let xattr = root.join("xattr");
    let pid_check = format!(
        r#"#!/bin/sh
here=$(dirname "$0")
case "$1" in
attach)
    kill -0 {old_omlx_pid} || {{ echo "old server stopped too early!" >&2; exit 98; }}
    mkdir -p "$here/mnt/oMLX.app/Contents/MacOS"
    cp "{cli_src}" "$here/mnt/oMLX.app/Contents/MacOS/omlx-cli"
    chmod 755 "$here/mnt/oMLX.app/Contents/MacOS/omlx-cli"
    printf '<plist version="1.0"><dict><key>CFBundleShortVersionString</key><string>0.8.5</string></dict></plist>' > "$here/mnt/oMLX.app/Contents/Info.plist"
    cat <<EOF
<plist version="1.0"><dict><key>system-entities</key><array>
<dict><key>dev-entry</key><string>/dev/disk5s1</string><key>mount-point</key><string>$here/mnt</string></dict>
</array></dict></plist>
EOF
    ;;
detach) ;;
*) exit 64 ;;
esac
"#,
        cli_src = cli.display()
    );
    script(&hdiutil, &pid_check);
    script(&xattr, "#!/bin/sh\nexit 0\n");

    let mut inst = OmlxInstaller::new(&base);
    inst.release_url = format!("{}/release", server.url);
    inst.hdiutil_cmd = hdiutil;
    inst.xattr_cmd = xattr;
    inst.macos_version = "27.2".into();

    let (progress, events) = recorder();
    let updated = supervisor.update_omlx(&inst, progress).await.unwrap();
    assert!(updated.running);
    assert_eq!(updated.omlx_version.as_deref(), Some("0.8.5"));
    assert_eq!(updated.active_model.as_deref(), Some("tiny"));
    assert!(!alive(old_omlx_pid), "old server must be stopped after swap");
    assert!(!base.join(".oMLX.app.new").exists());
    assert!(!base.join(".oMLX.app.old").exists());
    assert_eq!(std::fs::read_to_string(models.join("marker.txt")).unwrap(), "keep-me");
    assert!(events.lock().unwrap().last().unwrap().done);

    supervisor.stop().await.unwrap();

    // 3. Refuses to update an external server.
    let mut ext_cfg = OmlxConfig::new(&base, &models);
    ext_cfg.external_base_url = Some(server.url.clone());
    let ext_sup = OmlxSupervisor::new(ext_cfg);
    let (progress, _) = recorder();
    assert!(matches!(
        ext_sup.update_omlx(&inst, progress).await,
        Err(OmlxError::Conflict(_))
    ));
}

const LEARNER_MOCK_OMLX: &str = r#"#!/usr/bin/env python3
import http.server, json, os, socketserver, sys, threading
t = threading.Timer(30, os._exit, [3]); t.daemon = True; t.start()
argv = sys.argv[1:]
if argv[:2] == ["serve", "--help"]:
    print("usage: omlx serve [--paged-ssd-cache-dir DIR] [--paged-ssd-cache-max-size SIZE]")
    print("  --hot-cache-max-size SIZE   --hot-cache-write-through")
    sys.exit(0)
host = argv[argv.index("--host") + 1]
port = int(argv[argv.index("--port") + 1])
base = argv[argv.index("--base-path") + 1]
with open(os.path.join(base, "launches.jsonl"), "a") as f:
    f.write(json.dumps({"args": argv, "trust_env": os.environ.get("OMLX_TRUST_REMOTE_CODE"),
                        "ane": os.environ.get("OMLX_QWEN35_ANE_COMPILE_CACHE"),
                        "ssd_backend": os.environ.get("OMLX_SSD_CACHE_BACKEND"),
                        "offline": os.environ.get("HF_HUB_OFFLINE")}) + "\n")
class H(http.server.BaseHTTPRequestHandler):
    def reply(self, body):
        data = json.dumps(body).encode()
        self.send_response(200)
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)
    def do_GET(self):
        self.reply({"status": "healthy"} if self.path == "/health" else {"models": [{"id": "Qwen4-35B-A3B-oQ4e-mtp", "loaded": True}]})
    def do_POST(self):
        self.reply({"status": "ok"})
class S(socketserver.ThreadingMixIn, socketserver.TCPServer):
    daemon_threads = True
S((host, port), H).serve_forever()
"#;

fn launches(base: &Path) -> Vec<Value> {
    std::fs::read_to_string(base.join("launches.jsonl"))
        .unwrap_or_default()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

#[tokio::test]
async fn qwen4_requires_omlx_080_and_runs_with_trust_env_and_learner_cache() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let base = root.join("base");
    let models = root.join("models");
    std::fs::create_dir_all(&models).unwrap();

    // Older oMLX (< 0.8.0) gives helpful version hint when activating Qwen4.
    let qwen_dir = models.join("mlx-community/Qwen4-35B-A3B-oQ4e-mtp");
    std::fs::create_dir_all(&qwen_dir).unwrap();
    std::fs::write(qwen_dir.join("config.json"), r#"{"model_type":"qwen4"}"#).unwrap();
    let cli = base.join("oMLX.app/Contents/MacOS/omlx-cli");
    std::fs::create_dir_all(cli.parent().unwrap()).unwrap();
    script(&cli, "#!/bin/sh\nexit 0\n");
    write_plist(&base.join("oMLX.app"), "0.7.9");
    let sup = OmlxSupervisor::new(OmlxConfig::new(&base, &models));
    let err = sup.set_active_model("Qwen4-35B-A3B-oQ4e-mtp").await.unwrap_err();
    assert!(err.to_string().contains("0.8.0"), "{err}");

    // Boot with no Qwen4 on disk: no remote-code consent, learner cache flags on.
    std::fs::remove_dir_all(&qwen_dir).unwrap();
    write_plist(&base.join("oMLX.app"), "0.8.5");
    script(&cli, LEARNER_MOCK_OMLX);
    let mut cfg = OmlxConfig::new(&base, &models);
    cfg.port = 0;
    let sup = OmlxSupervisor::new(cfg)
        .with_timeouts(Duration::from_secs(30), Duration::from_millis(500));
    sup.start().await.unwrap();
    let first = &launches(&base)[0];
    assert_eq!(first["trust_env"], Value::Null);
    assert_eq!(first["ane"], "1");
    assert_eq!(first["ssd_backend"], "slab");
    assert_eq!(first["offline"], "1");
    let args: Vec<&str> = first["args"].as_array().unwrap().iter().map(|v| v.as_str().unwrap()).collect();
    assert!(!args.contains(&"--trust-remote-code"), "{args:?}");
    let cache_dir = base.join("cache");
    let at = args.iter().position(|a| *a == "--paged-ssd-cache-dir").unwrap();
    assert_eq!(args[at + 1], cache_dir.to_str().unwrap());
    assert!(args.windows(2).any(|w| w == ["--paged-ssd-cache-max-size", "20GB"]), "{args:?}");
    assert!(args.contains(&"--hot-cache-max-size"), "{args:?}");

    // Qwen4 arrives after boot: selecting it restarts the server with consent.
    let (_, first_pid) = sup.process_ids().unwrap();
    std::fs::create_dir_all(&qwen_dir).unwrap();
    std::fs::write(qwen_dir.join("config.json"), r#"{"model_type":"qwen4"}"#).unwrap();
    let status = sup.set_active_model("Qwen4-35B-A3B-oQ4e-mtp").await.unwrap();
    assert_eq!(status.active_model.as_deref(), Some("Qwen4-35B-A3B-oQ4e-mtp"));
    let all = launches(&base);
    assert_eq!(all.len(), 2, "{all:?}");
    assert_eq!(all[1]["trust_env"], "1");
    assert_ne!(sup.process_ids().unwrap().1, first_pid);
    wait_until("the first server to exit", || !alive(first_pid));

    // Already consenting: selecting it again does not restart.
    sup.set_active_model("Qwen4-35B-A3B-oQ4e-mtp").await.unwrap();
    assert_eq!(launches(&base).len(), 2);
    sup.stop().await.unwrap();
}

/// Writes 40 lines (one quoting its API key) and exits 7 before ever listening.
const CRASHING_OMLX: &str = "#!/bin/sh\ni=0\nwhile [ $i -lt 40 ]; do echo \"boot step $i\" >&2; i=$((i+1)); done\necho \"Traceback: key=$OMLX_API_KEY\" >&2\nexit 7\n";

#[tokio::test]
async fn a_crash_hands_the_observer_the_last_30_log_lines() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let binary = root.join("crashing-omlx");
    script(&binary, CRASHING_OMLX);
    let mut config = OmlxConfig::new(root.join("base"), root.join("models"));
    config.port = 0;
    config.binary_override = Some(binary);
    let supervisor =
        OmlxSupervisor::new(config).with_timeouts(Duration::from_secs(30), Duration::from_millis(500));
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
    assert!(matches!(fault, omlx::OmlxFault::CrashExit { exit_code: Some(7), .. }), "{fault:?}");
    assert_eq!(lines.len(), omlx::LOG_RING_LINES);
    assert_eq!(lines.last().unwrap(), "[didactum] oMLX exited: code=7 signal=- uptime_s=0");
    assert_eq!(lines[lines.len() - 2], "Traceback: key=<api-key>", "the minted key never survives");
    assert!(lines.iter().any(|l| l == "boot step 39"));
    assert_eq!(supervisor.recent_logs(), *lines);
}

const SWAP_MOCK_OMLX: &str = r#"#!/usr/bin/env python3
import http.server, json, os, socketserver, sys, threading

t = threading.Timer(30, os._exit, [3])
t.daemon = True
t.start()

argv = sys.argv[1:]
if argv[:2] == ["serve", "--help"]:
    print("usage: omlx serve")
    sys.exit(0)
host = argv[argv.index("--host") + 1]
port = int(argv[argv.index("--port") + 1])
base = argv[argv.index("--base-path") + 1]
key = os.environ["OMLX_API_KEY"]
state = {"loaded": ["model-a"]}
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
    let binary = root.join("swap-mock-omlx");
    script(&binary, SWAP_MOCK_OMLX);

    let mut config = OmlxConfig::new(&base, &models);
    config.port = 0;
    config.binary_override = Some(binary);
    let sup = OmlxSupervisor::new(config)
        .with_timeouts(Duration::from_secs(30), Duration::from_millis(500));

    // Auto-start: calling set_active_model while stopped launches managed oMLX and loads model-a.
    assert!(!sup.status().running);
    let status = sup.set_active_model("model-a").await.unwrap();
    assert!(status.running);
    assert_eq!(status.active_model.as_deref(), Some("model-a"));
    assert_eq!(status.loaded_models, ["model-a"]);

    // Switching from model-a -> model-b MUST unload model-a BEFORE loading model-b.
    let status = sup.set_active_model("model-b").await.unwrap();
    assert_eq!(status.active_model.as_deref(), Some("model-b"));
    assert_eq!(status.loaded_models, ["model-b"]);

    let reqs: Vec<String> = std::fs::read_to_string(base.join("requests.jsonl"))
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str::<Value>(l).unwrap()["path"].as_str().unwrap().to_string())
        .collect();
    let unload_pos = reqs
        .iter()
        .position(|p| p == "/v1/models/model-a/unload")
        .expect("must unload model-a before loading model-b");
    let load_b_pos = reqs
        .iter()
        .position(|p| p == "/v1/models/model-b/load")
        .expect("must load model-b");
    assert!(
        unload_pos < load_b_pos,
        "unload ({unload_pos}) must happen before load ({load_b_pos}): {reqs:?}"
    );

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
    let mut cfg = OmlxConfig::new(root.path().join("base"), root.path().join("models"));
    cfg.external_base_url = Some(base_url);
    let sup = OmlxSupervisor::new(cfg);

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
    let mut cfg = OmlxConfig::new(root.path().join("base"), root.path().join("models"));
    cfg.external_base_url = Some(base_url);
    let sup = OmlxSupervisor::new(cfg);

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
async fn external_omlx_falls_back_to_direct_download_when_admin_unsupported() {
    let root = tempfile::tempdir().unwrap();
    let models = root.path().join("models");

    // External oMLX server does NOT expose /admin/api/models/download (returns 404).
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

    let mut cfg = OmlxConfig::new(root.path().join("base"), &models);
    cfg.external_base_url = Some(ext.url.clone());
    let sup = OmlxSupervisor::new(cfg).with_hf_endpoint(&hf.url);
    assert!(sup.refresh_health().await.running);

    let (progress, events) = recorder();
    sup.download_model("lmstudio-community/gemma-4-12B-it-MLX-4bit", progress)
        .await
        .expect("external oMLX should fall back to direct download on AdminOutcome::Unsupported");

    let dest = models.join("lmstudio-community/gemma-4-12B-it-MLX-4bit");
    assert!(dest.join("config.json").is_file());
    assert_eq!(
        std::fs::read(dest.join("model.safetensors")).unwrap(),
        weights_bytes
    );
    assert!(events.lock().unwrap().last().unwrap().done);
}

const FAIL_ONLINE_MOCK_OMLX: &str = r#"#!/usr/bin/env python3
import http.server, json, os, socketserver, sys, threading

t = threading.Timer(30, os._exit, [3]); t.daemon = True; t.start()
argv = sys.argv[1:]
if argv[:2] == ["serve", "--help"]:
    print("usage: omlx serve")
    sys.exit(0)
if os.environ.get("HF_HUB_OFFLINE") != "1":
    sys.stderr.write("refused online launch\n")
    sys.exit(9)
host = argv[argv.index("--host") + 1]
port = int(argv[argv.index("--port") + 1])
class H(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        data = json.dumps({"status": "healthy"} if self.path == "/health" else {"models": [{"id": "tiny", "loaded": True}]}).encode()
        self.send_response(200)
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)
class S(socketserver.ThreadingMixIn, socketserver.TCPServer):
    daemon_threads = True
S((host, port), H).serve_forever()
"#;

#[tokio::test]
async fn set_offline_mode_records_last_error_when_relaunch_fails() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let binary = root.join("fail-online-omlx");
    script(&binary, FAIL_ONLINE_MOCK_OMLX);

    let mut cfg = OmlxConfig::new(root.join("base"), root.join("models"));
    cfg.port = 0;
    cfg.offline_mode = true;
    cfg.binary_override = Some(binary);
    let sup = OmlxSupervisor::new(cfg)
        .with_timeouts(Duration::from_secs(30), Duration::from_millis(500));

    let started = sup.start().await.unwrap();
    assert!(started.running && started.last_error.is_none());

    let err = sup.set_offline_mode(false).await.unwrap_err();
    let status = sup.status();
    assert!(!status.running);
    assert_eq!(
        status.last_error.as_deref(),
        Some(err.to_string().as_str()),
        "failed relaunch in set_offline_mode must populate status.last_error"
    );
}

const PRESERVE_ACTIVE_MOCK_OMLX: &str = r#"#!/usr/bin/env python3
import http.server, json, os, socketserver, sys, threading

t = threading.Timer(30, os._exit, [3]); t.daemon = True; t.start()
argv = sys.argv[1:]
if argv[:2] == ["serve", "--help"]:
    print("usage: omlx serve")
    sys.exit(0)
host = argv[argv.index("--host") + 1]
port = int(argv[argv.index("--port") + 1])
base = argv[argv.index("--base-path") + 1]
trust = os.environ.get("OMLX_TRUST_REMOTE_CODE") == "1"
# On relaunch with trust_remote_code, initially serve Qwen4 instead of inkling-local
# to verify restart_to_trust_remote_code restores the previous active model.
state = {"loaded": ["Qwen4-35B-A3B-oQ4e-mtp"] if trust else ["inkling-local"]}
with open(os.path.join(base, "launches.jsonl"), "a") as f:
    f.write(json.dumps({"trust": trust}) + "\n")

class H(http.server.BaseHTTPRequestHandler):
    def reply(self, code, body):
        data = json.dumps(body).encode()
        self.send_response(code)
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)
    def do_GET(self):
        if self.path == "/health":
            self.reply(200, {"status": "healthy"})
        elif self.path == "/v1/models/status":
            self.reply(200, {"models": [{"id": m, "loaded": True} for m in state["loaded"]]})
        else:
            self.reply(404, {})
    def do_POST(self):
        with open(os.path.join(base, "posts.jsonl"), "a") as f:
            f.write(json.dumps({"path": self.path}) + "\n")
        if self.path.startswith("/v1/models/") and self.path.endswith("/load"):
            mid = self.path[len("/v1/models/"):-len("/load")]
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
async fn restart_to_trust_remote_code_preserves_previous_active_model() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let base = root.join("base");
    let models = root.join("models");
    let binary = root.join("preserve-active-omlx");
    script(&binary, PRESERVE_ACTIVE_MOCK_OMLX);

    let hf = Server::start().await;
    let config_bytes = br#"{"model_type":"qwen4"}"#;
    let weights_bytes = b"qwen4-weights-0123456789";
    hf.json(
        "/api/models/mlx-community/Qwen4-35B-A3B-oQ4e-mtp/revision/main",
        json!({"sha": "cafe1234"}),
    );
    hf.json(
        "/api/models/mlx-community/Qwen4-35B-A3B-oQ4e-mtp/tree/cafe1234?recursive=true",
        json!([
            {"type": "file", "path": "config.json", "size": config_bytes.len()},
            {"type": "file", "path": "model.safetensors", "size": weights_bytes.len()},
        ]),
    );
    hf.put(
        "/mlx-community/Qwen4-35B-A3B-oQ4e-mtp/resolve/cafe1234/config.json",
        Route::Body(config_bytes.to_vec()),
    );
    hf.put(
        "/mlx-community/Qwen4-35B-A3B-oQ4e-mtp/resolve/cafe1234/model.safetensors",
        Route::Body(weights_bytes.to_vec()),
    );

    let mut cfg = OmlxConfig::new(&base, &models);
    cfg.port = 0;
    cfg.offline_mode = true;
    cfg.binary_override = Some(binary);
    let sup = OmlxSupervisor::new(cfg)
        .with_timeouts(Duration::from_secs(30), Duration::from_millis(500))
        .with_hf_endpoint(&hf.url);

    let started = sup.start().await.unwrap();
    assert_eq!(started.active_model.as_deref(), Some("inkling-local"));

    let (progress, _) = recorder();
    sup.download_model("mlx-community/Qwen4-35B-A3B-oQ4e-mtp", progress)
        .await
        .unwrap();

    // Server restarted with trust_remote_code, and restored inkling-local instead of switching.
    let all_launches = launches(&base);
    assert_eq!(all_launches.len(), 2, "{all_launches:?}");
    assert_eq!(all_launches[1]["trust"], true);
    let after = sup.status();
    assert_eq!(after.active_model.as_deref(), Some("inkling-local"));
    let posts = std::fs::read_to_string(base.join("posts.jsonl")).unwrap_or_default();
    assert!(
        posts.contains("/v1/models/inkling-local/load"),
        "expected reload of previous active model: {posts}"
    );

    sup.stop().await.unwrap();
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

    let mut cfg = OmlxConfig::new(root.path().join("base"), root.path().join("models"));
    cfg.external_base_url = Some(ext.url.clone());
    let sup = OmlxSupervisor::new(cfg);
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

#[tokio::test]
async fn external_omlx_reports_disjoint_models_dir_when_weights_only_in_didactum_folder() {
    let root = tempfile::tempdir().unwrap();
    let models = root.path().join("models");
    let gemma_dir = models.join("lmstudio-community/gemma-4-12B-it-MLX-4bit");
    std::fs::create_dir_all(&gemma_dir).unwrap();
    std::fs::write(gemma_dir.join("config.json"), br#"{"model_type":"gemma4"}"#).unwrap();
    std::fs::write(gemma_dir.join("model.safetensors"), b"fake-weights").unwrap();

    let ext = Server::start().await;
    ext.json("/health", json!({"status": "healthy"}));
    ext.json(
        "/v1/models/status",
        json!({"models": [{"id": "Inkling-2-Mini-4bit", "loaded": true}]}),
    );
    ext.json("/v1/models", json!({"data": [{"id": "Inkling-2-Mini-4bit"}]}));

    let mut cfg = OmlxConfig::new(root.path().join("base"), &models);
    cfg.external_base_url = Some(ext.url.clone());
    cfg.binary_override = Some(root.path().join("no-omlx"));
    let sup = OmlxSupervisor::new(cfg);
    assert!(sup.refresh_health().await.running);

    let err = sup
        .set_active_model("gemma-4-12B-it-MLX-4bit")
        .await
        .unwrap_err();
    let msg = err.to_string();
    assert!(
        msg.contains("external oMLX") && msg.contains("gemma-4-12B-it-MLX-4bit"),
        "expected actionable disjoint-folder error, got: {msg}"
    );
}

const RELOAD_DENIED_MOCK_OMLX: &str = r#"#!/usr/bin/env python3
import http.server, json, os, socketserver, sys, threading

t = threading.Timer(30, os._exit, [3]); t.daemon = True; t.start()
argv = sys.argv[1:]
if argv[:2] == ["serve", "--help"]:
    print("usage: omlx serve")
    sys.exit(0)
host = argv[argv.index("--host") + 1]
port = int(argv[argv.index("--port") + 1])
base = argv[argv.index("--base-path") + 1]
model_dir = argv[argv.index("--model-dir") + 1]

# Snapshot models visible at startup only (simulating /admin/api/reload returning 401).
discovered = []
for root_d, dirs, files in os.walk(model_dir):
    if "config.json" in files:
        discovered.append(os.path.basename(root_d))
state = {"loaded": discovered[:1] or ["inkling-local"], "discovered": discovered or ["inkling-local"]}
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
async fn set_active_model_restarts_managed_omlx_when_reload_returns_401() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let base = root.join("base");
    let models = root.join("models");
    let binary = root.join("reload-denied-omlx");
    script(&binary, RELOAD_DENIED_MOCK_OMLX);

    let mut cfg = OmlxConfig::new(&base, &models);
    cfg.port = 0;
    cfg.binary_override = Some(binary);
    let sup = OmlxSupervisor::new(cfg)
        .with_timeouts(Duration::from_secs(30), Duration::from_millis(500));

    let started = sup.start().await.unwrap();
    assert!(started.running);
    assert_eq!(launches(&base).len(), 1);

    // Simulate a new model landing in models_dir after boot (e.g., direct HF download).
    let gemma_dir = models.join("lmstudio-community/gemma-4-12B-it-MLX-4bit");
    std::fs::create_dir_all(&gemma_dir).unwrap();
    std::fs::write(gemma_dir.join("config.json"), br#"{"model_type":"gemma4"}"#).unwrap();
    std::fs::write(gemma_dir.join("model.safetensors"), b"fake-weights").unwrap();

    // /admin/api/reload returns 401 -> managed oMLX restarts, rescans models_dir, and loads 200.
    let switched = sup
        .set_active_model("gemma-4-12B-it-MLX-4bit")
        .await
        .expect("managed oMLX should restart to rescan when reload returns 401");
    assert_eq!(launches(&base).len(), 2);
    assert_eq!(
        switched.active_model.as_deref(),
        Some("gemma-4-12B-it-MLX-4bit")
    );

    sup.stop().await.unwrap();
}

/* ---- Issue #64: an oMLX.app someone else runs, with or without an API key ---- */

/// A running oMLX.app on loopback, discovered the way Didactum finds one, with the keys
/// `home` holds (`~/.omlx/settings.json`, ...) and `extra` tried first.
async fn discovered_external(
    server: &Server,
    home: &Path,
    extra: &[&str],
) -> (OmlxSupervisor, std::sync::Arc<std::sync::Mutex<Vec<omlx::OmlxFault>>>, tempfile::TempDir) {
    server.json("/health", json!({"status": "healthy", "default_model": "Qwen4-35B-A3B-4bit"}));
    server.json(
        "/v1/models/status",
        json!({"models": [{"id": "Qwen4-35B-A3B-4bit", "loaded": true}]}),
    );
    server.json("/v1/models", json!({"object": "list", "data": [{"id": "Qwen4-35B-A3B-4bit"}]}));
    let mut api_keys: Vec<String> = extra.iter().map(|k| k.to_string()).collect();
    api_keys.extend(omlx::api_keys_in_home(home));
    let root = tempfile::tempdir().unwrap();
    let mut config = OmlxConfig::new(root.path().join("omlx"), root.path().join("models"));
    config.auto_discover = true;
    let supervisor = OmlxSupervisor::new(config).with_discovery_candidates(vec![
        omlx::DiscoveryCandidate {
            base_url: server.url.clone(),
            api_keys,
            source: "running oMLX".into(),
        },
    ]);
    let faults = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let sink = faults.clone();
    supervisor.set_fault_observer(std::sync::Arc::new(move |f| sink.lock().unwrap().push(f)));
    (supervisor, faults, root)
}

fn omlx_settings(home: &Path, settings: Value) {
    std::fs::create_dir_all(home.join(".omlx")).unwrap();
    std::fs::write(home.join(".omlx/settings.json"), settings.to_string()).unwrap();
}

#[tokio::test]
async fn external_omlx_keyed_in_its_settings_authenticates_by_itself() {
    let home = tempfile::tempdir().unwrap();
    omlx_settings(home.path(), json!({"version": 1, "auth": {"api_key": "sk-omlx-app"}}));
    std::fs::write(home.path().join(".omlx/lan.key"), "some-other-key\n").unwrap();
    let server = Server::start().await;
    server.require_bearer("sk-omlx-app");
    // A stale environment key is tried first and refused; the settings key is adopted.
    let (supervisor, faults, _root) =
        discovered_external(&server, home.path(), &["stale-env-key"]).await;

    let status = supervisor.refresh_health().await;
    assert!(status.running && status.last_error.is_none(), "{status:?}");
    assert_eq!(status.active_model.as_deref(), Some("Qwen4-35B-A3B-4bit"));
    assert_eq!(supervisor.api_key().as_deref(), Some("sk-omlx-app"));
    assert!(faults.lock().unwrap().is_empty());
}

#[tokio::test]
async fn keyless_external_omlx_is_sent_no_bearer() {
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
async fn external_omlx_refusing_every_key_reports_auth401_with_a_way_out() {
    let home = tempfile::tempdir().unwrap();
    omlx_settings(home.path(), json!({"api_key": "sk-old"}));
    let server = Server::start().await;
    server.require_bearer("sk-current");
    let (supervisor, faults, _root) = discovered_external(&server, home.path(), &[]).await;

    let status = supervisor.refresh_health().await;
    // Found, not hidden: the learner sees the server and what to do about the key.
    assert_eq!(status.base_url.as_deref(), Some(server.url.as_str()));
    assert_eq!(status.last_error.as_deref(), Some(omlx::EXTERNAL_KEY_REJECTED));
    assert!(status.last_error.unwrap().contains("auth.api_key"));
    assert!(matches!(faults.lock().unwrap().as_slice(), [omlx::OmlxFault::Auth401]));

    // Reported once, not on every poll.
    supervisor.refresh_health().await;
    assert_eq!(faults.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn a_key_the_user_enters_overrides_discovery() {
    let home = tempfile::tempdir().unwrap();
    omlx_settings(home.path(), json!({"auth": {"api_key": "sk-old"}}));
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
async fn switching_to_didactum_local_model_detaches_discovered_external_and_starts_managed() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let base = root.join("base");
    let models = root.join("models");

    // Seed a Didactum-local Qwen4 model folder that the external oMLX does NOT know about.
    let qwen_dir = models.join("Qwen4-35B-A3B-oQ4e-mtp");
    std::fs::create_dir_all(&qwen_dir).unwrap();
    std::fs::write(qwen_dir.join("config.json"), r#"{"model_type":"qwen4"}"#).unwrap();
    std::fs::write(qwen_dir.join("model.safetensors"), b"weights").unwrap();

    // Install a Didactum-managed mock oMLX binary (version 0.8.6.2).
    let cli = base.join("oMLX.app/Contents/MacOS/omlx-cli");
    std::fs::create_dir_all(cli.parent().unwrap()).unwrap();
    write_plist(&base.join("oMLX.app"), "0.8.6.2");
    script(&cli, LEARNER_MOCK_OMLX);

    // External auto-discovered oMLX serves only Inkling-2-Mini-4bit and 404s on Qwen4.
    let external = Server::start().await;
    external.json(
        "/health",
        json!({"status": "healthy", "default_model": "Inkling-2-Mini-4bit"}),
    );
    external.json(
        "/v1/models/status",
        json!({"models": [{"id": "Inkling-2-Mini-4bit", "loaded": true}]}),
    );
    external.json("/admin/api/reload", json!({"status": "ok"}));

    let mut cfg = OmlxConfig::new(&base, &models);
    cfg.port = 0;
    cfg.auto_discover = true;
    let discovered = omlx::DiscoveredServer {
        base_url: external.url.clone(),
        api_key: None,
        source: "external oMLX (port 8000)".into(),
        version: None,
        engine: None,
    };
    let sup = OmlxSupervisor::new(cfg)
        .with_timeouts(Duration::from_secs(30), Duration::from_millis(500))
        .with_discovered_server(discovered)
        .with_discovery_candidates(vec![omlx::DiscoveryCandidate {
            base_url: external.url.clone(),
            source: "external oMLX (port 8000)".into(),
            api_keys: vec![],
        }]);

    let initial = sup.refresh_health().await;
    assert!(initial.running);
    assert_eq!(initial.base_url.as_deref(), Some(external.url.as_str()));
    assert_eq!(initial.active_model.as_deref(), Some("Inkling-2-Mini-4bit"));

    // Selecting Qwen4 automatically detaches from the auto-discovered external server,
    // launches Didactum's managed oMLX with remote-code consent + slab backend, and loads Qwen4.
    let switched = sup.set_active_model("Qwen4-35B-A3B-oQ4e-mtp").await.unwrap();
    assert!(switched.running && switched.last_error.is_none(), "{switched:?}");
    assert_ne!(switched.base_url.as_deref(), Some(external.url.as_str()));
    assert_eq!(switched.active_model.as_deref(), Some("Qwen4-35B-A3B-oQ4e-mtp"));
    let all = launches(&base);
    assert_eq!(all.len(), 1, "{all:?}");
    assert_eq!(all[0]["trust_env"], "1");
    assert_eq!(all[0]["ssd_backend"], "slab");

    // Subsequent health polls must stay on managed oMLX and never re-attach to external.
    let after_poll = sup.refresh_health().await;
    assert_ne!(after_poll.base_url.as_deref(), Some(external.url.as_str()));
    assert_eq!(after_poll.active_model.as_deref(), Some("Qwen4-35B-A3B-oQ4e-mtp"));
    sup.stop().await.unwrap();

    // Choosing an on-device model sets aside a configured server too.
    let mut explicit_cfg = OmlxConfig::new(&base, &models);
    explicit_cfg.port = 0;
    explicit_cfg.external_base_url = Some(external.url.clone());
    let explicit_sup = OmlxSupervisor::new(explicit_cfg)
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
async fn stale_auto_discovered_external_omlx_is_ignored_when_newer_managed_binary_is_installed() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().join("omlx");
    let models = dir.path().join("models");
    let cli = base.join("oMLX.app/Contents/MacOS/omlx-cli");
    std::fs::create_dir_all(cli.parent().unwrap()).unwrap();
    write_plist(&base.join("oMLX.app"), "0.8.6.4");
    script(&cli, LEARNER_MOCK_OMLX);

    // Stale external oMLX 0.8.5 running on another port.
    let stale_external = Server::start().await;
    stale_external.json(
        "/health",
        json!({"status": "healthy", "version": "0.8.5", "default_model": "Inkling-2-Mini-4bit"}),
    );
    stale_external.json(
        "/v1/models/status",
        json!({"models": [{"id": "Inkling-2-Mini-4bit", "loaded": true}]}),
    );

    let mut cfg = OmlxConfig::new(&base, &models);
    cfg.port = 0;
    cfg.auto_discover = true;
    let discovered = omlx::DiscoveredServer {
        base_url: stale_external.url.clone(),
        api_key: None,
        source: "running oMLX (127.0.0.1:8000)".into(),
        version: Some("0.8.5".into()),
        engine: None,
    };
    let sup = OmlxSupervisor::new(cfg)
        .with_timeouts(Duration::from_secs(30), Duration::from_millis(500))
        .with_discovered_server(discovered)
        .with_discovery_candidates(vec![omlx::DiscoveryCandidate {
            base_url: stale_external.url.clone(),
            source: "running oMLX (127.0.0.1:8000)".into(),
            api_keys: vec![],
        }]);

    // Stale 0.8.5 external server is ignored at startup and not re-bound on refresh_health.
    assert!(!sup.is_external());
    let polled = sup.refresh_health().await;
    assert!(!sup.is_external());
    assert_ne!(polled.base_url.as_deref(), Some(stale_external.url.as_str()));

    // Starting launches Didactum's newer managed 0.8.6.4 engine instead.
    let started = sup.start().await.unwrap();
    assert!(started.running);
    assert_eq!(started.omlx_version.as_deref(), Some("0.8.6.4"));
    assert_ne!(started.base_url.as_deref(), Some(stale_external.url.as_str()));
    sup.stop().await.unwrap();

    // Explicitly configured external URL is still respected even at 0.8.5.
    let mut explicit_cfg = OmlxConfig::new(&base, &models);
    explicit_cfg.external_base_url = Some(stale_external.url.clone());
    let explicit_sup = OmlxSupervisor::new(explicit_cfg);
    let explicit_status = explicit_sup.refresh_health().await;
    assert!(explicit_sup.is_external());
    assert!(explicit_status.running);
    assert_eq!(explicit_status.omlx_version.as_deref(), Some("0.8.5"));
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
