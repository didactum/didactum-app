use std::collections::HashMap;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use didactum_desktop_lib::commands::dispatch_command;
use didactum_desktop_lib::headless::HeadlessServer;
use didactum_desktop_lib::hot_update::{HotBundleManager, HotStartupOutcome};
use didactum_desktop_lib::state::{AppEvent, AppState, AppStateConfig};
use didactum_desktop_lib::updater::{self, Channel, StagedOutcome, Tools, Trust, Updater};
use protocol::ErrorCode;
use ring::signature::{Ed25519KeyPair, KeyPair};
use serde_json::{json, Value};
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

/// A throwaway signing key: the seed is part of the test, never a release key.
const TEST_SEED: [u8; 32] = [7; 32];
const TEST_KEY_ID: &str = "test-release";
const TEAM: &str = "ABCDE12345";

fn base64(bytes: &[u8]) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

fn test_trust() -> Trust {
    let key = Ed25519KeyPair::from_seed_unchecked(&TEST_SEED).unwrap();
    Trust {
        keys: vec![(TEST_KEY_ID.into(), key.public_key().as_ref().to_vec())],
        allow_unsigned_local: false,
        team_id: Some(TEAM.into()),
    }
}

fn sign_with(seed: [u8; 32], mut manifest: Value, channel: &str, seq: u64) -> Value {
    manifest["schemaVersion"] = json!(2);
    manifest["channel"] = json!(channel);
    manifest["seq"] = json!(seq);
    manifest["keyId"] = json!(TEST_KEY_ID);
    let key = Ed25519KeyPair::from_seed_unchecked(&seed).unwrap();
    let sig = key.sign(&updater::canonical_manifest(&manifest).unwrap());
    manifest["sig"] = json!(base64(sig.as_ref()));
    manifest
}

fn release(manifest: Value, channel: &str, seq: u64) -> Vec<u8> {
    sign_with(TEST_SEED, manifest, channel, seq).to_string().into_bytes()
}

/// A signed Stable release.
fn signed(manifest: Value) -> Vec<u8> {
    release(manifest, "stable", 1)
}

