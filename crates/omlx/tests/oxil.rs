//! The supervisor driving a stub `oxil-server` through the real watchdog.

mod common;

use std::path::Path;
use std::time::Duration;

use common::{recorder, script, Route, Server};
use omlx::{EngineKind, OmlxConfig, OmlxSupervisor, OxilInstaller, PickerModel};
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
if argv == ["--check-mlx"]:
    # Records whether a server was still up while the new build was being checked.
    try:
        os.kill(int(open(os.path.join(base, "oxil.pid")).read()), 0)
        serving = "serving"
    except (OSError, ValueError):
        serving = "idle"
    with open(os.path.join(base, "calls.log"), "a") as f:
        f.write("check-mlx " + serving + "\n")
    sys.exit(0)
flags = {a: b for a, b in zip(argv, argv[1:]) if a.startswith("--")}
key = os.environ["OMLX_API_KEY" if omlx else "OXIL_API_KEY"]
loaded = set()

def log(line):
    with open(os.path.join(base, "calls.log"), "a") as f:
        f.write(line + "\n")

log("start " + ("omlx" if omlx else "oxil"))
if not omlx:
    with open(os.path.join(base, "oxil.pid"), "w") as f:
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

fn oxil_pid(root: &Path) -> u32 {
    let pid = std::fs::read_to_string(root.join("base/oxil.pid")).unwrap();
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

async fn falls_back_to_omlx(mode: &str) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let supervisor = supervisor(root, mode);
    supervisor.restore_active_model(Some("Qwen3-4B".into()));

    let status = supervisor.start().await.unwrap();
    assert!(status.running && status.last_error.is_none(), "{status:?}");
    assert_eq!(supervisor.running_engine(), Some(EngineKind::Omlx));
    assert_eq!(calls(root), ["start oxil", "start omlx"]);
    assert!(
        !alive(oxil_pid(root)),
        "the rejected server is still running"
    );

    // It is not tried again.
    supervisor.stop().await.unwrap();
    supervisor.start().await.unwrap();
    assert_eq!(calls(root), ["start oxil", "start omlx", "start omlx"]);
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
async fn status_reports_the_oxil_server_that_is_running() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let supervisor = supervisor(root, "managed");
    std::fs::write(root.join("base/ready"), "").unwrap();
    supervisor.set_active_model("Qwen3-4B").await.unwrap();

    // The model on disk changes under the server, so routing would now choose oMLX.
    model(root, "Qwen3-4B", "gemma4");
    let status = supervisor.status();
    let binary = root.join("oxil-server").display().to_string();
    assert_eq!(status.binary_path, Some(binary), "{status:?}");
    supervisor.stop().await.unwrap();
}

#[tokio::test]
async fn downloading_a_qwen4_model_leaves_oxil_running() {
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
    assert_eq!(supervisor.running_engine(), Some(EngineKind::Oxil));
    supervisor.stop().await.unwrap();
}

const FOLDER: &str = "oxil-v9.9.9-macos-arm64";

/// Tar `members` of `dir` and publish it, with its digest, as the latest release.
fn publish(server: &Server, dir: &Path, members: &[&str]) -> OxilInstaller {
    let archive = format!("{FOLDER}.tar.gz");
    let packed = std::process::Command::new("/usr/bin/tar")
        .current_dir(dir)
        .args(["-czPf", &archive])
        .args(members)
        .status()
        .unwrap();
    assert!(packed.success());
    let bytes = std::fs::read(dir.join(&archive)).unwrap();
    let digest = std::process::Command::new("/usr/bin/shasum")
        .args(["-a", "256"])
        .arg(dir.join(&archive))
        .output()
        .unwrap();
    let digest = String::from_utf8(digest.stdout).unwrap()[..64].to_string();
    let asset = json!({
        "name": archive,
        "size": bytes.len(),
        "digest": format!("sha256:{digest}"),
        "browser_download_url": format!("{}/{archive}", server.url),
    });
    server.json("/release", json!({ "assets": [asset] }));
    server.put(&format!("/{archive}"), Route::Body(bytes));

    let mut installer = OxilInstaller::new(dir.join("base"));
    installer.release_url = format!("{}/release", server.url);
    let xattr = dir.join("xattr");
    let log = dir.join("xattr.log").display().to_string();
    script(&xattr, &format!("#!/bin/sh\necho \"$@\" >> '{log}'\n"));
    installer.xattr_cmd = xattr;
    installer
}

