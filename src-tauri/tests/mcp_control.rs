use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use didactum_desktop_lib::headless::HeadlessServer;
use didactum_desktop_lib::mcp_control::{
    ControlFileRecord, ControlMode, McpControlConfig, McpControlServer, CONTROL_FILENAME,
    ENV_CONTROL_PORT, ENV_MCP_ENABLE,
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

    // Control mutations MUST be refused with 403 Forbidden while Kiosk is locked.
    for (path, body) in [
        ("/mcp/cmd/update_settings", json!({ "offlineMode": false })),
        ("/mcp/cmd/profiles_create", json!({ "name": "Blocked" })),
        ("/mcp/cmd/kiosk_disable", json!({ "password": "test-kiosk-pass" })),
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
async fn didactum_mcp_stdio_binary_handles_initialize_tools_list_and_tools_call() {
    let dir = TestDir::new("stdio-bin");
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

    let control_file = mcp.control_file().to_path_buf();
    let bin = env!("CARGO_BIN_EXE_didactum_mcp");

    let result = tokio::task::spawn_blocking(move || {
        // 1. Standard newline-delimited JSON-RPC session.
        let mut child = Command::new(bin)
            .args(["--control-file", control_file.to_str().expect("utf8 path")])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn didactum_mcp");

        let mut stdin = child.stdin.take().expect("stdin");
        let stdout = child.stdout.take().expect("stdout");
        let mut reader = BufReader::new(stdout);

        let send_recv = |stdin: &mut std::process::ChildStdin,
                         reader: &mut BufReader<std::process::ChildStdout>,
                         req: Value|
         -> Value {
            writeln!(stdin, "{req}").expect("write jsonrpc line");
            stdin.flush().expect("flush stdin");
            let mut line = String::new();
            let n = reader.read_line(&mut line).expect("read jsonrpc response");
            assert!(n > 0, "unexpected EOF from didactum_mcp");
            serde_json::from_str(&line).expect("parse jsonrpc response")
        };

        // initialize
        let init_resp = send_recv(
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
        assert_eq!(init_resp["id"], 1);
        assert_eq!(init_resp["result"]["protocolVersion"], "2024-11-05");
        assert_eq!(init_resp["result"]["serverInfo"]["name"], "didactum");
        assert_eq!(
            init_resp["result"]["serverInfo"]["version"],
            env!("CARGO_PKG_VERSION")
        );
        assert!(init_resp["result"]["capabilities"]["tools"].is_object());

        // notifications/initialized (must produce no response)
        writeln!(
            &mut stdin,
            "{}",
            json!({ "jsonrpc": "2.0", "method": "notifications/initialized" })
        )
        .expect("write notification");
        stdin.flush().expect("flush notification");

        // tools/list
        let list_resp = send_recv(
            &mut stdin,
            &mut reader,
            json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {} }),
        );
        assert_eq!(list_resp["id"], 2);
        let tool_names: Vec<&str> = list_resp["result"]["tools"]
            .as_array()
            .expect("tools array")
            .iter()
            .filter_map(|t| t["name"].as_str())
            .collect();
        for expected in [
            "didactum_state",
            "didactum_engines",
            "didactum_select_engine",
            "didactum_chat_send",
            "didactum_settings",
            "didactum_profiles",
            "didactum_kiosk",
            "didactum_airdrop_drop",
            "didactum_update_check",
            "didactum_telemetry_peek",
            "didactum_ui_inspect",
            "didactum_command",
        ] {
            assert!(
                tool_names.contains(&expected),
                "tools/list missing {expected}: {tool_names:?}"
            );
        }

        // tools/call: didactum_state
        let state_resp = send_recv(
            &mut stdin,
            &mut reader,
            json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "tools/call",
                "params": { "name": "didactum_state", "arguments": {} }
            }),
        );
        assert_eq!(state_resp["result"]["isError"], false);
        let state_json: Value = serde_json::from_str(
            state_resp["result"]["content"][0]["text"]
                .as_str()
                .expect("state text"),
        )
        .expect("parse state json");
        assert_eq!(state_json["version"], env!("CARGO_PKG_VERSION"));
        let original_profile_id = state_json["activeProfileId"]
            .as_str()
            .expect("activeProfileId")
            .to_string();

        // tools/call: didactum_profiles (create + switch + delete)
        let prof_create = send_recv(
            &mut stdin,
            &mut reader,
            json!({
                "jsonrpc": "2.0",
                "id": 4,
                "method": "tools/call",
                "params": {
                    "name": "didactum_profiles",
                    "arguments": { "action": "create", "name": "Stdio Learner", "switchTo": true }
                }
            }),
        );
        assert_eq!(prof_create["result"]["isError"], false);
        let prof_json: Value = serde_json::from_str(
            prof_create["result"]["content"][0]["text"]
                .as_str()
                .expect("profile text"),
        )
        .expect("parse profile json");
        let new_id = prof_json["profile"]["id"].as_str().expect("new profile id");
        assert_eq!(prof_json["activeProfileId"], new_id);

        let prof_delete = send_recv(
            &mut stdin,
            &mut reader,
            json!({
                "jsonrpc": "2.0",
                "id": 5,
                "method": "tools/call",
                "params": {
                    "name": "didactum_profiles",
                    "arguments": { "action": "delete", "id": new_id }
                }
            }),
        );
        assert_eq!(prof_delete["result"]["isError"], false);
        let del_json: Value = serde_json::from_str(
            prof_delete["result"]["content"][0]["text"]
                .as_str()
                .expect("delete text"),
        )
        .expect("parse delete json");
        assert_eq!(del_json["activeProfileId"], original_profile_id);

        // tools/call: didactum_settings (update + read back)
        let set_resp = send_recv(
            &mut stdin,
            &mut reader,
            json!({
                "jsonrpc": "2.0",
                "id": 6,
                "method": "tools/call",
                "params": {
                    "name": "didactum_settings",
                    "arguments": { "offlineMode": false, "theme": "dark" }
                }
            }),
        );
        assert_eq!(set_resp["result"]["isError"], false);
        let set_json: Value = serde_json::from_str(
            set_resp["result"]["content"][0]["text"]
                .as_str()
                .expect("settings text"),
        )
        .expect("parse settings json");
        assert_eq!(set_json["offlineMode"], false);
        assert_eq!(set_json["theme"], "dark");

        drop(stdin);
        let exit = child.wait().expect("wait didactum_mcp");
        assert!(exit.success(), "didactum_mcp exited with {exit}");

        // 2. Content-Length framed JSON-RPC compatibility check.
        let mut framed = Command::new(bin)
            .args(["--control-file", control_file.to_str().expect("utf8 path")])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn framed didactum_mcp");
        let mut f_in = framed.stdin.take().expect("framed stdin");
        let mut f_out = BufReader::new(framed.stdout.take().expect("framed stdout"));
        let ping_body = json!({ "jsonrpc": "2.0", "id": 99, "method": "ping" }).to_string();
        write!(f_in, "Content-Length: {}\r\n\r\n{}", ping_body.len(), ping_body)
            .expect("write framed ping");
        f_in.flush().expect("flush framed ping");
        let mut hdr = String::new();
        f_out.read_line(&mut hdr).expect("read Content-Length");
        let len: usize = hdr
            .trim()
            .strip_prefix("Content-Length:")
            .expect("Content-Length header")
            .trim()
            .parse()
            .expect("parse Content-Length");
        let mut blank = String::new();
        f_out.read_line(&mut blank).expect("read header separator");
        let mut body = vec![0u8; len];
        f_out.read_exact(&mut body).expect("read framed body");
        let parsed: Value = serde_json::from_slice(&body).expect("parse framed response");
        assert_eq!(parsed["id"], 99);
        assert_eq!(parsed["result"], json!({}));
        drop(f_in);
        let exit2 = framed.wait().expect("wait framed didactum_mcp");
        assert!(exit2.success(), "framed didactum_mcp exited with {exit2}");
    });

    tokio::time::timeout(Duration::from_secs(30), result)
        .await
        .expect("stdio test timed out")
        .expect("stdio test panicked");

    mcp.shutdown().await;
    state.shutdown().await;
}