/// The release manifest and bytes of a live-only release of `version`.
fn hot_release(tmp: &Path, version: &str) -> (Value, Vec<u8>) {
    let (bytes, sha) = build_hot_bundle_tar_gz(
        tmp,
        version,
        updater::current_version(),
        format!("/* RT {version} */").as_bytes(),
        b"kjs",
        b"kcss",
        b"js",
        b"css",
    );
    let manifest = json!({
        "version": version,
        "sha256": "a".repeat(64),
        "url": "Didactum.app.tar.gz",
        "hotUrl": format!("hot-{version}.tar.gz"),
        "hotSha256": sha,
        "hotSize": bytes.len(),
        "minNativeVersion": updater::current_version()
    });
    (manifest, bytes)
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
    // One lazy sibling; the others are left out, as an older bundle leaves them all.
    let solve_js = b"/* HOT-SOLVE */";
    std::fs::write(stage.join("runtime/solve.js"), solve_js).unwrap();

    let mut files = serde_json::Map::new();
    files.insert(format!("web/{entry_js}"), json!(sha256_hex(entry_js_body)));
    files.insert(format!("web/{entry_css}"), json!(sha256_hex(entry_css_body)));
    files.insert("runtime/runtime.js".into(), json!(sha256_hex(runtime_js)));
    files.insert("runtime/kit.js".into(), json!(sha256_hex(kit_js)));
    files.insert("runtime/kit.css".into(), json!(sha256_hex(kit_css)));
    files.insert("runtime/solve.js".into(), json!(sha256_hex(solve_js)));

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
        external_server_url: Some("http://127.0.0.1:1".into()),
        external_server_api_key: None,
        local_engine_binary_override: None,
    };
    let state = Arc::new(AppState::init(cfg).await.expect("init AppState"));
    state.updater.set_trust(test_trust());
    state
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
        updater::current_version(),
        hot_runtime,
        hot_kit_js,
        hot_kit_css,
        hot_entry_js,
        hot_entry_css,
    );
    let latest_json = signed(json!({
        "version": "99.0.1",
        "buildSha": "deadbeef1234",
        "sha256": "a".repeat(64),
        "size": 10_000_000,
        "url": "Didactum.app.tar.gz",
        "hotUrl": "hot-bundle.tar.gz",
        "hotSha256": bundle_sha,
        "hotSize": bundle_bytes.len(),
        "minNativeVersion": updater::current_version(),
        "notes": "Instant zero-restart UI & Study Kit refresh"
    }));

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

    // Under a locked Kiosk the staged bundle waits: nothing changes until the educator unlocks.
    dispatch_command(&state, "kiosk_set_password", json!({ "newPassword": "chalk-board" }))
        .await
        .unwrap();
    dispatch_command(&state, "kiosk_enable", json!({ "password": "chalk-board" }))
        .await
        .unwrap();
    assert!(state.kiosk.is_active());

    let mut events = state.event_tx.subscribe();
    let refused = dispatch_command(&state, "app_update_apply", json!({}))
        .await
        .unwrap_err();
    assert_eq!(refused.code, ErrorCode::Forbidden);
    let silent = didactum_desktop_lib::commands::apply_live_hot_update(&state, updater::Trigger::Idle);
    assert_eq!(silent.unwrap_err().code, ErrorCode::Forbidden);
    assert!(state.hot_updates.active_pointer().is_none());

    dispatch_command(&state, "kiosk_disable", json!({ "password": "chalk-board" }))
        .await
        .unwrap();
    assert_eq!(state.hot_updates.active_version().as_deref(), Some("99.0.1"));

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
    let runtime_ver = state.runtime_override().expect("hot runtime").version.clone();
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

    // A sibling the bundle carries is served from it, and one it lacks from the app.
    let sibling = |name: &str| format!("/__didactum/{name}.{runtime_ver}.js");
    let (_, solve) = http_get(&state.content_origin, &sibling("solve")).await;
    assert!(solve.contains("HOT-SOLVE"), "{solve}");
    let (st_labs, labs) = http_get(&state.content_origin, &sibling("labs")).await;
    assert_eq!(st_labs, 200);
    assert_eq!(labs.as_bytes(), content::active_sibling(None, "labs.js"));
    // An export takes the same copies.
    let lesson = state
        .persist_new_lesson(
            &state.db(),
            &state.blobs(),
            db::CreateExplainerInput {
                title: "Solve".to_string(),
                slug: None,
                kind: protocol::ExplainerKind::Lesson,
                difficulty: protocol::Difficulty::Intermediate,
                summary: String::new(),
                subject: None,
                topic: None,
                tags: vec![],
                pinned: false,
                html_body: "<!doctype html><didactum-solve></didactum-solve>".to_string(),
                version_note: None,
                state: None,
                store: None,
            },
            "test HTML",
        )
        .expect("create lesson");
    let exported = dispatch_command(
        &state,
        "export_explainer_html",
        json!({ "explainerId": lesson.summary.id }),
    )
    .await
    .unwrap();
    assert!(exported["html"].as_str().unwrap().contains("HOT-SOLVE"));

    // Verify didactum-hot:// protocol serves manifest.json and /web/* strictly with traversal blocked!
    let manifest_resp = state.serve_hot_protocol("/manifest.json");
    assert_eq!(manifest_resp.status, 200);
    assert!(manifest_resp.content_type.contains("application/json"));
    let parsed: serde_json::Value = serde_json::from_slice(&manifest_resp.body).unwrap();
    assert_eq!(parsed["entryJs"], "assets/index-hot.js");
    assert_eq!(parsed["entryCss"], "assets/index-hot.css");

    let js_resp = state.serve_hot_protocol("/web/assets/index-hot.js");
    assert_eq!(js_resp.status, 200);
    assert!(js_resp.content_type.contains("text/javascript"));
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
    updater.set_trust(test_trust());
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
        signed(json!({
            "version": "99.1.0",
            "sha256": "a".repeat(64),
            "url": "Didactum.app.tar.gz",
            "hotUrl": "hot-bundle.tar.gz",
            "hotSha256": bad_sha,
            "hotSize": good_bytes.len(),
            "minNativeVersion": "0.2.0"
        })),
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
        signed(json!({
            "version": "99.1.1",
            "sha256": "a".repeat(64),
            "url": "Didactum.app.tar.gz",
            "hotUrl": "hot-bundle.tar.gz",
            "hotSha256": trav_sha,
            "hotSize": trav_bytes.len(),
            "minNativeVersion": "0.2.0"
        })),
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
        signed(json!({
            "version": "99.1.2",
            "sha256": "a".repeat(64),
            "url": "Didactum.app.tar.gz",
            "hotUrl": "hot-bundle.tar.gz",
            "hotSha256": sym_sha,
            "hotSize": sym_bytes.len(),
            "minNativeVersion": "0.2.0"
        })),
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
        signed(json!({
            "version": "99.2.0",
            "sha256": native_sha,
            "size": native_bytes.len(),
            "url": "Didactum.app.tar.gz",
            "hotUrl": "hot-bundle.tar.gz",
            "hotSha256": hot_sha,
            "hotSize": hot_bytes.len(),
            "minNativeVersion": "0.3.0",
            "notes": "Requires 0.3.0 native ABI"
        })),
    );
    routes.insert("/hot-bundle.tar.gz".into(), hot_bytes);
    routes.insert("/Didactum.app.tar.gz".into(), native_bytes);
    let server = MockHttpServer::spawn(routes).await;
    let url = format!("{}/latest.json", server.origin);

    // Case A: currentNativeVersion (0.2.0) < minNativeVersion (0.3.0) -> MUST fall back to native staging!
    let manager_a = Arc::new(HotBundleManager::new(&data_dir.join("a")));
    let updater_a = Updater::with_hot_manager(stub_tools(tmp.path()), Arc::clone(&manager_a));
    updater_a.set_trust(test_trust());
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
    updater_b.set_trust(test_trust());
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
        updater::current_version(),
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
        signed(json!({
            "version": "99.3.0",
            "sha256": "b".repeat(64),
            "url": "Didactum.app.tar.gz",
            "hotUrl": "hot-bundle.tar.gz",
            "hotSha256": bundle_sha,
            "hotSize": bundle_bytes.len(),
            "minNativeVersion": updater::current_version()
        })),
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

    // The same bundle is not fetched again; only a new release is.
    let again = dispatch_command(&state, "app_update_stage", json!({}))
        .await
        .unwrap();
    assert_ne!(again["state"], "ready", "{again}");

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