async fn refused(installer: &OxilInstaller) -> String {
    let (progress, _) = recorder();
    let error = installer.install(progress).await.unwrap_err();
    assert!(!installer.base_dir.join("bin/oxil-server").exists());
    error.to_string()
}

#[tokio::test]
async fn refuses_archives_with_links_or_escaping_paths() {
    use std::os::unix::fs::symlink;

    let server = Server::start().await;
    let outside = tempfile::tempdir().unwrap();
    let external = outside.path().join("oxil-server");
    script(&external, "#!/bin/sh\nexit 0\n");

    for case in ["binary", "folder", "hardlink", "parent", "absolute"] {
        let dir = tempfile::tempdir().unwrap();
        let inner = dir.path().join(FOLDER);
        let mut members = vec![FOLDER.to_string()];
        if case == "folder" {
            symlink(outside.path(), &inner).unwrap();
        } else {
            std::fs::create_dir(&inner).unwrap();
            let binary = inner.join("oxil-server");
            if case == "binary" {
                symlink(&external, &binary).unwrap();
            } else {
                script(&binary, "#!/bin/sh\nexit 0\n");
            }
        }
        match case {
            "hardlink" => {
                std::fs::hard_link(inner.join("oxil-server"), inner.join("twin")).unwrap()
            }
            "parent" => members.push(format!("{FOLDER}/../{FOLDER}/oxil-server")),
            "absolute" => members.push(external.display().to_string()),
            _ => {}
        }
        let members: Vec<&str> = members.iter().map(String::as_str).collect();
        let error = refused(&publish(&server, dir.path(), &members)).await;
        assert!(error.contains("link or a path outside"), "{case}: {error}");
    }
}

#[tokio::test]
async fn a_link_the_listing_missed_is_still_not_installed() {
    let server = Server::start().await;
    let outside = tempfile::tempdir().unwrap();
    script(&outside.path().join("oxil-server"), "#!/bin/sh\nexit 0\n");

    for case in ["binary", "folder"] {
        let dir = tempfile::tempdir().unwrap();
        let inner = dir.path().join(FOLDER);
        std::fs::create_dir(&inner).unwrap();
        script(&inner.join("oxil-server"), "#!/bin/sh\nexit 0\n");
        let mut installer = publish(&server, dir.path(), &[FOLDER]);

        // A `tar` that lists the archive honestly, then unpacks a link.
        let link = match case {
            "binary" => format!(
                "mkdir \"$4/{FOLDER}\" && ln -s '{}/oxil-server' \"$4/{FOLDER}/oxil-server\"",
                outside.path().display()
            ),
            _ => format!("ln -s '{}' \"$4/{FOLDER}\"", outside.path().display()),
        };
        installer.tar_cmd = dir.path().join("tar");
        script(
            &installer.tar_cmd,
            &format!(
                "#!/bin/sh\ncase \"$1\" in\n-t*) exec /usr/bin/tar \"$@\" ;;\n*) {link} ;;\nesac\n"
            ),
        );
        let error = refused(&installer).await;
        assert!(error.contains("the release has no"), "{case}: {error}");
    }
}

#[tokio::test]
async fn a_server_that_cannot_load_mlx_is_not_installed() {
    let server = Server::start().await;
    let dir = tempfile::tempdir().unwrap();
    let inner = dir.path().join(FOLDER);
    std::fs::create_dir(&inner).unwrap();
    script(&inner.join("oxil-server"), "#!/bin/sh\nexit 1\n");
    let error = refused(&publish(&server, dir.path(), &[FOLDER])).await;
    assert!(error.contains("oxil-server failed"), "{error}");
}

