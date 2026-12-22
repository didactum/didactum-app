use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use didactum_desktop_lib::headless::HeadlessServer;
use didactum_desktop_lib::mcp_control::{
    ControlFileRecord, ControlMode, ControlSockConfig, ControlSockServer, McpControlConfig,
    McpControlServer, CONTROL_FILENAME, CONTROL_SOCK_NAME, ENV_CONTROL_PORT, ENV_MCP_ENABLE,
};
use didactum_desktop_lib::state::{AppState, AppStateConfig};
use http::{Method, Request, StatusCode};
use http_body_util::{BodyExt, Full};
use hyper::body::Bytes;
use hyper_util::rt::TokioIo;
use serde_json::{json, Value};
use tokio::net::TcpStream;

struct TestDir(PathBuf);

impl TestDir {
    fn new(prefix: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "didactum-mcp-test-{prefix}-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).expect("create test temp dir");
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn test_state_config(dir: &Path) -> AppStateConfig {
    AppStateConfig {
        data_dir: dir.to_path_buf(),
        extra_app_origins: Vec::new(),
        external_omlx_url: Some("http://127.0.0.1:9".to_string()),
        external_omlx_api_key: None,
        omlx_binary_override: None,
    }
}

async fn http_call(
    port: u16,
    method: Method,
    path: &str,
    bearer: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let stream = TcpStream::connect(("127.0.0.1", port))
        .await
        .expect("connect to mcp control server");
    let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
        .await
        .expect("http1 handshake");
    tokio::spawn(async move {
        let _ = conn.await;
    });

    let bytes = body
        .map(|v| serde_json::to_vec(&v).expect("serialize body"))
        .unwrap_or_default();
    let mut builder = Request::builder()
        .method(method)
        .uri(path)
        .header("Host", format!("127.0.0.1:{port}"))
        .header("Connection", "close");
    if let Some(tok) = bearer {
        builder = builder.header("Authorization", format!("Bearer {tok}"));
    }
    if !bytes.is_empty() {
        builder = builder.header("Content-Type", "application/json");
    }
    let req = builder
        .body(Full::new(Bytes::from(bytes)))
        .expect("build request");

    let resp = sender.send_request(req).await.expect("send request");
    let status = resp.status();
    let collected = resp
        .into_body()
        .collect()
        .await
        .expect("read body")
        .to_bytes();
    let json = serde_json::from_slice(&collected).unwrap_or_else(|_| {
        Value::String(String::from_utf8_lossy(&collected).into_owned())
    });
    (status, json)
}

#[tokio::test]
async fn mcp_control_is_off_by_default_when_env_is_unset() {
    // Only assert when caller environment does not explicitly enable MCP.
    if std::env::var_os(ENV_MCP_ENABLE).is_some() || std::env::var_os(ENV_CONTROL_PORT).is_some() {
        return;
    }

    assert_eq!(McpControlConfig::from_env(ControlMode::Desktop), None);
    assert_eq!(McpControlConfig::from_env(ControlMode::Headless), None);

    let dir = TestDir::new("off-by-default");
    let server = HeadlessServer::spawn(
        "127.0.0.1:0",
        dir.path().to_path_buf(),
        test_state_config(dir.path()),
    )
    .await
    .expect("spawn headless server");

    assert!(
        server.mcp_control().is_none(),
        "MCP control server must remain OFF unless DIDACTUM_MCP=1 or DIDACTUM_CONTROL_PORT is set"
    );
    assert!(
        !dir.path().join(CONTROL_FILENAME).exists(),
        "mcp-control.json must not be created when disabled"
    );

    server.shutdown().await;
}

#[tokio::test]
async fn mcp_control_enforces_bearer_auth_0600_file_and_cleanup() {
    let dir = TestDir::new("auth");
    let state = Arc::new(
        AppState::init(test_state_config(dir.path()))
            .await
            .expect("init state"),
    );

    let mcp = McpControlServer::spawn(
        Arc::clone(&state),
        McpControlConfig {
            port: 0,
            mode: ControlMode::Headless,
            allow_kiosk: false,
        },
        None,
    )
    .await
    .expect("spawn mcp control");

    assert!(mcp.addr().ip().is_loopback());
    let port = mcp.addr().port();
    let control_path = dir.path().join(CONTROL_FILENAME);
    assert!(control_path.is_file(), "mcp-control.json must be written");

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&control_path)
            .expect("stat control file")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600, "mcp-control.json must have mode 0600");
    }

    let record: ControlFileRecord =
        serde_json::from_slice(&std::fs::read(&control_path).expect("read control file"))
            .expect("parse control file");
    assert_eq!(record.url, mcp.url());
    assert_eq!(record.token, mcp.token());
    assert_eq!(record.token.len(), 64, "32-byte random token must be 64 hex chars");
    assert_eq!(record.pid, std::process::id());
    assert_eq!(record.version, env!("CARGO_PKG_VERSION"));
    assert_eq!(record.mode, "headless");

    // Missing Bearer token -> 401 Unauthorized.
    let (status, _) = http_call(port, Method::GET, "/mcp/state", None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // Wrong Bearer token -> 401 Unauthorized.
    let (status, _) = http_call(port, Method::GET, "/mcp/state", Some("wrong-token"), None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let (status, _) = http_call(
        port,
        Method::POST,
        "/mcp/cmd/get_settings",
        Some("wrong-token"),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // Valid Bearer token -> 200 OK on /mcp/state.
    let (status, body) = http_call(port, Method::GET, "/mcp/state", Some(mcp.token()), None).await;
    assert_eq!(status, StatusCode::OK, "unexpected state response: {body}");
    assert_eq!(body["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(body["mode"], "headless");
    assert_eq!(body["offlineMode"], true);
    assert_eq!(body["kiosk"]["active"], false);
    assert!(body["window"].is_null());

    // Valid Bearer token on /mcp/cmd/get_settings -> 200 OK.
    let (status, settings) = http_call(
        port,
        Method::POST,
        "/mcp/cmd/get_settings",
        Some(mcp.token()),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(settings["offlineMode"], true);

    // Headless /mcp/ui_eval -> 501 Not Implemented.
    let (status, _) = http_call(
        port,
        Method::POST,
        "/mcp/ui_eval",
        Some(mcp.token()),
        Some(json!({ "expression": "1 + 1" })),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_IMPLEMENTED);

    // Non-destructive /mcp/telemetry peek.
    state
        .telemetry
        .record_error("db_error", serde_json::Map::new());
    let (status1, tel1) =
        http_call(port, Method::GET, "/mcp/telemetry?limit=50", Some(mcp.token()), None).await;
    let (status2, tel2) =
        http_call(port, Method::GET, "/mcp/telemetry?limit=50", Some(mcp.token()), None).await;
    assert_eq!(status1, StatusCode::OK);
    assert_eq!(status2, StatusCode::OK);
    assert!(tel1["eventsCount"].as_i64().unwrap_or(0) >= 1);
    assert_eq!(
        tel1["eventsCount"], tel2["eventsCount"],
        "telemetry peek must not clear queued events"
    );

    // Shutdown must delete mcp-control.json cleanly.
    mcp.shutdown().await;
    assert!(
        !control_path.exists(),
        "mcp-control.json must be removed on graceful shutdown"
    );
    state.shutdown().await;
}

#[tokio::test]
async fn mcp_control_refuses_mutations_when_kiosk_is_locked_unless_allowed() {
    let dir = TestDir::new("kiosk-guard");
    let state = Arc::new(
        AppState::init(test_state_config(dir.path()))
            .await
            .expect("init state"),
    );

    // Server WITHOUT allow_kiosk.
    let guarded = McpControlServer::spawn(
        Arc::clone(&state),
        McpControlConfig {
            port: 0,
            mode: ControlMode::Headless,
            allow_kiosk: false,
        },
        None,
    )
    .await
    .expect("spawn guarded mcp");
    let guarded_port = guarded.addr().port();

    // Kiosk mutation commands are refused even before Kiosk is active when allow_kiosk=false.
    let (status, _) = http_call(
        guarded_port,
        Method::POST,
        "/mcp/cmd/kiosk_enable",
        Some(guarded.token()),
        Some(json!({ "password": "secret-pass" })),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // Lock Kiosk Mode via AppState directly.
    state
        .kiosk
        .set_password(&state.machine_db, None, "test-kiosk-pass")
        .expect("set kiosk password");
    state
        .kiosk
        .enable(&state.machine_db, None, None)
        .expect("enable kiosk");
    assert!(state.kiosk.is_active());

    // Read-only state and read-only commands still succeed while locked.
    let (status, st) =
        http_call(guarded_port, Method::GET, "/mcp/state", Some(guarded.token()), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(st["kiosk"]["active"], true);

    let (status, _) = http_call(
        guarded_port,
        Method::POST,
        "/mcp/cmd/get_settings",
        Some(guarded.token()),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // Live tutoring commands (`tutor:live`) MUST succeed while Kiosk Mode is locked!
    for (path, body) in [
        ("/mcp/cmd/engines_status", json!({})),
        ("/mcp/cmd/stage_rpc", json!({ "tool": "stage_find", "need": "wave" })),
        ("/mcp/cmd/stage_pulse", json!({ "kind": "tick" })),
        ("/mcp/cmd/sheet_find", json!({ "need": "molecule" })),
        (
            "/mcp/cmd/sheet_express",
            json!({ "id": "kiosk-live", "source": "scene \"Kiosk Live\"\nput a \"Force\"", "wait_for_learner": false }),
        ),
        (
            "/mcp/cmd/sheet_look",
            json!({ "sheet_id": "kiosk-live", "mode": "summary" }),
        ),
        ("/mcp/cmd/sheet_read", json!({ "view": "stats" })),
    ] {
        let (status, resp) =
            http_call(guarded_port, Method::POST, path, Some(guarded.token()), Some(body)).await;
        assert_eq!(
            status,
            StatusCode::OK,
            "live tutoring command {path} must succeed while Kiosk Mode is locked, got {status}: {resp}"
        );
    }

    // Control mutations MUST be refused with 403 Forbidden while Kiosk is locked.
    for (path, body) in [
        ("/mcp/cmd/update_settings", json!({ "offlineMode": false })),
        ("/mcp/cmd/profiles_create", json!({ "name": "Blocked" })),
        ("/mcp/cmd/kiosk_disable", json!({ "password": "test-kiosk-pass" })),
        ("/mcp/ui_eval", json!({ "expression": "1 + 1" })),
        ("/mcp/chat_turn", json!({ "message": "hello" })),
    ] {
        let (status, resp) =
            http_call(guarded_port, Method::POST, path, Some(guarded.token()), Some(body)).await;
        assert_eq!(
            status,
            StatusCode::FORBIDDEN,
            "expected 403 Forbidden on {path} while kiosk is locked, got {status}: {resp}"
        );
    }

    guarded.shutdown().await;

    // Now spawn with allow_kiosk: true (DIDACTUM_MCP_ALLOW_KIOSK=1) and verify mutations succeed.
    let allowed = McpControlServer::spawn(
        Arc::clone(&state),
        McpControlConfig {
            port: 0,
            mode: ControlMode::Headless,
            allow_kiosk: true,
        },
        None,
    )
    .await
    .expect("spawn allow_kiosk mcp");
    let allowed_port = allowed.addr().port();

    let (status, updated) = http_call(
        allowed_port,
        Method::POST,
        "/mcp/cmd/update_settings",
        Some(allowed.token()),
        Some(json!({ "theme": "dark" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(updated["theme"], "dark");

    let (status, unlocked) = http_call(
        allowed_port,
        Method::POST,
        "/mcp/cmd/kiosk_disable",
        Some(allowed.token()),
        Some(json!({ "password": "test-kiosk-pass" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(unlocked["active"], false);

    allowed.shutdown().await;
    state.shutdown().await;
}

#[tokio::test]
async fn control_sock_peer_auth_tutor_live_scope_kiosk_tutoring_and_unified_didactum_mcp_binary() {
    let dir = TestDir::new("sock");
    // Keep Unix socket path strictly under macOS `SUN_LEN` (104 bytes).
    let short_id = &uuid::Uuid::new_v4().simple().to_string()[..8];
    let sock_dir = PathBuf::from(format!("/tmp/didactum-cs-{short_id}"));
    std::fs::create_dir_all(&sock_dir).expect("create short sock dir");
    let _sock_dir_cleanup = TestDir(sock_dir.clone());

    let state = Arc::new(
        AppState::init(test_state_config(dir.path()))
            .await
            .expect("init state"),
    );

    // 1. Bind zero-config control.sock in default `tutor:live` scope.
    let sock_cfg = ControlSockConfig::default_tutor_live(&sock_dir);
    let sock_server = ControlSockServer::spawn(Arc::clone(&state), sock_cfg, None)
        .await
        .expect("spawn control.sock server");
    let sock_path = sock_server.socket_path().to_path_buf();
    assert_eq!(sock_path, sock_dir.join(CONTROL_SOCK_NAME));
    assert!(sock_path.exists(), "control.sock must exist while running");

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let sock_mode = std::fs::metadata(&sock_path)
            .expect("stat control.sock")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(sock_mode, 0o600, "control.sock must be mode 0600");
        let dir_mode = std::fs::metadata(&sock_dir)
            .expect("stat sock_dir")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(dir_mode, 0o700, "control.sock parent dir must be mode 0700");
    }

    // 2. Lock Kiosk Mode and prove live tutoring via control.sock works smoothly while admin ops are blocked!
    state
        .kiosk
        .set_password(&state.machine_db, None, "kiosk-pass-123")
        .expect("set kiosk pass");
    state
        .kiosk
        .enable(&state.machine_db, None, None)
        .expect("enable kiosk");
    assert!(state.kiosk.is_active());

    let client = didactum_mcp::ipc::ControlSockClient::new(sock_path.clone());
    let backend = Arc::new(didactum_mcp::backend::ControlSockBackend::new(client.clone()));
    let mcp_server = didactum_mcp::DidactumMcpServer::new(
        backend,
        didactum_mcp::scopes::ScopeSet::tutor_only(),
    );

    // Exact 5 T5 tools visible in tutor scope.
    let tool_names: Vec<String> = mcp_server
        .visible_tools()
        .into_iter()
        .map(|t| t.name.to_string())
        .collect();
    assert_eq!(tool_names, vec!["express", "find", "look", "read", "record", "plan", "make"]);

    // Live `express` over peer-authenticated control.sock works inside Kiosk Mode!
    let expr = mcp_server
        .execute_tool(
            "express",
            json!({
                "id": "sock-wave",
                "source": "scene \"Sound Wave\"\nput a \"Crest\"\nput b \"Trough\" right-of a",
                "wait_for_learner": false
            }),
        )
        .await
        .expect("express over control.sock");
    assert_ne!(expr.is_error, Some(true), "express failed: {expr:?}");

    // Class-B Truth Kernel pre-flight rejects unbalanced chemistry over control.sock!
    let bad_chem = mcp_server
        .execute_tool(
            "express",
            json!({
                "id": "bad-chem",
                "source": "scene \"Broken\"\nchem H2 + O2 -> H2O",
                "wait_for_learner": false
            }),
        )
        .await
        .expect("express bad chem");
    let bad_json = bad_chem.structured_content.expect("structured_content");
    assert_eq!(bad_json["ok"], false, "unbalanced reaction must be rejected: {bad_json}");

    // `look` over control.sock returns default-on resvg PNG bytes!
    let look = mcp_server
        .execute_tool("look", json!({ "sheet_id": "sock-wave" }))
        .await
        .expect("look over control.sock");
    assert_ne!(look.is_error, Some(true));
    assert_eq!(look.content.len(), 2, "expected text + PNG image block from look");

    // Admin / settings / kiosk / command ops MUST be rejected on default tutor:live control.sock!
    for blocked in ["app_settings", "app_profiles", "app_kiosk", "didactum_command"] {
        let err = client
            .call(blocked, json!({}))
            .await
            .expect_err("admin op must be rejected on tutor:live control.sock");
        assert!(
            err.to_string().contains("scope"),
            "expected scope rejection for {blocked}, got: {err}"
        );
    }

    // 3. If the unified `didactum-mcp` binary is built in Cargo target dir, run a live stdio
    //    JSON-RPC session against `--socket <control.sock>` too!
    let maybe_bin = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().and_then(|d| d.parent()).map(|d| d.join("didactum-mcp")))
        .filter(|p| p.is_file());
    if let Some(bin) = maybe_bin {
        let sock_for_bin = sock_path.clone();
        let res = tokio::task::spawn_blocking(move || {
            let mut child = Command::new(&bin)
                .args([
                    "--stdio",
                    "--scope",
                    "tutor",
                    "--socket",
                    sock_for_bin.to_str().expect("utf8 sock"),
                ])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .expect("spawn unified didactum-mcp");

            let mut stdin = child.stdin.take().expect("stdin");
            let mut reader = BufReader::new(child.stdout.take().expect("stdout"));
            let send_recv = |stdin: &mut std::process::ChildStdin,
                             reader: &mut BufReader<std::process::ChildStdout>,
                             req: Value|
             -> Value {
                writeln!(stdin, "{req}").expect("write req");
                stdin.flush().expect("flush");
                let mut line = String::new();
                let n = reader.read_line(&mut line).expect("read resp");
                assert!(n > 0, "unexpected EOF from didactum-mcp");
                serde_json::from_str(&line).expect("parse resp")
            };

            let init = send_recv(
                &mut stdin,
                &mut reader,
                json!({
                    "jsonrpc": "2.0",
                    "id": 1,
                    "method": "initialize",
                    "params": {
                        "protocolVersion": "2024-11-05",
                        "capabilities": {},
                        "clientInfo": { "name": "rust-test", "version": "1.0" }
                    }
                }),
            );
            assert_eq!(init["id"], 1);
            assert_eq!(init["result"]["serverInfo"]["name"], "didactum-mcp");

            writeln!(
                &mut stdin,
                "{}",
                json!({ "jsonrpc": "2.0", "method": "notifications/initialized" })
            )
            .expect("write initialized");
            stdin.flush().expect("flush");

            let list = send_recv(
                &mut stdin,
                &mut reader,
                json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {} }),
            );
            let names: Vec<&str> = list["result"]["tools"]
                .as_array()
                .expect("tools array")
                .iter()
                .filter_map(|t| t["name"].as_str())
                .collect();
            assert_eq!(names, vec!["express", "find", "look", "read", "record", "plan", "make"]);

            let call = send_recv(
                &mut stdin,
                &mut reader,
                json!({
                    "jsonrpc": "2.0",
                    "id": 3,
                    "method": "tools/call",
                    "params": {
                        "name": "look",
                        "arguments": { "sheet_id": "sock-wave", "mode": "summary" }
                    }
                }),
            );
            assert_ne!(call["result"]["isError"], true);
            assert!(call["result"]["content"][0]["text"]
                .as_str()
                .unwrap_or("")
                .contains("Crest"));

            drop(stdin);
            let status = child.wait().expect("wait didactum-mcp");
            assert!(status.success(), "didactum-mcp exited with {status}");
        });
        tokio::time::timeout(Duration::from_secs(30), res)
            .await
            .expect("didactum-mcp stdio test timed out")
            .expect("didactum-mcp stdio test panicked");
    }

    // 4. Graceful shutdown must remove control.sock cleanly!
    sock_server.shutdown().await;
    assert!(
        !sock_path.exists(),
        "control.sock must be removed on graceful shutdown"
    );
    state.shutdown().await;
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn native_macos_export_sheet_mp4_produces_valid_mp4_without_ffmpeg() {
    use didactum_desktop_lib::commands::dispatch_command;

    let dir = TestDir::new("mp4-export");
    let state = Arc::new(
        AppState::init(test_state_config(dir.path()))
            .await
            .expect("init state"),
    );

    let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="160" height="90" viewBox="0 0 160 90"><rect width="160" height="90" fill="#141e29"/><circle cx="80" cy="45" r="24" fill="#38b2ac"/></svg>"##;
    let out_path = dir.path().join("lesson.mp4");
    let res = dispatch_command(
        &state,
        "export_sheet_mp4",
        json!({
            "outputPath": out_path.display().to_string(),
            "width": 160,
            "height": 90,
            "fps": 10,
            "codec": "h264",
            "svgFrames": [svg, svg, svg, svg, svg],
            "tidalAudio": "c4 e4 g4"
        }),
    )
    .await
    .expect("export_sheet_mp4 succeeds");

    assert_eq!(res["ok"], true);
    assert_eq!(res["hasAudio"], true);
    assert!(res["bytes"].as_u64().unwrap_or(0) > 100);

    let mp4_bytes = std::fs::read(&out_path).expect("read exported mp4");
    assert!(mp4_bytes.len() > 100);
    assert!(
        mp4_bytes.windows(4).any(|w| w == b"ftyp"),
        "exported file must contain ISO BMFF ftyp box"
    );

    state.shutdown().await;
}

#[tokio::test]
async fn control_sock_record_organize_updates_subject_and_topic() {
    let dir = TestDir::new("record-organize");
    let short_id = &uuid::Uuid::new_v4().simple().to_string()[..8];
    let sock_dir = PathBuf::from(format!("/tmp/didactum-cs-{short_id}"));
    std::fs::create_dir_all(&sock_dir).expect("create short sock dir");
    let _sock_dir_cleanup = TestDir(sock_dir.clone());

    let state = Arc::new(
        AppState::init(test_state_config(dir.path()))
            .await
            .expect("init state"),
    );

    let detail = state
        .persist_new_lesson(
            &state.db(),
            &state.blobs(),
            db::CreateExplainerInput {
                title: "Kepler's Laws".to_string(),
                slug: Some("keplers-laws".to_string()),
                kind: protocol::ExplainerKind::Lesson,
                difficulty: protocol::Difficulty::Intermediate,
                summary: "Planetary motion".to_string(),
                subject: None,
                topic: None,
                tags: vec![],
                pinned: false,
                html_body: "<!doctype html><html><body><h1>Kepler</h1></body></html>".to_string(),
                version_note: None,
                state: None,
                store: None,
            },
            "test HTML",
        )
        .expect("create explainer");

    let sock_server = ControlSockServer::spawn(
        Arc::clone(&state),
        ControlSockConfig::default_tutor_live(&sock_dir),
        None,
    )
    .await
    .expect("spawn control.sock server");
    let client = didactum_mcp::ipc::ControlSockClient::new(sock_server.socket_path().to_path_buf());

    let resp = client
        .call(
            "record",
            json!({
                "kind": "organize",
                "id": detail.summary.id,
                "subject": "Astronomy",
                "topic": "Orbits"
            }),
        )
        .await
        .expect("record(kind=organize) must succeed over control.sock");

    assert_eq!(resp["subjectName"], "Astronomy");
    assert_eq!(resp["topicName"], "Orbits");

    let updated = state
        .db()
        .get_explainer(&detail.summary.id)
        .expect("read updated explainer");
    assert_eq!(updated.summary.subject_name.as_deref(), Some("Astronomy"));
    assert_eq!(updated.summary.topic_name.as_deref(), Some("Orbits"));

    sock_server.shutdown().await;
    state.shutdown().await;
}