/// A newer binary leaves another channel's bundle alone, unless its web UI would call commands
/// from the other side of `updater::IPC_FLOOR`.
#[tokio::test]
async fn startup_keeps_another_channels_bundle_only_on_its_side_of_the_ipc_floor() {
    let tmp = TempDir::new("ipc-floor");
    let version = "1.6.0-nightly.5";
    for (min_native, native, loads) in [
        ("1.6.0", "1.6.0", true),
        ("1.6.0", "1.6.1-nightly.1", false),
        ("1.6.0", "1.6.1", false),
        ("1.6.0", "100.0.0", false),
        ("1.6.1-nightly.1", "1.6.1", true),
        ("1.6.1", "100.0.0", true),
        ("1.6.1", "1.6.0", false),
    ] {
        let case = format!("min {min_native} on {native}");
        let dir = tmp.path().join(format!("{min_native}-on-{native}"));
        std::fs::create_dir_all(&dir).unwrap();
        let (bytes, sha) =
            build_hot_bundle_tar_gz(&dir, version, min_native, b"rt", b"kjs", b"kcss", b"js", b"css");
        std::fs::write(dir.join("hot-bundle.tar.gz"), &bytes).unwrap();
        let manifest = updater::Manifest::parse(json!({
            "version": version, "sha256": "a".repeat(64), "url": "Didactum.app.tar.gz",
            "hotUrl": "hot-bundle.tar.gz", "hotSha256": sha, "hotSize": bytes.len(),
            "minNativeVersion": min_native, "channel": "nightly", "seq": 5,
        }))
        .unwrap();
        let source = updater::resolve_source(None, Some(&dir.display().to_string()), None)
            .unwrap()
            .unwrap();
        let manager = HotBundleManager::new(&dir.join("data"));
        let slot = content::new_runtime_override_slot();
        let staged = manager.stage(&source, &manifest, true).await.unwrap();
        manager.activate_staged(&staged, &slot).unwrap();
        manager.confirm_boot_ok().unwrap();
        assert!(manager.active_pointer().unwrap().is_from_another_channel(), "{case}");

        let outcome = manager.startup_sync(native, &slot);

        if loads {
            assert!(matches!(outcome, HotStartupOutcome::Loaded { .. }), "{case}: {outcome:?}");
        } else {
            let rolled_back = HotStartupOutcome::RolledBack {
                version: version.into(),
                reason: "incompatible_min_native_version".into(),
            };
            assert_eq!(outcome, rolled_back, "{case}");
            assert_eq!(manager.serve_request("/manifest.json", &slot).status, 404, "{case}");
        }
        assert_eq!(manager.active_pointer().is_some(), loads, "{case}");
        assert_eq!(content::read_runtime_override(&slot).is_some(), loads, "{case}");
    }
}