#[tokio::test]
async fn installs_only_a_verified_tarball_whose_server_runs() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let folder = FOLDER;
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

/// A server that only passes `--check-mlx` when both libraries sit in `lib/` beside it.
const NEEDS_LIBS: &str = "#!/bin/sh\nd=$(dirname \"$0\")\n[ \"$1\" = --check-mlx ] && [ -f \"$d/lib/libmlx.dylib\" ] && [ -f \"$d/lib/mlx.metallib\" ]\n";

/// A self-contained release folder whose libraries read `tag`.
fn bundle(dir: &Path, tag: &str) {
    let lib = dir.join(FOLDER).join("lib");
    std::fs::create_dir_all(&lib).unwrap();
    script(&dir.join(FOLDER).join("oxil-server"), NEEDS_LIBS);
    for name in ["libmlx.dylib", "mlx.metallib"] {
        std::fs::write(lib.join(name), tag).unwrap();
    }
}

fn read(path: std::path::PathBuf) -> String {
    std::fs::read_to_string(path).unwrap()
}

fn chflags(flag: &str, path: &Path) {
    let status = std::process::Command::new("/usr/bin/chflags")
        .arg(flag)
        .arg(path)
        .status()
        .unwrap();
    assert!(status.success());
}

#[tokio::test]
async fn a_self_contained_release_installs_and_swaps_binary_and_libraries_together() {
    let server = Server::start().await;
    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join("base/bin");
    let (progress, _) = recorder();

    bundle(dir.path(), "one");
    let installer = publish(&server, dir.path(), &[FOLDER]);
    installer.install(progress.clone()).await.unwrap();
    assert_eq!(read(bin.join("lib/libmlx.dylib")), "one");
    assert_eq!(read(bin.join("lib/mlx.metallib")), "one");
    assert!(read(bin.join(".oxil-version")).starts_with("9.9.9\n"));
    assert!(!bin.join(".oxil-version.tmp").exists());
    let cleared = read(dir.path().join("xattr.log"));
    for file in ["/oxil-server", "/lib/libmlx.dylib", "/lib/mlx.metallib"] {
        let wanted = |line: &str| {
            line.starts_with("-dr com.apple.quarantine ")
                && line.ends_with(&format!("{FOLDER}{file}"))
        };
        assert!(cleared.lines().any(wanted), "{file}: {cleared}");
    }

    bundle(dir.path(), "two");
    let installer = publish(&server, dir.path(), &[FOLDER]);
    installer.install(progress.clone()).await.unwrap();
    assert_eq!(read(bin.join("lib/libmlx.dylib")), "two");
    assert_eq!(read(bin.join(".lib.prev/libmlx.dylib")), "one");

    // An immutable binary cannot be moved aside, after the libraries already have been.
    bundle(dir.path(), "three");
    let installer = publish(&server, dir.path(), &[FOLDER]);
    let installed = bin.join("oxil-server");
    chflags("uchg", &installed);
    let result = installer.install(progress.clone()).await;
    chflags("nouchg", &installed);
    assert!(result.is_err());
    assert_eq!(read(bin.join("lib/libmlx.dylib")), "two");
    assert_eq!(read(bin.join(".lib.prev/libmlx.dylib")), "one");
    assert_eq!(read(installed.clone()), NEEDS_LIBS);

    // A single-binary release leaves no libraries of another build behind.
    std::fs::remove_dir_all(dir.path().join(FOLDER).join("lib")).unwrap();
    script(&dir.path().join(FOLDER).join("oxil-server"), "#!/bin/sh\n");
    let installer = publish(&server, dir.path(), &[FOLDER]);
    installer.install(progress).await.unwrap();
    assert!(!bin.join("lib").exists());
    assert_eq!(read(bin.join(".lib.prev/libmlx.dylib")), "two");
    let base: Vec<_> = std::fs::read_dir(dir.path().join("base"))
        .unwrap()
        .flatten()
        .map(|e| e.file_name())
        .collect();
    assert_eq!(base, ["bin"], "staging is removed");
}

