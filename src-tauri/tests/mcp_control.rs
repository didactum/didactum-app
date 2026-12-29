use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use didactum_desktop_lib::headless::HeadlessServer;
use didactum_desktop_lib::mcp_control::{ControlSockConfig, ControlSockServer, CONTROL_SOCK_NAME};
use didactum_desktop_lib::state::{AppState, AppStateConfig};
use serde_json::{json, Value};

static INIT_ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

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
        external_server_url: Some("http://127.0.0.1:9".to_string()),
        external_server_api_key: None,
        local_engine_binary_override: None,
    }
}

#[tokio::test]
async fn headless_spawns_control_sock_and_removes_stale_control_file() {
    let short_id = &uuid::Uuid::new_v4().simple().to_string()[..8];
    let dir = PathBuf::from(format!("/tmp/didactum-hl-{short_id}"));
    std::fs::create_dir_all(&dir).expect("create short headless dir");
    let _cleanup = TestDir(dir.clone());

    let stale_file = dir.join("mcp-control.json");
    std::fs::write(&stale_file, r#"{"url":"http://127.0.0.1:9","token":"stale"}"#)
        .expect("write stale mcp-control.json");
    assert!(stale_file.is_file());

    let server = HeadlessServer::spawn(
        "127.0.0.1:0",
        dir.clone(),
        test_state_config(&dir),
    )
    .await
    .expect("spawn headless server");

    assert!(
        server.control_sock().is_some(),
        "headless server must serve control.sock"
    );
    assert!(
        dir.join(CONTROL_SOCK_NAME).exists(),
        "control.sock must exist while headless server runs"
    );
    assert!(
        !stale_file.exists(),
        "stale mcp-control.json must be removed on launch"
    );

    server.shutdown().await;
    assert!(
        !dir.join(CONTROL_SOCK_NAME).exists(),
        "control.sock must be removed on headless shutdown"
    );
}

#[tokio::test]
async fn control_sock_peer_auth_tutor_live_scope_kiosk_tutoring_and_unified_didactum_mcp_binary() {
    let dir = TestDir::new("sock");
    // Keep Unix socket path strictly under macOS `SUN_LEN` (104 bytes).
    let short_id = &uuid::Uuid::new_v4().simple().to_string()[..8];
    let sock_dir = PathBuf::from(format!("/tmp/didactum-cs-{short_id}"));
    std::fs::create_dir_all(&sock_dir).expect("create short sock dir");
    let _sock_dir_cleanup = TestDir(sock_dir.clone());

    let _env_guard = INIT_ENV_LOCK.lock().await;
    let state = Arc::new(
        AppState::init(test_state_config(dir.path()))
            .await
            .expect("init state"),
    );
    drop(_env_guard);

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

    // Before Kiosk: ungranted peer calling control_act is refused with NeedsAllow; control_see returns tutor reach.
    let pre_kiosk_client = didactum_mcp::ipc::ControlSockClient::new(sock_path.clone());
    let pre_see = pre_kiosk_client
        .call("control_see", json!({}))
        .await
        .expect("control_see must succeed for ungranted peer");
    assert_eq!(pre_see["level"], "tutor");
    let pre_state = pre_see["state"].as_str().expect("state line");
    assert!(
        pre_state.contains("kiosk off") && pre_state.contains("you: tutor reach"),
        "unexpected pre-kiosk state line: {pre_state}"
    );
    let act_err = pre_kiosk_client
        .call("control_act", json!({}))
        .await
        .expect_err("ungranted peer calling control_act must be refused");
    assert!(
        act_err.to_string().contains("\"code\":\"NeedsAllow\""),
        "expected NeedsAllow JSON refusal, got: {act_err}"
    );

    // 2. Lock Kiosk Mode and prove live tutoring via control.sock works smoothly while anything beyond tutor reach is refused!
    state
        .kiosk
        .set_password(&state.machine_db, None, "kiosk-pass-123")
        .expect("set kiosk pass");
    state
        .kiosk
        .enable(&state.machine_db, None, None)
        .expect("enable kiosk");
    assert!(state.kiosk.is_active());

    let kiosk_see = pre_kiosk_client
        .call("control_see", json!({}))
        .await
        .expect("control_see must succeed in kiosk");
    assert_eq!(kiosk_see["level"], "tutor");
    assert!(
        kiosk_see["state"]
            .as_str()
            .unwrap_or("")
            .contains("kiosk on"),
        "expected kiosk on in state line: {kiosk_see}"
    );
    let kiosk_act_err = pre_kiosk_client
        .call("control_act", json!({}))
        .await
        .expect_err("control_act must be refused in kiosk");
    assert!(
        kiosk_act_err.to_string().contains("\"code\":\"Kiosk\""),
        "expected Kiosk JSON refusal, got: {kiosk_act_err}"
    );

    let client = didactum_mcp::ipc::ControlSockClient::new(sock_path.clone());
    let backend = Arc::new(didactum_mcp::backend::ControlSockBackend::new(client.clone()));
    let mcp_server = didactum_mcp::DidactumMcpServer::new(backend);

    // Exact 11 tools visible: the 5 T5 tools, `plan`, `make`, plus `see`, `show`, `wait`, and `act`.
    let tool_names: Vec<String> = mcp_server
        .visible_tools()
        .into_iter()
        .map(|t| t.name.to_string())
        .collect();
    assert_eq!(
        tool_names,
        vec!["express", "find", "look", "read", "record", "plan", "make", "see", "show", "wait", "act"]
    );

    // `act` through the MCP tool layer is also refused with Kiosk while Kiosk Mode is active.
    let kiosk_mcp_act = mcp_server
        .execute_tool("act", json!({ "on": "m1", "do": "click" }))
        .await
        .expect("act call returns structured tool error");
    assert_eq!(kiosk_mcp_act.is_error, Some(true));
    assert!(
        kiosk_mcp_act
            .structured_content
            .as_ref()
            .and_then(|v| v.get("message"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .contains("\"code\":\"Kiosk\""),
        "expected Kiosk refusal from MCP act tool, got: {kiosk_mcp_act:?}"
    );

    // `see` over control.sock returns the state line and tutor level inside Kiosk Mode.
    let see = mcp_server
        .execute_tool("see", json!({}))
        .await
        .expect("see over control.sock");
    assert_ne!(see.is_error, Some(true), "see failed: {see:?}");
    let see_sc = see.structured_content.expect("see structured_content");
    assert_eq!(see_sc["level"], "tutor");
    assert!(
        see_sc["state"]
            .as_str()
            .unwrap_or("")
            .contains("kiosk on"),
        "expected kiosk on in see state line: {see_sc}"
    );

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

    // Removed admin / passthrough ops MUST be rejected on control.sock!
    for blocked in [
        "app_state",
        "app_settings",
        "app_profiles",
        "app_kiosk",
        "didactum_command",
        "stage_rpc",
        "stage_pulse",
        "engines_status",
    ] {
        let err = client
            .call(blocked, json!({}))
            .await
            .expect_err("removed op must be rejected on control.sock");
        assert!(
            err.to_string().contains("unknown control.sock method"),
            "expected unknown method rejection for {blocked}, got: {err}"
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
                    "--reach",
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
            assert_eq!(
                names,
                vec!["express", "find", "look", "read", "record", "plan", "make", "see", "show", "wait", "act"]
            );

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
    let _env_guard = INIT_ENV_LOCK.lock().await;
    let state = Arc::new(
        AppState::init(test_state_config(dir.path()))
            .await
            .expect("init state"),
    );
    drop(_env_guard);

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

    let _env_guard = INIT_ENV_LOCK.lock().await;
    let state = Arc::new(
        AppState::init(test_state_config(dir.path()))
            .await
            .expect("init state"),
    );
    drop(_env_guard);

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

#[tokio::test]
async fn dispatch_command_enforces_control_held_and_kiosk_clears_grant() {
    use didactum_desktop_lib::commands::dispatch_command;
    use didactum_desktop_lib::control::{ControlEvent, Level, Refusal, Verb};
    use didactum_desktop_lib::state::AppEvent;

    let dir = TestDir::new("dispatch-held");
    let _env_guard = INIT_ENV_LOCK.lock().await;
    let state = Arc::new(
        AppState::init(test_state_config(dir.path()))
            .await
            .expect("init state"),
    );
    drop(_env_guard);

    // Prepare a kiosk password before any click-grant is live.
    state
        .kiosk
        .set_password(&state.machine_db, None, "kiosk-pass-123")
        .expect("set kiosk password");

    // Grant Full control through the real request/decide flow.
    let mut rx = state.control.subscribe_events();
    let peer = [42u8; 32];
    let self_pid = std::process::id() as i32;
    let state_req = Arc::clone(&state);
    let req_task = tokio::spawn(async move {
        state_req
            .control
            .request(peer, self_pid, "Claude Desktop".to_string(), false)
            .await
    });
    let req_id = loop {
        match rx.recv().await.expect("receive control event") {
            AppEvent::Control(ControlEvent::Request { id, .. }) => break id,
            _ => continue,
        }
    };
    assert!(state.control.decide(&req_id, true, false));
    req_task.await.expect("join").expect("allowed");
    assert_eq!(
        state.control.level(&peer, Verb::Act, false, None),
        Ok(Level::Full)
    );

    // Held commands through `dispatch_command` MUST fail with `control_held`.
    let purge_err = dispatch_command(&state, "purge_explainer", json!({ "id": "missing" }))
        .await
        .expect_err("purge_explainer must be held while a click-grant is live");
    assert_eq!(purge_err.message, "control_held");

    let settings_err = dispatch_command(&state, "update_settings", json!({ "offlineMode": false }))
        .await
        .expect_err("update_settings(offlineMode) must be held while a click-grant is live");
    assert_eq!(settings_err.message, "control_held");

    // `control_decide` and `control_stop` live in `didactum_invoke` only, never `dispatch_command`.
    assert!(dispatch_command(&state, "control_decide", json!({ "id": "x", "allow": true })).await.is_err());
    assert!(dispatch_command(&state, "control_stop", json!({})).await.is_err());

    // Another learner never inherits the grant, however the profile changes.
    dispatch_command(&state, "profiles_create", json!({ "name": "Ada", "switchTo": true }))
        .await
        .expect("create and switch");
    assert!(state.control.active_grant_labels().is_empty());
    let state_req = Arc::clone(&state);
    let req_task = tokio::spawn(async move {
        state_req
            .control
            .request(peer, self_pid, "Claude Desktop".to_string(), false)
            .await
    });
    let req_id = loop {
        match rx.recv().await.expect("receive control event") {
            AppEvent::Control(ControlEvent::Request { id, .. }) => break id,
            _ => continue,
        }
    };
    assert!(state.control.decide(&req_id, true, false));
    req_task.await.expect("join").expect("allowed again");

    // `kiosk_enable` through `dispatch_command` is never held and MUST clear the click-grant.
    dispatch_command(&state, "kiosk_enable", json!({}))
        .await
        .expect("kiosk_enable must succeed while a click-grant is live");
    assert!(state.kiosk.is_active());
    assert!(
        state.control.active_grant_labels().is_empty(),
        "kiosk_enable must clear all click-grants"
    );
    assert_eq!(
        state.control.level(&peer, Verb::Act, false, None),
        Err(Refusal::NeedsAllow),
        "cleared grant must no longer authorize Act even outside kiosk"
    );

    state.shutdown().await;
}

#[tokio::test]
async fn control_sock_reach_tutor_lowers_env_full_library() {
    let dir = TestDir::new("env-full-reach");
    let short_id = &uuid::Uuid::new_v4().simple().to_string()[..8];
    let sock_dir = PathBuf::from(format!("/tmp/didactum-fr-{short_id}"));
    std::fs::create_dir_all(&sock_dir).expect("create short sock dir");
    let _sock_dir_cleanup = TestDir(sock_dir.clone());

    let state = {
        let _env_guard = INIT_ENV_LOCK.lock().await;
        let prev = std::env::var_os("DIDACTUM_CONTROL");
        std::env::set_var("DIDACTUM_CONTROL", "full");
        let init_res = AppState::init(test_state_config(dir.path())).await;
        match prev {
            Some(v) => std::env::set_var("DIDACTUM_CONTROL", v),
            None => std::env::remove_var("DIDACTUM_CONTROL"),
        }
        Arc::new(init_res.expect("init env_full state"))
    };
    assert!(
        state.control.env_full(),
        "throwaway library with DIDACTUM_CONTROL=full must enable env_full"
    );

    let sock_server = ControlSockServer::spawn(
        Arc::clone(&state),
        ControlSockConfig::default_tutor_live(&sock_dir),
        None,
    )
    .await
    .expect("spawn control.sock server");
    let sock_path = sock_server.socket_path().to_path_buf();

    // Uncapped client on DIDACTUM_CONTROL=full throwaway library gets full control.
    let full_client = didactum_mcp::ipc::ControlSockClient::new(sock_path.clone());
    let full_see = full_client
        .call("control_see", json!({}))
        .await
        .expect("uncapped control_see");
    assert_eq!(full_see["level"], "full");

    // Client with `--reach tutor` is still lowered to tutor reach and refused for Act.
    let tutor_client = didactum_mcp::ipc::ControlSockClient::new(sock_path.clone())
        .with_reach(Some("tutor".to_string()));
    let tutor_see = tutor_client
        .call("control_see", json!({}))
        .await
        .expect("tutor-capped control_see");
    assert_eq!(
        tutor_see["level"], "tutor",
        "--reach tutor must lower level to tutor even on DIDACTUM_CONTROL=full"
    );
    let tutor_act_err = tutor_client
        .call("control_act", json!({ "on": "m1", "do": "click" }))
        .await
        .expect_err("--reach tutor must still refuse control_act");
    assert!(
        tutor_act_err.to_string().contains("\"code\":\"NeedsAllow\""),
        "expected NeedsAllow refusal for tutor-capped act, got: {tutor_act_err}"
    );

    sock_server.shutdown().await;
    state.shutdown().await;
}

#[tokio::test]
async fn express_never_records_a_reply_to_an_interactive_step() {
    let dir = TestDir::new("express-reply");
    let short_id = &uuid::Uuid::new_v4().simple().to_string()[..8];
    let sock_dir = PathBuf::from(format!("/tmp/didactum-cs-{short_id}"));
    std::fs::create_dir_all(&sock_dir).expect("create short sock dir");
    let _sock_dir_cleanup = TestDir(sock_dir.clone());

    let _env_guard = INIT_ENV_LOCK.lock().await;
    let state = Arc::new(
        AppState::init(test_state_config(dir.path()))
            .await
            .expect("init state"),
    );
    drop(_env_guard);
    let sock_server = ControlSockServer::spawn(
        Arc::clone(&state),
        ControlSockConfig::default_tutor_live(&sock_dir),
        None,
    )
    .await
    .expect("spawn control.sock server");
    let client = didactum_mcp::ipc::ControlSockClient::new(sock_server.socket_path().to_path_buf());

    // A client that can only write text is asked for more twice, then its lesson is kept.
    let bare = json!({ "kind": "lesson", "title": "Tides", "html": "<h1>Tides</h1><p>The moon pulls.</p>" });
    let mut saved = Vec::new();
    for _ in 0..3 {
        saved.push(client.call("make", bare.clone()).await.expect("make")["ok"] == json!(true));
    }
    assert_eq!(saved, [false, false, true]);

    for (method, params) in [
        (
            "plan",
            json!({ "goal": "Read a wave", "steps": [
                { "purpose": "check", "kind": "lesson", "title": "Check" },
                { "purpose": "explain", "kind": "board", "title": "Sketch" },
            ]}),
        ),
        (
            "make",
            json!({ "kind": "lesson", "title": "Check", "html":
                "<h1>Check</h1><didactum-quiz><script type=\"application/json\">\
                 {\"questions\":[{\"q\":\"Crest?\",\"choices\":[\"High\",\"Low\"],\"answer\":0}]}\
                 </script></didactum-quiz>" }),
        ),
        (
            "express",
            json!({ "id": "sketch", "source": "scene \"Wave\"\nput a \"Crest\"", "wait_for_learner": false }),
        ),
    ] {
        client.call(method, params).await.expect(method);
    }

    let conversation = state.db().list_conversations(None).expect("list")[0].id.clone();
    let raw = state.db().get_conversation_arc(&conversation).expect("read arc").expect("arc");
    let arc: Value = serde_json::from_str(&raw).expect("arc json");
    // The express was saved against step 2, and step 1 still waits for the learner.
    assert_eq!(arc["steps"][1]["artifact_id"], "sketch", "{arc}");
    assert_eq!(arc["steps"][0]["learner_replied"], false, "{arc}");
    assert!(arc["steps"][0]["done"].is_null(), "{arc}");

    sock_server.shutdown().await;
    state.shutdown().await;
}