#[test]
fn startup_keeps_the_active_and_one_previous_staged_bundle() {
    let tmp = TempDir::new("prune");
    let manager = HotBundleManager::new(tmp.path());
    let staged = manager.staged_root();
    // Oldest first; the active bundle is deliberately the oldest.
    for (age, name) in [(400, "1.0.0-active"), (300, "0.8.0-old"), (200, "0.9.0-previous"), (100, ".tmp-abandoned")] {
        let dir = staged.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::File::open(&dir)
            .unwrap()
            .set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(age))
            .unwrap();
    }
    let pointer = json!({
        "version": "1.0.0", "buildSha": "abc", "minNativeVersion": "0.1.0",
        "bundleDir": "1.0.0-active", "entryJs": "a.js", "entryCss": "a.css",
        "notes": "", "activatedAt": 0
    });
    std::fs::write(manager.active_pointer_path(), pointer.to_string()).unwrap();
    assert!(manager.active_pointer().is_some());

    manager.startup_sync("1.0.0", &content::RuntimeAssetsSlot::default());

    let mut left: Vec<String> = std::fs::read_dir(&staged)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    left.sort();
    assert_eq!(left, ["0.9.0-previous", "1.0.0-active"]);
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
        external_server_url: Some("http://127.0.0.1:1".into()),
        external_server_api_key: None,
        local_engine_binary_override: None,
    };
    let server = HeadlessServer::spawn("127.0.0.1:0", web_dist, cfg)
        .await
        .expect("spawn headless");
    server.state().updater.set_trust(test_trust());

    // No hot bundle active yet -> fast 404.
    let (st_before, _) = http_get(server.url(), "/__hot/manifest.json").await;
    assert_eq!(st_before, 404);

    let (bundle_bytes, bundle_sha) = build_hot_bundle_tar_gz(
        tmp.path(),
        "99.5.0",
        updater::current_version(),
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
        signed(json!({
            "version": "99.5.0",
            "sha256": "e".repeat(64),
            "url": "Didactum.app.tar.gz",
            "hotUrl": "hot-bundle.tar.gz",
            "hotSha256": bundle_sha,
            "hotSize": bundle_bytes.len(),
            "minNativeVersion": updater::current_version()
        })),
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
        "minNativeVersion": updater::current_version(),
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
        signed(json!({
            "version": "99.6.0",
            "sha256": "f".repeat(64),
            "url": "Didactum.app.tar.gz",
            "hotUrl": "hot-bundle.tar.gz",
            "hotSha256": bundle_sha,
            "hotSize": bundle_bytes.len(),
            "minNativeVersion": updater::current_version()
        })),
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
        "minNativeVersion": updater::current_version()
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

#[tokio::test]
async fn unsigned_tampered_foreign_key_cross_channel_and_replayed_manifests_are_refused() {
    let tmp = TempDir::new("manifest-trust");
    let state = init_test_state(&tmp.path().join("data")).await;
    let dist = tmp.path().join("dist");
    std::fs::create_dir_all(&dist).unwrap();
    dispatch_command(&state, "app_update_set_source", json!({ "source": dist.display().to_string() }))
        .await
        .unwrap();
    let publish = |version: &str, edit: &dyn Fn(Value) -> Value| {
        let (manifest, bytes) = hot_release(tmp.path(), version);
        std::fs::write(dist.join(format!("hot-{version}.tar.gz")), bytes).unwrap();
        std::fs::write(dist.join("latest.json"), edit(manifest).to_string()).unwrap();
    };
    let stage = || dispatch_command(&state, "app_update_stage", json!({}));

    type Forge = fn(Value) -> Value;
    let forgeries: [(&str, Forge, &str); 5] = [
        ("unsigned", |m| m, "not signed"),
        (
            "edited after signing",
            |m| {
                let mut signed = sign_with(TEST_SEED, m, "stable", 7);
                signed["notes"] = json!("injected");
                signed
            },
            "does not verify",
        ),
        ("another key", |m| sign_with([9; 32], m, "stable", 7), "does not verify"),
        (
            "unknown key id",
            |m| {
                let mut signed = sign_with(TEST_SEED, m, "stable", 7);
                signed["keyId"] = json!("somebody-else");
                signed
            },
            "does not trust",
        ),
        ("another channel", |m| sign_with(TEST_SEED, m, "nightly", 7), "nightly channel"),
    ];
    for (what, forge, why) in forgeries {
        publish("99.0.1", &forge);
        let error = stage().await.expect_err(what);
        assert!(error.message.contains(why), "{what}: {}", error.message);
        assert!(state.updater.ready_live().is_none(), "{what}");
    }

    publish("99.0.1", &|m| sign_with(TEST_SEED, m, "stable", 7));
    assert_eq!(stage().await.unwrap()["state"], "ready");
    dispatch_command(&state, "app_update_apply", json!({})).await.unwrap();

    publish("99.0.2", &|m| sign_with(TEST_SEED, m, "stable", 6));
    let replay = stage().await.unwrap_err();
    assert!(replay.message.contains("older"), "{}", replay.message);
    for version in ["99.0.1", "99.0.0"] {
        publish(version, &|m| sign_with(TEST_SEED, m, "stable", 7));
        assert_eq!(stage().await.unwrap()["state"], "up_to_date", "{version}: an installed seq brings only a newer version");
    }
    publish("99.0.2", &|m| sign_with(TEST_SEED, m, "stable", 8));
    assert_eq!(stage().await.unwrap()["state"], "ready");

    // The unsigned override covers a typed folder or LAN server, never HTTPS or the built-in feed.
    let lax = Trust { allow_unsigned_local: true, ..test_trust() };
    let (unsigned, _) = hot_release(tmp.path(), "99.0.3");
    let source = |setting, repo| updater::resolve_source(None, setting, repo).unwrap().unwrap();
    let local = source(Some("http://lan-host:8765/latest.json"), None);
    assert!(updater::verify_manifest(unsigned.clone(), &local, &lax, Channel::Stable).is_ok());
    for remote in [source(Some("https://example.org/latest.json"), None), source(None, Some("o/r"))] {
        assert!(updater::verify_manifest(unsigned.clone(), &remote, &lax, Channel::Stable).is_err());
    }

    state.shutdown().await;
}

#[tokio::test]
async fn channels_hot_swap_both_ways_and_return_to_the_native_build_without_network() {
    let tmp = TempDir::new("channels");
    let state = init_test_state(&tmp.path().join("data")).await;
    let native = updater::current_version();

    let mut routes = HashMap::new();
    let (stable, _) = hot_release(tmp.path(), native);
    routes.insert("/stable.json".into(), release(stable, "stable", 10));
    for (channel, version, seq) in [("nightly", "99.0.0-nightly.5", 20), ("beta", "98.0.0-beta.1", 30)] {
        let (manifest, bytes) = hot_release(tmp.path(), version);
        routes.insert(format!("/{channel}.json"), release(manifest, channel, seq));
        routes.insert(format!("/hot-{version}.tar.gz"), bytes);
    }
    let server = MockHttpServer::spawn(routes).await;
    let source = format!("{}/latest.json", server.origin);
    dispatch_command(&state, "app_update_set_source", json!({ "source": source })).await.unwrap();

    let run = |cmd: &'static str, args: Value| {
        let state = Arc::clone(&state);
        async move { dispatch_command(&state, cmd, args).await.unwrap() }
    };
    let follow = |channel: &'static str| run("app_update_set_channel", json!({ "channel": channel }));
    let total_hits = || server.hits.lock().unwrap().values().sum::<usize>();

    follow("nightly").await;
    assert_eq!(run("app_update_stage", json!({})).await["state"], "ready");
    let applied = run("app_update_apply", json!({})).await;
    assert_eq!((&applied["liveApplied"], &applied["relaunching"]), (&json!(true), &json!(false)));

    let hits = total_hits();
    let status = follow("stable").await;
    assert_eq!(total_hits(), hits, "returning to the native build downloads nothing");
    assert_eq!((&status["channel"], &status["currentVersion"]), (&json!("stable"), &json!(native)));
    assert!(state.hot_updates.active_pointer().is_none() && state.runtime_override().is_none());
    assert_eq!(run("app_update_stage", json!({})).await["state"], "up_to_date");

    // Picking Nightly again installs the same release: the highwater allows an equal seq.
    follow("nightly").await;
    assert_eq!(run("app_update_stage", json!({})).await["state"], "ready");
    run("app_update_apply", json!({})).await;

    // An explicit switch may go to an older version.
    follow("beta").await;
    assert_eq!(run("app_update_stage", json!({})).await["latestVersion"], "98.0.0-beta.1");
    run("app_update_apply", json!({})).await;
    assert_eq!(run("app_update_status", json!({})).await["currentVersion"], "98.0.0-beta.1");

    // ... but never below what that channel has already shown.
    state
        .machine_db
        .set_setting(updater::SEQ_HIGHWATER_KEY, &json!({ "nightly": { "seen": 21, "applied": 21 } }))
        .unwrap();
    follow("nightly").await;
    let replay = dispatch_command(&state, "app_update_stage", json!({})).await.unwrap_err();
    assert!(replay.message.contains("older"), "{}", replay.message);

    server.stop().await;
    state.shutdown().await;
}