#[tokio::test]
async fn refuses_links_folders_and_escaping_paths_inside_lib() {
    use std::os::unix::fs::symlink;

    let server = Server::start().await;
    let outside = tempfile::tempdir().unwrap();
    let external = outside.path().join("libmlx.dylib");
    std::fs::write(&external, "evil").unwrap();

    for case in ["link", "folder-link", "parent"] {
        let dir = tempfile::tempdir().unwrap();
        bundle(dir.path(), "one");
        let lib = dir.path().join(FOLDER).join("lib");
        let mut members = vec![FOLDER.to_string()];
        match case {
            "link" => symlink(&external, lib.join("libjaccl.dylib")).unwrap(),
            "folder-link" => symlink(outside.path(), lib.join("more")).unwrap(),
            _ => members.push(format!("{FOLDER}/lib/../lib/libmlx.dylib")),
        }
        let members: Vec<&str> = members.iter().map(String::as_str).collect();
        let error = refused(&publish(&server, dir.path(), &members)).await;
        assert!(error.contains("link or a path outside"), "{case}: {error}");
    }

    // Plain folders pass the listing; a `tar` that lies gets links past it.
    for case in ["subfolder", "file-link", "lib-link"] {
        let dir = tempfile::tempdir().unwrap();
        bundle(dir.path(), "one");
        let lib = dir.path().join(FOLDER).join("lib");
        if case == "subfolder" {
            std::fs::create_dir(lib.join("more")).unwrap();
        }
        let mut installer = publish(&server, dir.path(), &[FOLDER]);
        let staged = format!("\"$4/{FOLDER}/lib\"");
        let tamper = match case {
            "file-link" => format!(
                "ln -sf '{}' \"$4/{FOLDER}/lib/libmlx.dylib\"",
                external.display()
            ),
            "lib-link" => format!(
                "rm -r {staged} && ln -s '{}' {staged}",
                outside.path().display()
            ),
            _ => ":".into(),
        };
        installer.tar_cmd = dir.path().join("tar");
        script(
            &installer.tar_cmd,
            &format!(
                "#!/bin/sh\ncase \"$1\" in\n-t*) exec /usr/bin/tar \"$@\" ;;\n*) /usr/bin/tar \"$@\" && {tamper} ;;\nesac\n"
            ),
        );
        let error = refused(&installer).await;
        assert!(error.contains("other than plain files"), "{case}: {error}");
        assert!(!installer.base_dir.join("bin/lib").exists());
    }
}

#[tokio::test]
async fn check_update_tells_builds_of_one_version_apart() {
    let server = Server::start().await;
    server.json(
        "/release",
        json!({ "tag_name": "v0.2.3-build.2", "html_url": "https://example.invalid/r", "body": " notes " }),
    );
    let mut installer = OxilInstaller::new("/nonexistent");
    installer.release_url = format!("{}/release", server.url);

    let info = installer
        .check_update(Some("0.2.3-build.1"), true)
        .await
        .unwrap();
    assert!(
        info.update_available && info.managed_by_didactum,
        "{info:?}"
    );
    assert_eq!(info.latest_version.as_deref(), Some("0.2.3-build.2"));
    assert_eq!(info.release_notes.as_deref(), Some("notes"));
    for current in [Some("v0.2.3-build.2"), Some("0.2.3"), Some("0.3.0"), None] {
        let info = installer.check_update(current, false).await.unwrap();
        assert!(!info.update_available, "{current:?}: {info:?}");
    }
}

