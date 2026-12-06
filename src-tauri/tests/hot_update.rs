use std::collections::HashMap;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use didactum_desktop_lib::commands::dispatch_command;
use didactum_desktop_lib::headless::HeadlessServer;
use didactum_desktop_lib::hot_update::{HotBundleManager, HotStartupOutcome};
use didactum_desktop_lib::state::{AppEvent, AppState, AppStateConfig};
use didactum_desktop_lib::updater::{self, StagedOutcome, Tools, Updater};
use serde_json::json;
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::oneshot;

struct TempDir(PathBuf);

impl TempDir {
    fn new(prefix: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "didactum-hot-{prefix}-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir.canonicalize().unwrap())
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Minimal loopback HTTP server serving fixed byte payloads and counting hits per path.
struct MockHttpServer {
    origin: String,
    hits: Arc<std::sync::Mutex<HashMap<String, usize>>>,
    stop: Option<oneshot::Sender<()>>,
    handle: Option<tokio::task::JoinHandle<()>>,
}

impl MockHttpServer {
    async fn spawn(routes: HashMap<String, Vec<u8>>) -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let routes = Arc::new(routes);
        let hits = Arc::new(std::sync::Mutex::new(HashMap::new()));
        let (tx, mut rx) = oneshot::channel::<()>();

        let routes_bg = Arc::clone(&routes);
        let hits_bg = Arc::clone(&hits);

        let handle = tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = &mut rx => break,
                    accepted = listener.accept() => {
                        let Ok((mut stream, _)) = accepted else { break; };
                        let routes = Arc::clone(&routes_bg);
                        let hits = Arc::clone(&hits_bg);
                        tokio::spawn(async move {
                            let mut buf = [0u8; 4096];
                            let n = stream.read(&mut buf).await.unwrap_or(0);
                            if n == 0 {
                                return;
                            }
                            let req = String::from_utf8_lossy(&buf[..n]);
                            let path = req
                                .lines()
                                .next()
                                .and_then(|l| l.split_whitespace().nth(1))
                                .unwrap_or("/")
                                .split('?')
                                .next()
                                .unwrap_or("/")
                                .to_string();
                            *hits.lock().unwrap().entry(path.clone()).or_insert(0) += 1;

                            if let Some(body) = routes.get(&path) {
                                let head = format!(
                                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                                    body.len()
                                );
                                let _ = stream.write_all(head.as_bytes()).await;
                                let _ = stream.write_all(body).await;
                            } else {
                                let resp = b"HTTP/1.1 404 Not Found\r\nContent-Length: 9\r\nConnection: close\r\n\r\nnot found";
                                let _ = stream.write_all(resp).await;
                            }
                            let _ = stream.shutdown().await;
                        });
                    }
                }
            }
        });

        Self {
            origin: format!("http://127.0.0.1:{port}"),
            hits,
            stop: Some(tx),
            handle: Some(handle),
        }
    }

    fn hits_for(&self, path: &str) -> usize {
        *self.hits.lock().unwrap().get(path).unwrap_or(&0)
    }

    async fn stop(mut self) {
        if let Some(tx) = self.stop.take() {
            let _ = tx.send(());
        }
        if let Some(h) = self.handle.take() {
            let _ = h.await;
        }
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

/// Builds a valid `hot-bundle.tar.gz` archive containing `manifest.json`, `web/`, and `runtime/`.
#[allow(clippy::too_many_arguments)]
fn build_hot_bundle_tar_gz(
    tmp: &Path,
    version: &str,
    min_native_version: &str,
    runtime_js: &[u8],
    kit_js: &[u8],
    kit_css: &[u8],
    entry_js_body: &[u8],
    entry_css_body: &[u8],
) -> (Vec<u8>, String) {
    let stage = tmp.join(format!("bundle-src-{}", uuid::Uuid::new_v4().simple()));
    std::fs::create_dir_all(stage.join("web/assets")).unwrap();
    std::fs::create_dir_all(stage.join("runtime")).unwrap();

    let entry_js = "assets/index-hot.js";
    let entry_css = "assets/index-hot.css";
    std::fs::write(stage.join("web").join(entry_js), entry_js_body).unwrap();
    std::fs::write(stage.join("web").join(entry_css), entry_css_body).unwrap();
    std::fs::write(stage.join("runtime/runtime.js"), runtime_js).unwrap();
    std::fs::write(stage.join("runtime/kit.js"), kit_js).unwrap();
    std::fs::write(stage.join("runtime/kit.css"), kit_css).unwrap();

    let mut files = serde_json::Map::new();
    files.insert(format!("web/{entry_js}"), json!(sha256_hex(entry_js_body)));
    files.insert(format!("web/{entry_css}"), json!(sha256_hex(entry_css_body)));
    files.insert("runtime/runtime.js".into(), json!(sha256_hex(runtime_js)));
    files.insert("runtime/kit.js".into(), json!(sha256_hex(kit_js)));
    files.insert("runtime/kit.css".into(), json!(sha256_hex(kit_css)));

    let manifest = json!({
        "version": version,
        "buildSha": "deadbeef1234",
        "minNativeVersion": min_native_version,
        "entryJs": entry_js,
        "entryCss": entry_css,
        "files": files,
    });
    std::fs::write(
        stage.join("manifest.json"),
        serde_json::to_vec_pretty(&manifest).unwrap(),
    )
    .unwrap();

    let archive_path = tmp.join(format!("hot-{}.tar.gz", uuid::Uuid::new_v4().simple()));
    let status = std::process::Command::new("/usr/bin/tar")
        .env("COPYFILE_DISABLE", "1")
        .args(["-czf"])
        .arg(&archive_path)
        .arg("-C")
        .arg(&stage)
        .args(["manifest.json", "web", "runtime"])
        .status()
        .unwrap();
    assert!(status.success(), "tar create hot bundle failed");
    let bytes = std::fs::read(&archive_path).unwrap();
    let sha = sha256_hex(&bytes);
    (bytes, sha)
}

/// Constructs a raw POSIX tar archive in-memory (allowing crafted paths / symlinks for security tests),
/// then compresses it with `/usr/bin/gzip`.
fn build_raw_tar_gz(entries: &[(&str, u8, &[u8], Option<&str>)]) -> (Vec<u8>, String) {
    let mut tar = Vec::new();
    for &(name, typeflag, data, linkname) in entries {
        let mut header = [0u8; 512];
        let name_bytes = name.as_bytes();
        header[..name_bytes.len().min(100)].copy_from_slice(&name_bytes[..name_bytes.len().min(100)]);
        header[100..108].copy_from_slice(b"0000644\0");
        header[108..116].copy_from_slice(b"0000000\0");
        header[116..124].copy_from_slice(b"0000000\0");
        let size_octal = format!("{:011o}\0", data.len());
        header[124..136].copy_from_slice(size_octal.as_bytes());
        header[136..148].copy_from_slice(b"00000000000\0");
        header[148..156].copy_from_slice(b"        ");
        header[156] = typeflag;
        if let Some(link) = linkname {
            let lb = link.as_bytes();
            header[157..157 + lb.len().min(100)].copy_from_slice(&lb[..lb.len().min(100)]);
        }
        header[257..263].copy_from_slice(b"ustar\0");
        header[263..265].copy_from_slice(b"00");
        let sum: u32 = header.iter().map(|&b| u32::from(b)).sum();
        let sum_str = format!("{sum:06o}\0 ");
        header[148..156].copy_from_slice(sum_str.as_bytes());

        tar.extend_from_slice(&header);
        tar.extend_from_slice(data);
        let pad = (512 - (data.len() % 512)) % 512;
        tar.extend(std::iter::repeat_n(0u8, pad));
    }
    tar.extend(std::iter::repeat_n(0u8, 1024));

    let mut child = std::process::Command::new("/usr/bin/gzip")
        .args(["-c"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.as_mut().unwrap().write_all(&tar).unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    let sha = sha256_hex(&out.stdout);
    (out.stdout, sha)
}

fn fake_native_app_archive(tmp: &Path, version: &str) -> (Vec<u8>, String) {
    let build = tmp.join(format!("app-build-{}", uuid::Uuid::new_v4().simple()));
    let app = build.join("Didactum.app");
    std::fs::create_dir_all(app.join("Contents/MacOS")).unwrap();
    std::fs::write(
        app.join("Contents/Info.plist"),
        format!(
            "<?xml version=\"1.0\"?><plist version=\"1.0\"><dict>\n\
             <key>CFBundleExecutable</key>\n<string>didactum-desktop</string>\n\
             <key>CFBundleShortVersionString</key>\n<string>{version}</string>\n</dict></plist>"
        ),
    )
    .unwrap();
    let exe = app.join("Contents/MacOS/didactum-desktop");
    std::fs::write(&exe, "#!/bin/sh\nexit 0\n").unwrap();
    std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();

    let archive = tmp.join(format!("app-{}.tar.gz", uuid::Uuid::new_v4().simple()));
    let status = std::process::Command::new("/usr/bin/tar")
        .env("COPYFILE_DISABLE", "1")
        .args(["-czf"])
        .arg(&archive)
        .arg("-C")
        .arg(&build)
        .arg("Didactum.app")
        .status()
        .unwrap();
    assert!(status.success());
    let bytes = std::fs::read(&archive).unwrap();
    let sha = sha256_hex(&bytes);
    (bytes, sha)
}

fn stub_tools(dir: &Path) -> Tools {
    let codesign = dir.join("stub-codesign");
    std::fs::write(&codesign, "#!/bin/sh\nexit 0\n").unwrap();
    std::fs::set_permissions(&codesign, std::fs::Permissions::from_mode(0o755)).unwrap();
    Tools {
        tar: "/usr/bin/tar".into(),
        xattr: "/usr/bin/true".into(),
        codesign,
        plutil: "/usr/bin/plutil".into(),
        lsregister: "/usr/bin/true".into(),
    }
}

async fn http_get(origin: &str, path: &str) -> (u16, String) {
    let host_port = origin.strip_prefix("http://").unwrap();
    let mut stream = tokio::net::TcpStream::connect(host_port).await.unwrap();
    let req = format!("GET {path} HTTP/1.1\r\nHost: {host_port}\r\nConnection: close\r\n\r\n");
    stream.write_all(req.as_bytes()).await.unwrap();
    let mut out = Vec::new();
    stream.read_to_end(&mut out).await.unwrap();
    let split = out.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
    let head = String::from_utf8_lossy(&out[..split]);
    let status: u16 = head[9..12].parse().unwrap();
    let body = String::from_utf8_lossy(&out[split + 4..]).into_owned();
    (status, body)
}

async fn init_test_state(data_dir: &Path) -> Arc<AppState> {
    let cfg = AppStateConfig {
        data_dir: data_dir.to_path_buf(),
        extra_app_origins: Vec::new(),
        external_omlx_url: Some("http://127.0.0.1:1".into()),
        external_omlx_api_key: None,
        omlx_binary_override: None,
    };
    Arc::new(AppState::init(cfg).await.expect("init AppState"))
}

#[tokio::test]
async fn stages_over_loopback_and_activates_live_with_zero_network_calls() {
    let tmp = TempDir::new("live-apply");
    let data_dir = tmp.path().join("data");
    let state = init_test_state(&data_dir).await;

    let hot_runtime = b"/* HOT-RUNTIME-V99 */\nconsole.log('hot-runtime');";
    let hot_kit_js = b"/* HOT-KIT-JS-V99 */\nconsole.log('hot-kit');";
    let hot_kit_css = b"/* HOT-KIT-CSS-V99 */ body { --hot: 1; }";
    let hot_entry_js = b"console.log('hot-web-bundle-v99');";
    let hot_entry_css = b":root { --hot-ui: 1; }";

    let (bundle_bytes, bundle_sha) = build_hot_bundle_tar_gz(
        tmp.path(),
        "99.0.1",
        "0.2.0",
        hot_runtime,
        hot_kit_js,
        hot_kit_css,
        hot_entry_js,
        hot_entry_css,
    );
    let latest_json = serde_json::to_vec(&json!({
        "version": "99.0.1",
        "buildSha": "deadbeef1234",
        "sha256": "a".repeat(64),
        "size": 10_000_000,
        "url": "Didactum.app.tar.gz",
        "hotUrl": "hot-bundle.tar.gz",
        "hotSha256": bundle_sha,
        "hotSize": bundle_bytes.len(),
        "minNativeVersion": "0.2.0",
        "notes": "Instant zero-restart UI & Study Kit refresh"
    }))
    .unwrap();

    let mut routes = HashMap::new();
    routes.insert("/latest.json".into(), latest_json);
    routes.insert("/hot-bundle.tar.gz".into(), bundle_bytes);
    let server = MockHttpServer::spawn(routes).await;

    // Configure loopback update source (allowed even in Strict Offline Mode).
    let manifest_url = format!("{}/latest.json", server.origin);
    dispatch_command(
        &state,
        "app_update_set_source",
        json!({ "source": manifest_url }),
    )
    .await
    .unwrap();

    // Stage: MUST fetch ONLY hot-bundle.tar.gz and NEVER request Didactum.app.tar.gz.
    let status = dispatch_command(&state, "app_update_stage", json!({}))
        .await
        .unwrap();
    assert_eq!(status["state"], "ready");
    assert_eq!(status["mode"], "live");
    assert_eq!(status["liveReady"], true);
    assert_eq!(status["latestVersion"], "99.0.1");
    assert_eq!(server.hits_for("/hot-bundle.tar.gz"), 1);
    assert_eq!(
        server.hits_for("/Didactum.app.tar.gz"),
        0,
        "live hot staging must NEVER download the full .app archive"
    );

    // Stop the HTTP server COMPLETELY before activating: proves ZERO network calls on apply!
    server.stop().await;

    // Even with Kiosk Mode locked, a live hot update applies seamlessly without unlocking or quitting!
    dispatch_command(&state, "kiosk_set_password", json!({ "newPassword": "chalk-board" }))
        .await
        .unwrap();
    dispatch_command(&state, "kiosk_enable", json!({ "password": "chalk-board" }))
        .await
        .unwrap();
    assert!(state.kiosk.is_active());

    let mut events = state.event_tx.subscribe();
    let started = std::time::Instant::now();
    let applied = dispatch_command(&state, "app_update_apply", json!({}))
        .await
        .unwrap();
    let elapsed = started.elapsed();

    assert_eq!(applied["liveApplied"], true);
    assert_eq!(applied["relaunching"], false);
    assert_eq!(applied["version"], "99.0.1");
    assert!(
        elapsed.as_millis() < 500,
        "live hot apply should be near-instant, took {}ms",
        elapsed.as_millis()
    );
    assert!(
        state.kiosk.is_active(),
        "Kiosk Mode must remain locked across live hot updates"
    );

    // Verify AppEvent::HotUpdateApplied was broadcast.
    let mut saw_hot_event = false;
    while let Ok(ev) = events.try_recv() {
        if let AppEvent::HotUpdateApplied { version, notes, .. } = ev {
            assert_eq!(version, "99.0.1");
            assert_eq!(notes, "Instant zero-restart UI & Study Kit refresh");
            saw_hot_event = true;
        }
    }
    assert!(saw_hot_event, "expected AppEvent::HotUpdateApplied");

    // Verify ContentServer IMMEDIATELY serves the new runtime.js, kit.js, kit.css in-memory!
    let runtime_ver = applied["runtimeVersion"].as_str().unwrap();
    assert!(runtime_ver.starts_with("hot-99.0.1-"), "{runtime_ver}");

    let (st_rt, body_rt) = http_get(
        &state.content_origin,
        &format!("/__didactum/runtime.{runtime_ver}.js"),
    )
    .await;
    assert_eq!(st_rt, 200);
    assert!(body_rt.contains("HOT-RUNTIME-V99"), "{body_rt}");

    let (st_kjs, body_kjs) = http_get(
        &state.content_origin,
        &format!("/__didactum/kit.{runtime_ver}.js"),
    )
    .await;
    assert_eq!(st_kjs, 200);
    assert!(body_kjs.contains("HOT-KIT-JS-V99"), "{body_kjs}");

    let (st_kcss, body_kcss) = http_get(
        &state.content_origin,
        &format!("/__didactum/kit.{runtime_ver}.css"),
    )
    .await;
    assert_eq!(st_kcss, 200);
    assert!(body_kcss.contains("HOT-KIT-CSS-V99"), "{body_kcss}");

    // Verify didactum-hot:// protocol serves manifest.json and /web/* strictly with traversal blocked!
    let manifest_resp = state.serve_hot_protocol("/manifest.json");
    assert_eq!(manifest_resp.status, 200);
    assert!(manifest_resp.content_type.contains("application/json"));
    let parsed: serde_json::Value = serde_json::from_slice(&manifest_resp.body).unwrap();
    assert_eq!(parsed["entryJs"], "assets/index-hot.js");
    assert_eq!(parsed["entryCss"], "assets/index-hot.css");

    let js_resp = state.serve_hot_protocol("/web/assets/index-hot.js");
    assert_eq!(js_resp.status, 200);
    assert!(js_resp.content_type.contains("application/javascript"));
    assert_eq!(js_resp.body, hot_entry_js);

    let css_resp = state.serve_hot_protocol("/web/assets/index-hot.css");
    assert_eq!(css_resp.status, 200);
    assert!(css_resp.content_type.contains("text/css"));
    assert_eq!(css_resp.body, hot_entry_css);

    assert_eq!(state.serve_hot_protocol("/web/../../active.json").status, 400);
    assert_eq!(state.serve_hot_protocol("/web/%2e%2e/manifest.json").status, 400);

    // Confirm boot_ok clears pending_boot cleanly.
    let ok = dispatch_command(&state, "app_hot_boot_ok", json!({}))
        .await
        .unwrap();
    assert_eq!(ok["ok"], true);
    assert_eq!(ok["confirmed"], true);
    assert!(!state.hot_updates.pending_boot_path().exists());

    state.shutdown().await;
}

#[tokio::test]
async fn rejects_tampered_sha256_path_traversal_and_symlinks() {
    let tmp = TempDir::new("security");
    let data_dir = tmp.path().join("data");
    let manager = Arc::new(HotBundleManager::new(&data_dir));
    let updater = Updater::with_hot_manager(stub_tools(tmp.path()), Arc::clone(&manager));
    let fake_exe = tmp.path().join("target/debug/didactum-desktop");

    // 1. Tampered SHA-256 must fail closed and leave nothing staged.
    let (good_bytes, good_sha) = build_hot_bundle_tar_gz(
        tmp.path(),
        "99.1.0",
        "0.2.0",
        b"rt",
        b"kjs",
        b"kcss",
        b"js",
        b"css",
    );
    let bad_sha: String = good_sha.chars().rev().collect();
    let mut routes = HashMap::new();
    routes.insert(
        "/latest.json".into(),
        serde_json::to_vec(&json!({
            "version": "99.1.0",
            "sha256": "a".repeat(64),
            "url": "Didactum.app.tar.gz",
            "hotUrl": "hot-bundle.tar.gz",
            "hotSha256": bad_sha,
            "hotSize": good_bytes.len(),
            "minNativeVersion": "0.2.0"
        }))
        .unwrap(),
    );
    routes.insert("/hot-bundle.tar.gz".into(), good_bytes);
    let server = MockHttpServer::spawn(routes).await;
    let url = format!("{}/latest.json", server.origin);
    let err = updater
        .check_and_stage_two_tier(Some(&url), true, &fake_exe, "0.2.0")
        .await
        .unwrap_err();
    assert!(
        err.message.to_ascii_lowercase().contains("sha-256")
            || err.message.to_ascii_lowercase().contains("hash")
            || err.message.to_ascii_lowercase().contains("mismatch")
            || err.message.to_ascii_lowercase().contains("digest"),
        "expected checksum error, got: {}",
        err.message
    );
    assert!(updater.ready_live().is_none());
    server.stop().await;

    // 2. Path traversal entry (`../evil.txt`) inside a valid-SHA tar.gz must be rejected!
    let (trav_bytes, trav_sha) = build_raw_tar_gz(&[
        ("../escaped.txt", b'0', b"pwned", None),
        ("manifest.json", b'0', b"{}", None),
    ]);
    let mut routes = HashMap::new();
    routes.insert(
        "/latest.json".into(),
        serde_json::to_vec(&json!({
            "version": "99.1.1",
            "sha256": "a".repeat(64),
            "url": "Didactum.app.tar.gz",
            "hotUrl": "hot-bundle.tar.gz",
            "hotSha256": trav_sha,
            "hotSize": trav_bytes.len(),
            "minNativeVersion": "0.2.0"
        }))
        .unwrap(),
    );
    routes.insert("/hot-bundle.tar.gz".into(), trav_bytes);
    let server = MockHttpServer::spawn(routes).await;
    let url = format!("{}/latest.json", server.origin);
    let err = updater
        .check_and_stage_two_tier(Some(&url), true, &fake_exe, "0.2.0")
        .await
        .unwrap_err();
    assert!(
        err.message.contains("traversal") || err.message.contains("unsafe"),
        "expected traversal rejection, got: {}",
        err.message
    );
    assert!(!data_dir.join("hot-bundles/escaped.txt").exists());
    server.stop().await;

    // 3. Symlink entry inside a valid-SHA tar.gz must be rejected!
    let (sym_bytes, sym_sha) = build_raw_tar_gz(&[(
        "web/link.js",
        b'2',
        b"",
        Some("/etc/passwd"),
    )]);
    let mut routes = HashMap::new();
    routes.insert(
        "/latest.json".into(),
        serde_json::to_vec(&json!({
            "version": "99.1.2",
            "sha256": "a".repeat(64),
            "url": "Didactum.app.tar.gz",
            "hotUrl": "hot-bundle.tar.gz",
            "hotSha256": sym_sha,
            "hotSize": sym_bytes.len(),
            "minNativeVersion": "0.2.0"
        }))
        .unwrap(),
    );
    routes.insert("/hot-bundle.tar.gz".into(), sym_bytes);
    let server = MockHttpServer::spawn(routes).await;
    let url = format!("{}/latest.json", server.origin);
    let err = updater
        .check_and_stage_two_tier(Some(&url), true, &fake_exe, "0.2.0")
        .await
        .unwrap_err();
    assert!(
        err.message.contains("link"),
        "expected symlink rejection, got: {}",
        err.message
    );
    server.stop().await;
}

#[tokio::test]
async fn min_native_version_gating_selects_live_or_falls_back_to_native() {
    let tmp = TempDir::new("gating");
    let data_dir = tmp.path().join("data");
    let apps_dir = tmp.path().join("Applications");
    let running_app = apps_dir.join("Didactum.app");
    std::fs::create_dir_all(running_app.join("Contents/MacOS")).unwrap();
    let exe = running_app.join("Contents/MacOS/didactum-desktop");
    std::fs::write(&exe, "#!/bin/sh\nexit 0\n").unwrap();

    let (hot_bytes, hot_sha) = build_hot_bundle_tar_gz(
        tmp.path(),
        "99.2.0",
        "0.3.0",
        b"rt",
        b"kjs",
        b"kcss",
        b"js",
        b"css",
    );
    let (native_bytes, native_sha) = fake_native_app_archive(tmp.path(), "99.2.0");

    let mut routes = HashMap::new();
    routes.insert(
        "/latest.json".into(),
        serde_json::to_vec(&json!({
            "version": "99.2.0",
            "sha256": native_sha,
            "size": native_bytes.len(),
            "url": "Didactum.app.tar.gz",
            "hotUrl": "hot-bundle.tar.gz",
            "hotSha256": hot_sha,
            "hotSize": hot_bytes.len(),
            "minNativeVersion": "0.3.0",
            "notes": "Requires 0.3.0 native ABI"
        }))
        .unwrap(),
    );
    routes.insert("/hot-bundle.tar.gz".into(), hot_bytes);
    routes.insert("/Didactum.app.tar.gz".into(), native_bytes);
    let server = MockHttpServer::spawn(routes).await;
    let url = format!("{}/latest.json", server.origin);

    // Case A: currentNativeVersion (0.2.0) < minNativeVersion (0.3.0) -> MUST fall back to native staging!
    let manager_a = Arc::new(HotBundleManager::new(&data_dir.join("a")));
    let updater_a = Updater::with_hot_manager(stub_tools(tmp.path()), Arc::clone(&manager_a));
    let outcome_a = updater_a
        .check_and_stage_two_tier(Some(&url), true, &exe, "0.2.0")
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(outcome_a, StagedOutcome::Native(_)));
    assert_eq!(updater_a.status().mode, Some("native"));
    assert_eq!(updater_a.status().live_ready, Some(false));
    assert_eq!(server.hits_for("/Didactum.app.tar.gz"), 1);
    assert_eq!(server.hits_for("/hot-bundle.tar.gz"), 0);

    // Case B: currentNativeVersion (0.3.0) >= minNativeVersion (0.3.0) -> MUST choose live hot bundle!
    let manager_b = Arc::new(HotBundleManager::new(&data_dir.join("b")));
    let updater_b = Updater::with_hot_manager(stub_tools(tmp.path()), Arc::clone(&manager_b));
    let outcome_b = updater_b
        .check_and_stage_two_tier(Some(&url), true, &exe, "0.3.0")
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(outcome_b, StagedOutcome::Live(_)));
    assert_eq!(updater_b.status().mode, Some("live"));
    assert_eq!(updater_b.status().live_ready, Some(true));
    assert_eq!(server.hits_for("/hot-bundle.tar.gz"), 1);
    assert_eq!(
        server.hits_for("/Didactum.app.tar.gz"),
        1,
        "live path must not add any native archive download"
    );

    server.stop().await;
}

#[tokio::test]
async fn automatic_rollback_triggers_when_hot_bundle_fails_to_confirm_boot_ok() {
    let tmp = TempDir::new("rollback");
    let data_dir = tmp.path().join("data");
    let state = init_test_state(&data_dir).await;

    let (bundle_bytes, bundle_sha) = build_hot_bundle_tar_gz(
        tmp.path(),
        "99.3.0",
        "0.2.0",
        b"/* BAD-HOT-RUNTIME */",
        b"/* BAD-HOT-KIT-JS */",
        b"/* BAD-HOT-KIT-CSS */",
        b"throw new Error('broken boot');",
        b"",
    );
    let dist = tmp.path().join("dist");
    std::fs::create_dir_all(&dist).unwrap();
    std::fs::write(dist.join("hot-bundle.tar.gz"), &bundle_bytes).unwrap();
    std::fs::write(
        dist.join("latest.json"),
        serde_json::to_vec(&json!({
            "version": "99.3.0",
            "sha256": "b".repeat(64),
            "url": "Didactum.app.tar.gz",
            "hotUrl": "hot-bundle.tar.gz",
            "hotSha256": bundle_sha,
            "hotSize": bundle_bytes.len(),
            "minNativeVersion": "0.2.0"
        }))
        .unwrap(),
    )
    .unwrap();

    dispatch_command(
        &state,
        "app_update_set_source",
        json!({ "source": dist.display().to_string() }),
    )
    .await
    .unwrap();
    dispatch_command(&state, "app_update_stage", json!({}))
        .await
        .unwrap();
    dispatch_command(&state, "app_update_apply", json!({}))
        .await
        .unwrap();
    assert!(state.runtime_override().is_some());

    // Boot attempt #1: manifest.json is served (pending_boot.attempts becomes 1),
    // but the broken bundle NEVER calls `app_hot_boot_ok`.
    let first = state.serve_hot_protocol("/manifest.json");
    assert_eq!(first.status, 200);
    assert!(first.rolled_back_version.is_none());

    // Boot attempt #2 (e.g. duplicate manifest fetch or single slow wake):
    // MUST NOT false-positive rollback! (pending_boot.attempts becomes 2).
    let second = state.serve_hot_protocol("/manifest.json");
    assert_eq!(
        second.status, 200,
        "a single duplicate manifest fetch must NOT trigger false-positive rollback"
    );
    assert!(second.rolled_back_version.is_none());
    assert!(state.hot_updates.active_pointer().is_some());

    // Boot attempt #3 (attempts == 2 >= MAX_UNCONFIRMED_BOOT_ATTEMPTS without boot_ok):
    // AUTOMATIC ROLLBACK!
    let third = state.serve_hot_protocol("/manifest.json");
    assert_eq!(third.status, 404);
    assert_eq!(third.rolled_back_version.as_deref(), Some("99.3.0"));
    assert!(
        state.hot_updates.active_pointer().is_none(),
        "active.json must be cleared on rollback"
    );
    assert!(
        state.runtime_override().is_none(),
        "compiled-in Study Kit runtime must be restored on rollback"
    );

    // Zero-PII `hot_update_rollback` telemetry event must be recorded in machine.db!
    let events = state.machine_db.peek_telemetry(50).unwrap();
    assert!(
        events.iter().any(|row| {
            row.event_type == "app.error"
                && row.payload_json.contains("\"hot_update_rollback\"")
        }),
        "expected hot_update_rollback telemetry event, got: {events:?}"
    );

    // ContentServer immediately falls back to compiled-in runtime version!
    let embedded_ver = content::runtime_version();
    let (st, _) = http_get(
        &state.content_origin,
        &format!("/__didactum/runtime.{embedded_ver}.js"),
    )
    .await;
    assert_eq!(st, 200);

    state.shutdown().await;
}

#[tokio::test]
async fn newer_native_binary_automatically_supersedes_and_prunes_older_hot_bundle() {
    let tmp = TempDir::new("native-wins");
    let data_dir = tmp.path().join("data");
    let manager = HotBundleManager::new(&data_dir);
    let slot = content::new_runtime_override_slot();

    let (bundle_bytes, bundle_sha) = build_hot_bundle_tar_gz(
        tmp.path(),
        "0.2.5",
        "0.2.0",
        b"/* HOT-0.2.5-RT */",
        b"/* HOT-0.2.5-KJS */",
        b"/* HOT-0.2.5-KCSS */",
        b"console.log('0.2.5');",
        b"body{}",
    );
    let dist = tmp.path().join("dist");
    std::fs::create_dir_all(&dist).unwrap();
    std::fs::write(dist.join("hot-bundle.tar.gz"), &bundle_bytes).unwrap();
    let manifest = updater::Manifest::parse(json!({
        "version": "0.2.5",
        "sha256": "c".repeat(64),
        "url": "Didactum.app.tar.gz",
        "hotUrl": "hot-bundle.tar.gz",
        "hotSha256": bundle_sha,
        "hotSize": bundle_bytes.len(),
        "minNativeVersion": "0.2.0"
    }))
    .unwrap();
    let source = updater::resolve_source(None, Some(&dist.display().to_string()), None)
        .unwrap()
        .unwrap();

    let staged = manager.stage(&source, &manifest, true).await.unwrap();
    let staged_dir = staged.bundle_dir.clone();
    manager.activate_staged(&staged, &slot).unwrap();
    manager.confirm_boot_ok().unwrap();
    assert!(staged_dir.is_dir());
    assert!(content::read_runtime_override(&slot).is_some());

    // Now simulate upgrading the native binary to 0.3.0 (strictly newer than 0.2.5)!
    let outcome = manager.startup_sync("0.3.0", &slot);
    assert_eq!(
        outcome,
        HotStartupOutcome::SupersededByNative {
            pruned_version: "0.2.5".into(),
            native_version: "0.3.0".into(),
        }
    );
    assert!(manager.active_pointer().is_none());
    assert!(content::read_runtime_override(&slot).is_none());
    assert!(
        !staged_dir.exists(),
        "superseded older hot bundle directory should be pruned automatically"
    );
    assert_eq!(manager.serve_protocol_request("/manifest.json", &slot).status, 404);
}

#[tokio::test]
async fn startup_sync_tolerates_two_unconfirmed_attempts_before_auto_rollback() {
    let tmp = TempDir::new("startup-attempts-2");
    let data_dir = tmp.path().join("data");
    let manager = HotBundleManager::new(&data_dir);
    let slot = content::new_runtime_override_slot();

    let (bundle_bytes, bundle_sha) = build_hot_bundle_tar_gz(
        tmp.path(),
        "99.4.0",
        "0.2.0",
        b"/* HOT-RT-99-4 */",
        b"/* HOT-KJS-99-4 */",
        b"/* HOT-KCSS-99-4 */",
        b"console.log('99.4.0');",
        b"body{}",
    );
    let dist = tmp.path().join("dist");
    std::fs::create_dir_all(&dist).unwrap();
    std::fs::write(dist.join("hot-bundle.tar.gz"), &bundle_bytes).unwrap();
    let manifest = updater::Manifest::parse(json!({
        "version": "99.4.0",
        "sha256": "d".repeat(64),
        "url": "Didactum.app.tar.gz",
        "hotUrl": "hot-bundle.tar.gz",
        "hotSha256": bundle_sha,
        "hotSize": bundle_bytes.len(),
        "minNativeVersion": "0.2.0"
    }))
    .unwrap();
    let source = updater::resolve_source(None, Some(&dist.display().to_string()), None)
        .unwrap()
        .unwrap();

    let staged = manager.stage(&source, &manifest, true).await.unwrap();
    manager.activate_staged(&staged, &slot).unwrap();

    // Attempt 1 (attempts 0 -> 1): survives!
    assert!(matches!(
        manager.startup_sync("0.2.0", &slot),
        HotStartupOutcome::Loaded { ref version, .. } if version == "99.4.0"
    ));
    assert!(manager.active_pointer().is_some());

    // Attempt 2 (attempts 1 -> 2): survives (mutation-proof against `attempts >= 1`)!
    assert!(matches!(
        manager.startup_sync("0.2.0", &slot),
        HotStartupOutcome::Loaded { ref version, .. } if version == "99.4.0"
    ));
    assert!(manager.active_pointer().is_some());

    // Attempt 3 (attempts == 2 >= 2): rolls back cleanly!
    assert_eq!(
        manager.startup_sync("0.2.0", &slot),
        HotStartupOutcome::RolledBack {
            version: "99.4.0".into(),
            reason: "unconfirmed_boot".into(),
        }
    );
    assert!(manager.active_pointer().is_none());
    assert!(content::read_runtime_override(&slot).is_none());
}

#[tokio::test]
async fn headless_mirrors_hot_bundle_under_slash_hot_with_containment_and_rollback() {
    let tmp = TempDir::new("headless-parity");
    let data_dir = tmp.path().join("data");
    let web_dist = tmp.path().join("web_dist");
    std::fs::create_dir_all(&web_dist).unwrap();
    std::fs::write(web_dist.join("index.html"), "<!doctype html><html></html>").unwrap();

    let cfg = AppStateConfig {
        data_dir: data_dir.clone(),
        extra_app_origins: Vec::new(),
        external_omlx_url: Some("http://127.0.0.1:1".into()),
        external_omlx_api_key: None,
        omlx_binary_override: None,
    };
    let server = HeadlessServer::spawn("127.0.0.1:0", web_dist, cfg)
        .await
        .expect("spawn headless");

    // No hot bundle active yet -> fast 404.
    let (st_before, _) = http_get(server.url(), "/__hot/manifest.json").await;
    assert_eq!(st_before, 404);

    let (bundle_bytes, bundle_sha) = build_hot_bundle_tar_gz(
        tmp.path(),
        "99.5.0",
        "0.2.0",
        b"/* HEADLESS-HOT-RT */",
        b"/* HEADLESS-HOT-KJS */",
        b"/* HEADLESS-HOT-KCSS */",
        b"console.log('HEADLESS_HOT_WEB_ENTRY');",
        b":root { --headless-hot: 1; }",
    );
    let dist = tmp.path().join("dist");
    std::fs::create_dir_all(&dist).unwrap();
    std::fs::write(dist.join("hot-bundle.tar.gz"), &bundle_bytes).unwrap();
    std::fs::write(
        dist.join("latest.json"),
        serde_json::to_vec(&json!({
            "version": "99.5.0",
            "sha256": "e".repeat(64),
            "url": "Didactum.app.tar.gz",
            "hotUrl": "hot-bundle.tar.gz",
            "hotSha256": bundle_sha,
            "hotSize": bundle_bytes.len(),
            "minNativeVersion": "0.2.0"
        }))
        .unwrap(),
    )
    .unwrap();

    dispatch_command(
        server.state(),
        "app_update_set_source",
        json!({ "source": dist.display().to_string() }),
    )
    .await
    .unwrap();
    dispatch_command(server.state(), "app_update_stage", json!({}))
        .await
        .unwrap();
    dispatch_command(server.state(), "app_update_apply", json!({}))
        .await
        .unwrap();

    // First and second manifest fetches BOTH return 200 (threshold >= 2).
    let (st1, body1) = http_get(server.url(), "/__hot/manifest.json").await;
    assert_eq!(st1, 200);
    let parsed: serde_json::Value = serde_json::from_str(&body1).unwrap();
    assert_eq!(parsed["entryJs"], "assets/index-hot.js");

    let (st2, _) = http_get(server.url(), "/__hot/manifest.json").await;
    assert_eq!(st2, 200);

    let (st_js, body_js) = http_get(server.url(), "/__hot/web/assets/index-hot.js").await;
    assert_eq!(st_js, 200);
    assert!(body_js.contains("HEADLESS_HOT_WEB_ENTRY"));

    // Traversal attempts MUST be rejected identically to didactum-hot://.
    let (st_trav1, _) = http_get(server.url(), "/__hot/web/../../active.json").await;
    assert_eq!(st_trav1, 400);
    let (st_trav2, _) = http_get(server.url(), "/__hot/web/%2e%2e/manifest.json").await;
    assert_eq!(st_trav2, 400);

    // Explicit boot failure rolls back cleanly and `/__hot/manifest.json` returns 404 again.
    let rolled = dispatch_command(
        server.state(),
        "app_hot_boot_failed",
        json!({ "reason": "headless_test_rollback" }),
    )
    .await
    .unwrap();
    assert_eq!(rolled["rolledBack"], true);

    let (st_after, _) = http_get(server.url(), "/__hot/manifest.json").await;
    assert_eq!(st_after, 404);

    server.shutdown().await;
}

#[tokio::test]
async fn hot_bundle_extracts_verifies_and_rolls_back_skills_and_cast_web_html() {
    let tmp = TempDir::new("skills-and-cast");
    let data_dir = tmp.path().join("data");
    let state = init_test_state(&data_dir).await;

    assert!(state.hot_updates.active_skills_dir().is_none());
    assert!(state.hot_updates.active_cast_web_html().is_none());
    let compiled_cast_html = state.cast.cast_web_html();
    assert!(!compiled_cast_html.contains("HOT_CAST_SENDER_V99"));

    // Build a hot bundle that includes skills/*.md and cast/cast_web.html.
    let stage = tmp.path().join("skills-cast-src");
    std::fs::create_dir_all(stage.join("web/assets")).unwrap();
    std::fs::create_dir_all(stage.join("runtime")).unwrap();
    std::fs::create_dir_all(stage.join("skills")).unwrap();
    std::fs::create_dir_all(stage.join("cast")).unwrap();

    let entry_js = b"console.log('hot-skills-cast');";
    let entry_css = b":root{}";
    let rt_js = b"/* RT */";
    let kit_js = b"/* KJS */";
    let kit_css = b"/* KCSS */";
    let skill_md = b"# Lab Coach Skill\nGuide learners through experiments.\n";
    let cast_html = b"<!doctype html><html><body>HOT_CAST_SENDER_V99</body></html>";

    std::fs::write(stage.join("web/assets/index-hot.js"), entry_js).unwrap();
    std::fs::write(stage.join("web/assets/index-hot.css"), entry_css).unwrap();
    std::fs::write(stage.join("runtime/runtime.js"), rt_js).unwrap();
    std::fs::write(stage.join("runtime/kit.js"), kit_js).unwrap();
    std::fs::write(stage.join("runtime/kit.css"), kit_css).unwrap();
    std::fs::write(stage.join("skills/lab-coach.md"), skill_md).unwrap();
    std::fs::write(stage.join("cast/cast_web.html"), cast_html).unwrap();

    let files = json!({
        "web/assets/index-hot.js": sha256_hex(entry_js),
        "web/assets/index-hot.css": sha256_hex(entry_css),
        "runtime/runtime.js": sha256_hex(rt_js),
        "runtime/kit.js": sha256_hex(kit_js),
        "runtime/kit.css": sha256_hex(kit_css),
        "skills/lab-coach.md": sha256_hex(skill_md),
        "cast/cast_web.html": sha256_hex(cast_html),
    });
    let manifest_json = json!({
        "version": "99.6.0",
        "buildSha": "feedface1234",
        "minNativeVersion": "0.2.0",
        "entryJs": "assets/index-hot.js",
        "entryCss": "assets/index-hot.css",
        "skills": ["skills/lab-coach.md"],
        "castWebHtml": "cast/cast_web.html",
        "files": files,
    });
    std::fs::write(
        stage.join("manifest.json"),
        serde_json::to_vec_pretty(&manifest_json).unwrap(),
    )
    .unwrap();

    let dist = tmp.path().join("dist");
    std::fs::create_dir_all(&dist).unwrap();
    let archive_path = dist.join("hot-bundle.tar.gz");
    let status = std::process::Command::new("/usr/bin/tar")
        .env("COPYFILE_DISABLE", "1")
        .args(["-czf"])
        .arg(&archive_path)
        .arg("-C")
        .arg(&stage)
        .args(["manifest.json", "web", "runtime", "skills", "cast"])
        .status()
        .unwrap();
    assert!(status.success());

    let bundle_bytes = std::fs::read(&archive_path).unwrap();
    let bundle_sha = sha256_hex(&bundle_bytes);
    std::fs::write(
        dist.join("latest.json"),
        serde_json::to_vec(&json!({
            "version": "99.6.0",
            "sha256": "f".repeat(64),
            "url": "Didactum.app.tar.gz",
            "hotUrl": "hot-bundle.tar.gz",
            "hotSha256": bundle_sha,
            "hotSize": bundle_bytes.len(),
            "minNativeVersion": "0.2.0"
        }))
        .unwrap(),
    )
    .unwrap();

    dispatch_command(
        &state,
        "app_update_set_source",
        json!({ "source": dist.display().to_string() }),
    )
    .await
    .unwrap();
    dispatch_command(&state, "app_update_stage", json!({}))
        .await
        .unwrap();
    dispatch_command(&state, "app_update_apply", json!({}))
        .await
        .unwrap();

    // Verify skills directory & Cast web sender HTML are immediately live!
    let skills_dir = state
        .hot_updates
        .active_skills_dir()
        .expect("expected active skills dir");
    let loaded_skill = std::fs::read_to_string(skills_dir.join("lab-coach.md")).unwrap();
    assert!(loaded_skill.contains("Lab Coach Skill"));

    let hot_cast_html = state
        .hot_updates
        .active_cast_web_html()
        .expect("expected active cast_web.html");
    assert!(hot_cast_html.contains("HOT_CAST_SENDER_V99"));
    assert!(
        state.cast.cast_web_html().contains("HOT_CAST_SENDER_V99"),
        "CastReceiver must immediately serve hot-swapped cast_web.html"
    );

    // Tampered cast/cast_web.html hash inside a new bundle MUST be rejected during staging.
    let bad_dist = tmp.path().join("bad-dist");
    std::fs::create_dir_all(&bad_dist).unwrap();
    std::fs::write(stage.join("cast/cast_web.html"), b"<html>TAMPERED</html>").unwrap();
    let bad_archive = bad_dist.join("hot-bundle.tar.gz");
    let bad_status = std::process::Command::new("/usr/bin/tar")
        .env("COPYFILE_DISABLE", "1")
        .args(["-czf"])
        .arg(&bad_archive)
        .arg("-C")
        .arg(&stage)
        .args(["manifest.json", "web", "runtime", "skills", "cast"])
        .status()
        .unwrap();
    assert!(bad_status.success());
    let bad_bytes = std::fs::read(&bad_archive).unwrap();
    let bad_sha = sha256_hex(&bad_bytes);
    let bad_manifest = updater::Manifest::parse(json!({
        "version": "99.6.0",
        "sha256": "f".repeat(64),
        "url": "Didactum.app.tar.gz",
        "hotUrl": "hot-bundle.tar.gz",
        "hotSha256": bad_sha,
        "hotSize": bad_bytes.len(),
        "minNativeVersion": "0.2.0"
    }))
    .unwrap();
    let bad_source = updater::resolve_source(None, Some(&bad_dist.display().to_string()), None)
        .unwrap()
        .unwrap();
    let err = state
        .hot_updates
        .stage(&bad_source, &bad_manifest, true)
        .await
        .unwrap_err();
    assert!(
        err.message.contains("cast/cast_web.html") && err.message.contains("SHA-256"),
        "expected SHA-256 rejection for tampered cast_web.html, got: {}",
        err.message
    );

    // Rollback MUST cleanly restore compiled-in cast_web.html and clear skills override.
    dispatch_command(
        &state,
        "app_hot_boot_failed",
        json!({ "reason": "rollback_skills_and_cast" }),
    )
    .await
    .unwrap();
    assert!(state.hot_updates.active_skills_dir().is_none());
    assert!(state.hot_updates.active_cast_web_html().is_none());
    assert_eq!(state.cast.cast_web_html(), compiled_cast_html);

    state.shutdown().await;
}