#[tokio::test]
async fn a_locked_kiosk_refuses_every_update_mutation() {
    let tmp = TempDir::new("kiosk-lock");
    let state = init_test_state(&tmp.path().join("data")).await;
    dispatch_command(&state, "kiosk_set_password", json!({ "newPassword": "chalk-board" })).await.unwrap();
    dispatch_command(&state, "kiosk_enable", json!({ "password": "chalk-board" })).await.unwrap();
    let before = state.get_settings().unwrap();

    for (cmd, args) in [
        ("update_settings", json!({ "offlineMode": false })),
        ("update_settings", json!({ "kioskAllowAirdrop": false })),
        ("update_settings", json!({ "updateUrl": "/tmp/evil" })),
        ("local_engine_set_offline_mode", json!({ "offline": false })),
        ("app_update_set_source", json!({ "source": "/tmp/evil" })),
        ("app_update_set_channel", json!({ "channel": "nightly" })),
        ("app_update_apply", json!({})),
    ] {
        let error = dispatch_command(&state, cmd, args.clone()).await.expect_err(cmd);
        assert_eq!(error.code, ErrorCode::Forbidden, "{cmd} {args}");
    }
    assert_eq!(state.get_settings().unwrap(), before);
    assert_eq!(state.updater.status().channel, Channel::Stable);
    state.shutdown().await;
}