/// A Mac with `base/` and no oMLX at all.
fn oxil_only(root: &Path, mode: &str) -> OmlxSupervisor {
    model(root, "Qwen3-4B", "qwen3");
    model(root, "gemma-4-12b", "gemma4");
    std::fs::create_dir_all(root.join("base/bin")).unwrap();
    let body = STUB
        .replace("@MODE@", mode)
        .replace("@BASE@", &root.join("base").display().to_string());
    script(&root.join("base/bin/oxil-server"), &body);
    let mut config = OmlxConfig::new(root.join("base"), root.join("models"));
    config.port = 0;
    config.auto_discover = false;
    config.binary_override = Some(root.join("no-omlx"));
    OmlxSupervisor::new(config)
        .with_oxil_binary(root.join("base/bin/oxil-server"))
        .with_engine_preference(None)
        .with_timeouts(Duration::from_secs(30), Duration::from_millis(500))
}

#[tokio::test]
async fn a_new_mac_with_only_oxil_is_installed_starts_and_switches_models() {
    let server = Server::start().await;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::create_dir_all(root.join("base")).unwrap();
    std::fs::write(root.join("base/ready"), "").unwrap();
    model(root, "Qwen3-4B", "qwen3");
    let stub = STUB
        .replace("@MODE@", "managed")
        .replace("@BASE@", &root.join("base").display().to_string());
    std::fs::create_dir(root.join(FOLDER)).unwrap();
    script(&root.join(FOLDER).join("oxil-server"), &stub);
    let (progress, _) = recorder();
    publish(&server, root, &[FOLDER])
        .install(progress)
        .await
        .unwrap();

    // Nothing is overridden: the managed binary is found where the installer put it.
    let mut config = OmlxConfig::new(root.join("base"), root.join("models"));
    config.port = 0;
    config.auto_discover = false;
    let supervisor = OmlxSupervisor::new(config).with_engine_preference(None);
    supervisor.restore_active_model(Some("Qwen3-4B".into()));

    let binary = root.join("base/bin/oxil-server").display().to_string();
    let status = supervisor.status();
    assert!(status.installed && !status.running, "{status:?}");
    assert_eq!(status.binary_path.as_ref(), Some(&binary));
    assert_eq!(status.install_source.as_deref(), Some("oxil-managed"));
    assert_eq!(status.omlx_version.as_deref(), Some("9.9.9"));

    let status = supervisor.start().await.unwrap();
    assert!(status.running && status.last_error.is_none(), "{status:?}");
    let status = supervisor.set_active_model("Qwen3-4B").await.unwrap();
    assert_eq!(status.loaded_models, ["Qwen3-4B"]);
    assert_eq!(supervisor.running_engine(), Some(EngineKind::Oxil));
    supervisor.stop().await.unwrap();
}

#[tokio::test]
async fn without_omlx_a_model_oxil_cannot_run_is_refused_and_oxil_stays_installed() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let supervisor = oxil_only(root, "managed");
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
    let supervisor = oxil_only(root, "open");

    for _ in 0..2 {
        assert!(supervisor.start().await.is_err());
        let status = supervisor.status();
        assert!(status.installed && !status.running, "{status:?}");
        assert!(!alive(oxil_pid(root)));
    }
    assert_eq!(calls(root), ["start oxil", "start oxil"]);
}

#[tokio::test]
async fn update_oxil_stages_before_stopping_and_restores_the_model() {
    let server = Server::start().await;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let supervisor = oxil_only(root, "managed");
    std::fs::write(root.join("base/ready"), "").unwrap();
    supervisor.set_active_model("Qwen3-4B").await.unwrap();
    let before = supervisor.process_ids().unwrap();
    let (progress, _) = recorder();

    // A build that cannot load MLX never stops the one serving.
    std::fs::create_dir(root.join(FOLDER)).unwrap();
    script(
        &root.join(FOLDER).join("oxil-server"),
        "#!/bin/sh\nexit 1\n",
    );
    let installer = publish(&server, root, &[FOLDER]);
    assert!(supervisor
        .update_oxil(&installer, progress.clone())
        .await
        .is_err());
    assert_eq!(supervisor.process_ids(), Some(before));

    let new_build = read(root.join("base/bin/oxil-server")) + "# new build\n";
    script(&root.join(FOLDER).join("oxil-server"), &new_build);
    let installer = publish(&server, root, &[FOLDER]);
    std::fs::remove_file(root.join("base/calls.log")).unwrap();
    let status = supervisor.update_oxil(&installer, progress).await.unwrap();

    assert!(status.running, "{status:?}");
    assert_eq!(status.active_model.as_deref(), Some("Qwen3-4B"));
    assert_eq!(status.loaded_models, ["Qwen3-4B"]);
    assert_eq!(status.omlx_version.as_deref(), Some("9.9.9"));
    assert_eq!(read(root.join("base/bin/oxil-server")), new_build);
    assert_ne!(supervisor.process_ids(), Some(before));
    let log = calls(root);
    assert_eq!(log[..2], ["check-mlx serving", "start oxil"], "{log:?}");
    assert!(
        log.contains(&"oxil /v1/models/Qwen3-4B/load".into()),
        "{log:?}"
    );
    supervisor.stop().await.unwrap();
}