/// A bundle with a real Mach-O executable, ad-hoc signed by the real `codesign`.
fn ad_hoc_app(dir: &Path, version: &str) -> PathBuf {
    let app = dir.join("Didactum.app");
    std::fs::create_dir_all(app.join("Contents/MacOS")).unwrap();
    std::fs::write(
        app.join("Contents/Info.plist"),
        format!(
            "<?xml version=\"1.0\"?><plist version=\"1.0\"><dict>\n\
             <key>CFBundleIdentifier</key>\n<string>org.didactum.test</string>\n\
             <key>CFBundleExecutable</key>\n<string>didactum-desktop</string>\n\
             <key>CFBundleShortVersionString</key>\n<string>{version}</string>\n</dict></plist>"
        ),
    )
    .unwrap();
    std::fs::copy("/usr/bin/true", app.join("Contents/MacOS/didactum-desktop")).unwrap();
    let signed = std::process::Command::new("/usr/bin/codesign")
        .args(["--force", "--sign", "-"])
        .arg(&app)
        .status()
        .unwrap();
    assert!(signed.success());
    app
}

#[tokio::test]
async fn a_native_build_signed_by_anyone_but_the_release_team_is_refused() {
    let tmp = TempDir::new("codesign");
    let dist = tmp.path().join("dist");
    std::fs::create_dir_all(&dist).unwrap();
    let built = ad_hoc_app(&tmp.path().join("build"), "99.0.0");
    let archive = dist.join("Didactum.app.tar.gz");
    let packed = std::process::Command::new("/usr/bin/tar")
        .env("COPYFILE_DISABLE", "1")
        .arg("-czf")
        .arg(&archive)
        .arg("-C")
        .arg(built.parent().unwrap())
        .arg("Didactum.app")
        .status()
        .unwrap();
    assert!(packed.success());
    std::fs::write(dist.join("Didactum-Installer.dmg"), b"disk image").unwrap();
    let bytes = std::fs::read(&archive).unwrap();
    std::fs::write(
        dist.join("latest.json"),
        signed(json!({
            "version": "99.0.0", "sha256": sha256_hex(&bytes), "url": "Didactum.app.tar.gz",
            "dmgUrl": "Didactum-Installer.dmg", "dmgSha256": sha256_hex(b"disk image"),
        })),
    )
    .unwrap();
    let setting = dist.display().to_string();
    let exe = tmp.path().join("Applications/Didactum.app/Contents/MacOS/didactum-desktop");
    std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
    let manager = Arc::new(HotBundleManager::new(&tmp.path().join("data")));
    let tools = Tools { lsregister: "/usr/bin/true".into(), ..Tools::default() };

    // A Developer ID build: the ad-hoc archive verifies as a signature, but not as ours.
    let pinned = Updater::with_hot_manager(tools.clone(), Arc::clone(&manager));
    pinned.set_trust(test_trust());
    let error = pinned.check_and_stage(Some(&setting), true, &exe).await.unwrap_err();
    // Refused by the team requirement itself, not by a broken signature or a bad rule.
    assert!(error.message.contains("failed to satisfy"), "{}", error.message);
    assert!(pinned.ready().is_none() && pinned.status().dmg_path.is_none());

    // Somebody else's real signature (Apple's, on `ls`) fails the same pin.
    let foreign = Path::new("/bin/ls");
    assert!(updater::verify_code_signature(foreign, &tools, &Trust { team_id: None, ..test_trust() }).await.is_ok());
    let refused = updater::verify_code_signature(foreign, &tools, &test_trust()).await.unwrap_err();
    assert!(refused.message.contains("failed to satisfy"), "{}", refused.message);

    // An Ed25519-pinned ad-hoc build (like GitHub releases before Developer ID is set)
    // verifies the manifest signature, tarball SHA-256, and ad-hoc code signature cleanly.
    let ed25519_ad_hoc = Updater::with_hot_manager(tools.clone(), Arc::clone(&manager));
    ed25519_ad_hoc.set_trust(Trust { team_id: None, ..test_trust() });
    assert!(ed25519_ad_hoc.check_and_stage(Some(&setting), true, &exe).await.unwrap().is_some());

    // An unkeyed build (neither team_id nor baked Ed25519 keys) refuses to trust or swap itself
    // unless the person explicitly opts an unsigned local source in.
    let unkeyed = Updater::with_hot_manager(tools.clone(), Arc::clone(&manager));
    unkeyed.set_trust(Trust { keys: Vec::new(), team_id: None, allow_unsigned_local: false });
    assert!(unkeyed.check_and_stage(Some(&setting), true, &exe).await.is_err());

    let local_dir = TempDir::new("unsigned-local-native");
    let local_dist = local_dir.path().join("dist");
    std::fs::create_dir_all(&local_dist).unwrap();
    std::fs::copy(dist.join("Didactum.app.tar.gz"), local_dist.join("Didactum.app.tar.gz")).unwrap();
    std::fs::write(
        local_dist.join("latest.json"),
        serde_json::to_string(&json!({
            "version": "99.0.0", "sha256": sha256_hex(&bytes), "url": "Didactum.app.tar.gz",
        }))
        .unwrap(),
    )
    .unwrap();
    let opted_in = Updater::with_hot_manager(tools.clone(), Arc::clone(&manager));
    opted_in.set_trust(Trust { keys: Vec::new(), team_id: None, allow_unsigned_local: true });
    assert!(opted_in
        .check_and_stage(Some(&local_dist.display().to_string()), true, &exe)
        .await
        .unwrap()
        .is_some());
}