/// Makes a path immutable until dropped, so a failing test still leaves it removable.
struct Immutable<'a>(&'a Path);

impl<'a> Immutable<'a> {
    fn new(path: &'a Path) -> Self {
        chflags("uchg", path);
        Self(path)
    }
}

impl Drop for Immutable<'_> {
    fn drop(&mut self) {
        chflags("nouchg", self.0);
    }
}

#[tokio::test]
async fn libraries_that_cannot_be_moved_aside_keep_the_older_backup() {
    let server = Server::start().await;
    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join("base/bin");
    let (progress, _) = recorder();
    for tag in ["one", "two"] {
        bundle(dir.path(), tag);
        let installer = publish(&server, dir.path(), &[FOLDER]);
        installer.install(progress.clone()).await.unwrap();
    }

    bundle(dir.path(), "three");
    let installer = publish(&server, dir.path(), &[FOLDER]);
    let lib = bin.join("lib");
    let locked = Immutable::new(&lib);
    assert!(installer.install(progress).await.is_err());
    drop(locked);

    assert_eq!(read(lib.join("libmlx.dylib")), "two");
    assert_eq!(read(bin.join(".lib.prev/libmlx.dylib")), "one");
}

#[tokio::test]
async fn a_failed_swap_from_a_single_binary_to_a_bundle_leaves_no_libraries() {
    let server = Server::start().await;
    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join("base/bin");
    let (progress, _) = recorder();
    std::fs::create_dir(dir.path().join(FOLDER)).unwrap();
    script(&dir.path().join(FOLDER).join("oxil-server"), "#!/bin/sh\n");
    let installer = publish(&server, dir.path(), &[FOLDER]);
    installer.install(progress.clone()).await.unwrap();

    bundle(dir.path(), "two");
    let installer = publish(&server, dir.path(), &[FOLDER]);
    let installed = bin.join("oxil-server");
    let locked = Immutable::new(&installed);
    assert!(installer.install(progress).await.is_err());
    drop(locked);

    assert!(!bin.join("lib").exists() && !bin.join(".lib.prev").exists());
    assert_eq!(read(installed.clone()), "#!/bin/sh\n");
}

#[tokio::test]
async fn a_failed_swap_from_a_bundle_to_a_single_binary_keeps_the_libraries() {
    let server = Server::start().await;
    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join("base/bin");
    let (progress, _) = recorder();
    bundle(dir.path(), "one");
    let installer = publish(&server, dir.path(), &[FOLDER]);
    installer.install(progress.clone()).await.unwrap();

    std::fs::remove_dir_all(dir.path().join(FOLDER).join("lib")).unwrap();
    script(&dir.path().join(FOLDER).join("oxil-server"), "#!/bin/sh\n");
    let installer = publish(&server, dir.path(), &[FOLDER]);
    let installed = bin.join("oxil-server");
    let locked = Immutable::new(&installed);
    assert!(installer.install(progress).await.is_err());
    drop(locked);

    assert_eq!(read(bin.join("lib/libmlx.dylib")), "one");
    assert!(!bin.join(".lib.prev").exists());
    assert_eq!(read(installed.clone()), NEEDS_LIBS);
}

#[tokio::test]
async fn a_replaced_binary_no_longer_reports_the_recorded_version() {
    let server = Server::start().await;
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().join("base");
    let (progress, _) = recorder();
    bundle(dir.path(), "one");
    let installer = publish(&server, dir.path(), &[FOLDER]);
    installer.install(progress).await.unwrap();

    let mut config = OmlxConfig::new(&base, dir.path().join("models"));
    config.auto_discover = false;
    config.binary_override = Some(dir.path().join("no-omlx"));
    let supervisor = OmlxSupervisor::new(config)
        .with_oxil_binary(base.join("bin/oxil-server"))
        .with_engine_preference(None);
    assert_eq!(supervisor.status().omlx_version.as_deref(), Some("9.9.9"));

    script(&base.join("bin/oxil-server"), "#!/bin/sh\n# by hand\n");
    assert_eq!(supervisor.status().omlx_version, None);
}

#[tokio::test]
async fn a_blank_release_tag_falls_back_to_the_tarball_name() {
    let server = Server::start().await;
    let dir = tempfile::tempdir().unwrap();
    let (progress, _) = recorder();
    bundle(dir.path(), "one");
    let installer = publish(&server, dir.path(), &[FOLDER]);
    let mut release: Value = match server.routes.lock().unwrap().get("/release") {
        Some(Route::Status(_, body)) | Some(Route::Body(body)) => {
            serde_json::from_slice(body).unwrap()
        }
        _ => panic!("no release published"),
    };
    release["tag_name"] = json!("  ");
    server.json("/release", release);
    installer.install(progress).await.unwrap();
    let record = read(dir.path().join("base/bin/.oxil-version"));
    assert!(record.starts_with("9.9.9\n"), "{record}");
}

#[tokio::test]
async fn an_omlx_only_model_is_not_downloaded_onto_an_oxil_only_mac() {
    let dir = tempfile::tempdir().unwrap();
    let supervisor = oxil_only(dir.path(), "managed");
    assert!(supervisor.is_oxil_only());
    let (progress, _) = recorder();
    let error = supervisor
        .download_model("mlx-community/Inkling-2-Mini-oQ4e-mtp", progress)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("install oMLX"), "{error}");
}

#[tokio::test]
async fn asking_for_omlx_never_falls_back_to_oxil() {
    let dir = tempfile::tempdir().unwrap();
    let supervisor =
        oxil_only(dir.path(), "managed").with_engine_preference(Some(EngineKind::Omlx));
    assert!(!supervisor.is_oxil_only());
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

/// An OXIL someone else runs, holding one model that is not on this Mac.
async fn oxil_elsewhere() -> Server {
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

/// A Mac with no oMLX, set up to use `server`; OXIL is wherever `base/bin` has it.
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
        .with_oxil_binary(root.join("base/bin/oxil-server"))
        .with_engine_preference(None)
        .with_timeouts(Duration::from_secs(30), Duration::from_millis(500))
}

fn install_stub(root: &Path, at: &str) {
    let stub = STUB
        .replace("@MODE@", "managed")
        .replace("@BASE@", &root.join("base").display().to_string());
    std::fs::create_dir_all(root.join(at)).unwrap();
    script(&root.join(at).join("oxil-server"), &stub);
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
    let server = oxil_elsewhere().await;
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
    assert_eq!(supervisor.running_engine(), Some(EngineKind::Oxil));
    assert_eq!(status.active_model.as_deref(), Some("Qwen3-4B"));
    // The server's model is still offered, as the server's.
    let served = row(&supervisor, SERVED).await;
    assert!(served.item.installed, "{served:?}");
    assert_eq!(served.item.fit_label, "Ready on OXIL");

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
    let server = oxil_elsewhere().await;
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
        "OXIL cannot run Gemma 4 yet; choose another model or install oMLX"
    );
    assert!(supervisor.is_external());
    // Not even fetched: an OXIL elsewhere cannot run it either.
    let (progress, _) = recorder();
    let error = supervisor
        .download_model(&format!("mlx-community/{inkling}"), progress)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("install oMLX"), "{error}");
    let error = supervisor.set_active_model("no-such-model").await.unwrap_err();
    assert_eq!(
        error.to_string(),
        "Connected external OXIL has no model named no-such-model"
    );
}