/// The release script signs what the app verifies, and publishes only what it built.
#[test]
fn the_release_script_signs_what_the_app_accepts() {
    let tmp = TempDir::new("release-script");
    // PKCS#8 for an Ed25519 seed is a fixed 16-byte header and the seed.
    let der = [&hex::decode("302e020100300506032b657004220420").unwrap()[..], &TEST_SEED].concat();
    // The armour is assembled so the hygiene scan does not read this throwaway as a leaked key.
    let armour = |edge: &str| format!("-----{edge} {} KEY-----", "PRIVATE");
    let pem = format!("{}\n{}\n{}\n", armour("BEGIN"), base64(&der), armour("END"));
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("../scripts/distribute-local.mjs");
    let js = r#"
        const m = await import(process.env.SCRIPT);
        const manifest = { schemaVersion: 2, channel: 'stable', seq: 1790000000, version: '1.0.0',
          sha256: 'a'.repeat(64), url: 'Didactum.app.tar.gz', size: 12,
          notes: 'Quizzes — "faster"\n\tnow \u0001   😀', buildSha: null };
        console.log(JSON.stringify(m.signManifest(manifest, process.env.PEM, process.env.KEY_ID)));
    "#;
    let output = std::process::Command::new("node")
        .args(["--input-type=module", "-e", js])
        .env("SCRIPT", &script)
        .env("PEM", &pem)
        .env("KEY_ID", TEST_KEY_ID)
        .current_dir(tmp.path())
        .output()
        .expect("node");
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let out: Value = serde_json::from_slice(&output.stdout).unwrap();
    let source = updater::resolve_source(None, None, Some("o/r")).unwrap().unwrap();
    updater::verify_manifest(out, &source, &test_trust(), Channel::Stable).unwrap();

    // `publish` signs only what `build` made. DRY_RUN stops it before GitHub, and a `gh` that
    // fails stands in front of the real one in case that ever changes.
    std::fs::write(tmp.path().join("key.pem"), &pem).unwrap();
    std::fs::write(tmp.path().join("gh"), "#!/bin/sh\nexit 1\n").unwrap();
    std::fs::set_permissions(tmp.path().join("gh"), PermissionsExt::from_mode(0o755)).unwrap();
    let js = r#"
        const m = await import(process.env.SCRIPT);
        const baseUrl = m.parseArgs([]).baseUrl;
        console.log(JSON.stringify([m.publicKeyBase64(process.env.PEM),
          m.buildInstallScript({ baseUrl, archiveSha256: process.env.SUM })]));
    "#;
    let sum = sha256_hex(b"x");
    let output = std::process::Command::new("node")
        .args(["--input-type=module", "-e", js])
        .envs([("PEM", pem.as_str()), ("SUM", &sum)])
        .env("SCRIPT", &script)
        .env_remove("DIDACTUM_DIST_URL")
        .output()
        .expect("node");
    let (public, install): (String, String) = serde_json::from_slice(&output.stdout).unwrap();
    let publish = |field: &str, value: &str, extra: &str| {
        let dist = tmp.path().join(format!("dist-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dist).unwrap();
        let mut manifest = json!({ "version": "1.0.0", "buildSha": "a".repeat(12), "notes": "n",
            "url": "Didactum.app.tar.gz", "sha256": sum, "dmgUrl": "Didactum-Installer.dmg",
            "dmgSha256": sum, "hotUrl": "hot-bundle.tar.gz", "hotSha256": sum });
        manifest[field] = json!(value);
        for name in ["url", "dmgUrl", "hotUrl"] {
            std::fs::write(dist.join(manifest[name].as_str().unwrap()), b"x").unwrap();
        }
        std::fs::write(dist.join("install.sh"), format!("{install}{extra}")).unwrap();
        std::fs::write(dist.join("commit"), "a".repeat(40)).unwrap();
        let channel = if field == "channel" { value } else { "beta" };
        std::fs::write(dist.join(format!("{channel}.json")), manifest.to_string()).unwrap();
        let output = std::process::Command::new("bash")
            .arg(script.with_file_name("release-local.sh"))
            .arg("publish")
            .args([&dist, &tmp.path().join("key.pem")])
            .env("DRY_RUN", "1")
            .env("DIDACTUM_RELEASE_PUBKEY", format!("{TEST_KEY_ID}={public}"))
            .env("DIDACTUM_RELEASE_KEY_ID", TEST_KEY_ID)
            .env("PATH", format!("{}:{}", tmp.path().display(), std::env::var("PATH").unwrap()))
            .env_remove("DIDACTUM_DIST_URL")
            .env_remove("OWNER_SHIPS_NOW")
            .output()
            .expect("bash");
        let said = [output.stdout, output.stderr].concat();
        (output.status.success(), String::from_utf8_lossy(&said).into_owned())
    };
    let (ok, said) = publish("notes", "n", "");
    assert!(ok && said.contains("WOULD PUBLISH beta 1.0.0"), "{said}");
    for (field, value, extra, refusal) in [
        ("notes", "n", "# edited\n", "install.sh is not"),
        ("buildSha", "", "", "manifest is for \"\""),
        ("hotUrl", "other.tar.gz", "", "hotUrl is other.tar.gz"),
        ("channel", "stable", "", "owner's word"),
    ] {
        let (ok, said) = publish(field, value, extra);
        assert!(!ok && said.contains(refusal), "{refusal}: {said}");
    }
}

#[tokio::test]
async fn a_withdrawn_release_gives_way_to_its_rollback_target() {
    let tmp = TempDir::new("withdrawn");
    let state = init_test_state(&tmp.path().join("data")).await;
    let dist = tmp.path().join("dist");
    std::fs::create_dir_all(&dist).unwrap();
    let publish = |version: &str, seq: u64, policy: Value| {
        let (mut manifest, bytes) = hot_release(tmp.path(), version);
        manifest.as_object_mut().unwrap().extend(policy.as_object().unwrap().clone());
        std::fs::write(dist.join(format!("hot-{version}.tar.gz")), bytes).unwrap();
        std::fs::write(dist.join("latest.json"), release(manifest, "stable", seq)).unwrap();
    };
    let update = || async {
        dispatch_command(&state, "app_update_stage", json!({})).await.unwrap();
        dispatch_command(&state, "app_update_apply", json!({})).await.unwrap();
        state.hot_updates.confirm_boot_ok().unwrap();
        state.hot_updates.active_version()
    };
    dispatch_command(&state, "app_update_set_source", json!({ "source": dist.display().to_string() }))
        .await
        .unwrap();
    publish("99.4.0", 1, json!({}));
    assert_eq!(update().await.as_deref(), Some("99.4.0"));

    // An older release is normally ignored; named as the way back, it is installed.
    publish("99.3.0", 2, json!({ "rollbackTo": "99.3.0" }));
    assert_eq!(update().await.as_deref(), Some("99.3.0"));

    // A replayed older manifest is refused before it can put its own rollback policy back.
    let health = || std::fs::read_to_string(state.hot_updates.root_dir().join("health.json")).unwrap();
    let current = health();
    publish("99.4.0", 1, json!({ "min_healthy_version": "99.4.0", "rollbackTo": "99.4.0" }));
    dispatch_command(&state, "app_update_check", json!({})).await.unwrap_err();
    assert_eq!(health(), current);

    // And anything below the healthy floor is dropped at the next launch.
    publish("99.3.0", 3, json!({ "min_healthy_version": "99.3.1" }));
    dispatch_command(&state, "app_update_check", json!({})).await.unwrap();
    let outcome = state.hot_updates.startup_sync(updater::current_version(), &Default::default());
    assert!(matches!(outcome, HotStartupOutcome::RolledBack { .. }), "{outcome:?}");
    assert_eq!(state.hot_updates.active_version(), None);
}