#[tokio::test]
async fn a_move_that_fails_leaves_the_server_answering() {
    let server = oxil_elsewhere().await;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let supervisor = attached(root, &server);
    script(&root.join("base/bin/oxil-server"), "#!/bin/sh\nexit 1\n");
    supervisor.refresh_health().await;

    supervisor.set_active_model("Qwen3-4B").await.unwrap_err();
    assert!(supervisor.is_external());
    let status = supervisor.status();
    assert!(status.running, "{status:?}");
    assert_eq!(status.active_model.as_deref(), Some(SERVED));
}

#[tokio::test]
async fn choosing_a_local_model_installs_oxil_when_no_engine_is_here() {
    let server = oxil_elsewhere().await;
    let releases = Server::start().await;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let supervisor = attached(root, &server);
    install_stub(root, FOLDER);
    let installer = publish(&releases, root, &[FOLDER]);
    supervisor.refresh_health().await;

    // Strict Offline Mode is on by default: no download behind the learner's back.
    let (progress, _) = recorder();
    let error = supervisor
        .use_model("Qwen3-4B", &installer, progress)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("Turn off Strict Offline Mode"), "{error}");
    assert!(supervisor.is_external() && releases.requests.lock().unwrap().is_empty());

    supervisor.set_offline_mode(false).await.unwrap();
    let (progress, _) = recorder();
    supervisor
        .use_model("Qwen3-4B", &installer, progress)
        .await
        .unwrap();
    assert_eq!(supervisor.running_engine(), Some(EngineKind::Oxil));
    supervisor.stop().await.unwrap();
}

#[tokio::test]
async fn a_discovered_oxil_is_not_mistaken_for_an_outdated_omlx() {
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
    assert!(found(Some(EngineKind::Oxil)).is_external());
}

#[tokio::test]
async fn an_unidentified_server_is_not_assumed_to_be_omlx() {
    // A router or proxy: healthy, with nothing that says which engine is behind it.
    let server = oxil_elsewhere().await;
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
        .filter(|call| *call == "oxil /v1/models/Qwen3-4B/load")
        .count();
    assert_eq!(loads, 2, "{log:?}");
}

#[tokio::test]
async fn a_failed_return_to_the_server_reloads_the_model_that_was_answering() {
    let server = oxil_elsewhere().await;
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
    assert_eq!(supervisor.running_engine(), Some(EngineKind::Oxil));
    assert_answering_again(&supervisor, root);
    supervisor.stop().await.unwrap();
}

#[tokio::test]
async fn a_discovered_server_that_drops_during_the_return_stays_set_aside() {
    // One OXIL cannot run here, so only the server could have served it.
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
        .with_oxil_binary(root.join("base/bin/oxil-server"))
        .with_engine_preference(None)
        .with_timeouts(Duration::from_secs(30), Duration::from_millis(500))
        .with_discovered_server(omlx::DiscoveredServer {
            base_url: server.url.clone(),
            api_key: None,
            source: "local router".into(),
            version: None,
            engine: Some(EngineKind::Oxil),
        });
    supervisor.set_active_model("Qwen3-4B").await.unwrap();
    assert!(!supervisor.is_external());

    server.put(
        "/health",
        Route::Status("500 Internal Server Error", b"{}".to_vec()),
    );
    supervisor.set_active_model(only_there).await.unwrap_err();

    assert!(!supervisor.is_external() && supervisor.prefers_managed());
    assert_eq!(supervisor.running_engine(), Some(EngineKind::Oxil));
    assert_answering_again(&supervisor, root);
    supervisor.stop().await.unwrap();
}
