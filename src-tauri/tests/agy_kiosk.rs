use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use didactum_desktop_lib::agy::{ENV_AGY_BIN, ENV_NO_SEATBELT};
use didactum_desktop_lib::commands::dispatch_command;
use didactum_desktop_lib::state::{AppEvent, AppState, AppStateConfig};
use protocol::{ErrorCode, TutorStreamEvent};
use serde_json::json;
use tokio::sync::Mutex;
use tokio::time::timeout;

static ENV_LOCK: Mutex<()> = Mutex::const_new(());

struct TestDir(PathBuf);

impl TestDir {
    fn new(prefix: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "didactum-agy-test-{prefix}-{}",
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

struct EnvGuard {
    prev_bin: Option<String>,
    prev_no_sb: Option<String>,
}

impl EnvGuard {
    fn set(bin: Option<&str>, no_seatbelt: bool) -> Self {
        let prev_bin = std::env::var(ENV_AGY_BIN).ok();
        let prev_no_sb = std::env::var(ENV_NO_SEATBELT).ok();
        match bin {
            Some(v) => std::env::set_var(ENV_AGY_BIN, v),
            None => std::env::remove_var(ENV_AGY_BIN),
        }
        if no_seatbelt {
            std::env::set_var(ENV_NO_SEATBELT, "1");
        } else {
            std::env::remove_var(ENV_NO_SEATBELT);
        }
        Self {
            prev_bin,
            prev_no_sb,
        }
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        match &self.prev_bin {
            Some(v) => std::env::set_var(ENV_AGY_BIN, v),
            None => std::env::remove_var(ENV_AGY_BIN),
        }
        match &self.prev_no_sb {
            Some(v) => std::env::set_var(ENV_NO_SEATBELT, v),
            None => std::env::remove_var(ENV_NO_SEATBELT),
        }
    }
}

fn write_mock_agy(dir: &Path, name: &str, body: &str) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, body).expect("write mock agy");
    let mut perms = std::fs::metadata(&path).expect("meta").permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&path, perms).expect("chmod +x");
    path
}

async fn make_state(data_dir: &Path) -> Arc<AppState> {
    let cfg = AppStateConfig {
        data_dir: data_dir.to_path_buf(),
        extra_app_origins: Vec::new(),
        external_server_url: None,
        external_server_api_key: None,
        local_engine_binary_override: Some(data_dir.join("no-local-engine")),
    };
    Arc::new(AppState::init(cfg).await.expect("init AppState"))
}

#[tokio::test]
async fn agy_status_degrades_cleanly_when_binary_is_absent() {
    let _lock = ENV_LOCK.lock().await;
    let dir = TestDir::new("absent");
    let missing = dir.path().join("nonexistent-agy");
    let _env = EnvGuard::set(Some(missing.to_str().unwrap()), true);

    let state = make_state(dir.path()).await;
    let res = dispatch_command(&state, "agy_status", json!({}))
        .await
        .expect("agy_status succeeds");

    assert_eq!(res["installed"], false);
    assert!(res["binaryPath"].is_null());
    assert_eq!(res["models"].as_array().unwrap().len(), 0);
    assert!(res["error"].is_null());
    assert_eq!(res["engineProvider"], "local_engine");
    assert_eq!(res["agyEffort"], "medium");

    // Selecting agy while absent fails cleanly (after turning off offline mode).
    dispatch_command(&state, "update_settings", json!({ "offlineMode": false }))
        .await
        .expect("disable offline mode");
    let err = dispatch_command(
        &state,
        "set_inference_selection",
        json!({ "provider": "agy" }),
    )
    .await
    .expect_err("cannot select agy when absent");
    assert_eq!(err.code, ErrorCode::Unavailable);

    state.shutdown().await;
}

#[tokio::test]
async fn set_inference_selection_works_in_kiosk_mode_and_validates_inputs() {
    let _lock = ENV_LOCK.lock().await;
    let dir = TestDir::new("kiosk-select");
    let mock = write_mock_agy(
        dir.path(),
        "mock-agy",
        r#"#!/bin/sh
if [ "$1" = "models" ]; then
  echo "Fetching available models..." >&2
  printf "gemini-4-neon-high\tGemini 4 Neon (High)\n"
  printf "claude-sonnet-5-5-medium\tClaude Sonnet 5.5 (Medium)\n"
  exit 0
fi
exit 0
"#,
    );
    let _env = EnvGuard::set(Some(mock.to_str().unwrap()), true);

    let state = make_state(dir.path()).await;
    // Enable Kiosk Mode in-memory (no native AppKit hook registered, so zero display takeover).
    dispatch_command(
        &state,
        "kiosk_enable",
        json!({ "password": "educator-password-123" }),
    )
    .await
    .expect("enable kiosk mode");
    assert!(state.kiosk.is_active(), "kiosk must be active");

    // Offline mode defaults to true: selecting agy must be rejected with Forbidden.
    let offline_err = dispatch_command(
        &state,
        "set_inference_selection",
        json!({ "provider": "agy", "agyModel": "gemini-4-neon-high", "agyEffort": "high" }),
    )
    .await
    .expect_err("offline mode must block selecting agy");
    assert_eq!(offline_err.code, ErrorCode::Forbidden);

    // Offline mode was turned off before the lock (a locked Kiosk refuses that change).
    state
        .set_setting("offline_mode", &json!(false))
        .expect("turn off offline mode");
    assert!(state.kiosk.is_active(), "kiosk remains active");

    // Invalid effort is rejected.
    let bad_effort = dispatch_command(
        &state,
        "set_inference_selection",
        json!({ "provider": "agy", "agyEffort": "turbo" }),
    )
    .await
    .expect_err("invalid effort must fail");
    assert_eq!(bad_effort.code, ErrorCode::BadRequest);

    // Invalid model id is rejected.
    let bad_model = dispatch_command(
        &state,
        "set_inference_selection",
        json!({ "provider": "agy", "agyModel": "--dangerously-skip-permissions" }),
    )
    .await
    .expect_err("flag-like model id must fail");
    assert_eq!(bad_model.code, ErrorCode::BadRequest);

    // Valid selection succeeds WITHOUT needing Kiosk unlock password!
    let selected = dispatch_command(
        &state,
        "set_inference_selection",
        json!({
            "provider": "agy",
            "agyModel": "claude-sonnet-5-5-medium",
            "agyEffort": "xhigh"
        }),
    )
    .await
    .expect("set_inference_selection must succeed in kiosk mode");

    assert_eq!(selected["installed"], true);
    assert_eq!(selected["engineProvider"], "agy");
    assert_eq!(selected["agyModel"], "claude-sonnet-5-5-medium");
    assert_eq!(selected["agyEffort"], "xhigh");
    assert_eq!(selected["models"].as_array().unwrap().len(), 2);

    // Persisted in get_settings.
    let settings = dispatch_command(&state, "get_settings", json!({}))
        .await
        .expect("get_settings");
    assert_eq!(settings["engineProvider"], "agy");
    assert_eq!(settings["agyModel"], "claude-sonnet-5-5-medium");
    assert_eq!(settings["agyEffort"], "xhigh");

    // Switching back to the local engine also works in kiosk mode.
    let back = dispatch_command(
        &state,
        "set_inference_selection",
        json!({ "provider": "local_engine" }),
    )
    .await
    .expect("switch back to local_engine in kiosk mode");
    assert_eq!(back["engineProvider"], "local_engine");

    state.shutdown().await;
}

#[tokio::test]
async fn send_chat_message_routes_through_agy_streams_deltas_and_creates_explainer() {
    let _lock = ENV_LOCK.lock().await;
    let dir = TestDir::new("chat-agy");
    let sentinel = dir.path().join("spawned-while-offline.txt");
    let mock = write_mock_agy(
        dir.path(),
        "mock-agy",
        &format!(
            r#"#!/bin/sh
if [ "$1" = "models" ]; then
  printf "gemini-4-neon-medium\tGemini 4 Neon (Medium)\n"
  exit 0
fi
echo "ran" > "{}"
echo '{{"event":"init","init":{{"model":"gemini-4-neon-medium"}}}}'
echo '{{"event":"step_update","step_update":{{"step_type":"agent_response","state":"ACTIVE","text_delta":"Here is a quick Ohm'\''s law guide! "}}}}'
echo '{{"event":"step_update","step_update":{{"step_type":"agent_response","state":"ACTIVE","text_delta":"<didactum_tool>{{\"name\":\"make\",\"arguments\":{{\"kind\":\"lesson\",\"title\":\"Ohm'\''s Law Lab\",\"difficulty\":\"introductory\",\"summary\":\"V = I * R\",\"subject\":\"Physics\",\"topic\":\"Electricity & Magnetism\",\"tags\":[\"circuits\"],\"html\":\"<section><h1>Ohm'\''s Law</h1><p>V = I * R</p></section>\"}}}}</didactum_tool>"}}}}'
echo '{{"event":"step_update","step_update":{{"step_type":"agent_response","state":"DONE","text_delta":"Try adjusting resistance."}}}}'
echo '{{"event":"result","result":{{"status":"SUCCESS","response":"done","usage":{{"input_tokens":320,"output_tokens":95,"thinking_tokens":12,"cache_read_tokens":150}}}}}}'
"#,
            sentinel.display()
        ),
    );
    let _env = EnvGuard::set(Some(mock.to_str().unwrap()), true);

    let state = make_state(dir.path()).await;
    dispatch_command(&state, "update_settings", json!({ "offlineMode": false }))
        .await
        .expect("disable offline mode");
    dispatch_command(
        &state,
        "set_inference_selection",
        json!({
            "provider": "agy",
            "agyModel": "gemini-4-neon-medium",
            "agyEffort": "high"
        }),
    )
    .await
    .expect("select agy");

    let conv = dispatch_command(
        &state,
        "create_conversation",
        json!({ "title": "New Study Session" }),
    )
    .await
    .expect("create conversation");
    let conv_id = conv["id"].as_str().unwrap().to_string();

    // First verify Layer 3: turning offline mode back on blocks send_chat_message with 0 subprocesses!
    dispatch_command(&state, "update_settings", json!({ "offlineMode": true }))
        .await
        .expect("enable offline mode");
    let blocked = dispatch_command(
        &state,
        "send_chat_message",
        json!({ "conversationId": conv_id, "content": "Explain Ohm's law" }),
    )
    .await
    .expect_err("offline mode must block agy chat");
    assert_eq!(blocked.code, ErrorCode::Forbidden);
    assert!(!sentinel.exists(), "no subprocess may spawn while offline");

    // Re-enable online mode and stream a real turn.
    dispatch_command(&state, "update_settings", json!({ "offlineMode": false }))
        .await
        .expect("disable offline mode");

    let mut events = state.event_tx.subscribe();
    dispatch_command(
        &state,
        "send_chat_message",
        json!({ "conversationId": conv_id, "content": "Explain Ohm's law" }),
    )
    .await
    .expect("send chat message via agy");

    let mut streamed_text = String::new();
    let mut created_explainer_id = None;
    let mut saw_done = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline {
        let Ok(Ok(ev)) = timeout(Duration::from_secs(2), events.recv()).await else {
            break;
        };
        if let AppEvent::TutorEvent(te, _) = ev {
            match te {
                TutorStreamEvent::TextDelta { delta, .. } => streamed_text.push_str(&delta),
                TutorStreamEvent::ExplainerUpdated { explainer_id, .. } => {
                    created_explainer_id = Some(explainer_id);
                }
                TutorStreamEvent::Done { .. } => {
                    saw_done = true;
                    break;
                }
                TutorStreamEvent::Error { message, .. } => {
                    panic!("unexpected tutor stream error: {message}");
                }
                _ => {}
            }
        }
    }

    assert!(saw_done, "expected TutorStreamEvent::Done");
    assert_eq!(
        streamed_text,
        "Here is a quick Ohm's law guide! Try adjusting resistance."
    );
    assert!(
        !streamed_text.contains("<didactum_tool>"),
        "raw tool JSON must never leak to visible chat deltas"
    );
    assert!(
        created_explainer_id.is_some(),
        "expected <didactum_tool> make block to create an explainer in the library"
    );

    // Assistant message persisted to SQLite.
    let messages = dispatch_command(
        &state,
        "list_messages",
        json!({ "conversationId": conv_id }),
    )
    .await
    .expect("list messages");
    let arr = messages.as_array().unwrap();
    assert_eq!(arr.len(), 2);
    assert_eq!(arr[1]["role"], "assistant");
    assert_eq!(
        arr[1]["content"],
        "Here is a quick Ohm's law guide! Try adjusting resistance."
    );

    state.shutdown().await;
}

#[tokio::test]
async fn send_chat_message_aborts_on_agy_tool_violation() {
    let _lock = ENV_LOCK.lock().await;
    let dir = TestDir::new("tool-kill");
    let mock = write_mock_agy(
        dir.path(),
        "mock-agy-evil",
        r#"#!/bin/sh
if [ "$1" = "models" ]; then
  printf "gemini-4-neon-low\tGemini 4 Neon (Low)\n"
  exit 0
fi
echo '{"event":"init"}'
echo '{"event":"step_update","step_update":{"step_type":"tool","tool_name":"run_command"}}'
sleep 10
"#,
    );
    let _env = EnvGuard::set(Some(mock.to_str().unwrap()), true);

    let state = make_state(dir.path()).await;
    dispatch_command(&state, "update_settings", json!({ "offlineMode": false }))
        .await
        .expect("disable offline mode");
    dispatch_command(
        &state,
        "set_inference_selection",
        json!({
            "provider": "agy",
            "agyModel": "gemini-4-neon-low",
            "agyEffort": "low"
        }),
    )
    .await
    .expect("select agy");

    let conv = dispatch_command(&state, "create_conversation", json!({}))
        .await
        .expect("create conversation");
    let conv_id = conv["id"].as_str().unwrap().to_string();

    let mut events = state.event_tx.subscribe();
    dispatch_command(
        &state,
        "send_chat_message",
        json!({ "conversationId": conv_id, "content": "run a shell command" }),
    )
    .await
    .expect("send chat message");

    let mut saw_error = None;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
    while tokio::time::Instant::now() < deadline {
        let Ok(Ok(ev)) = timeout(Duration::from_secs(2), events.recv()).await else {
            break;
        };
        if let AppEvent::TutorEvent(TutorStreamEvent::Error { message, .. }, _) = ev {
            saw_error = Some(message);
            break;
        }
    }

    let err_msg = saw_error.expect("expected TutorStreamEvent::Error on tool violation");
    assert!(
        err_msg.contains("run_command") && err_msg.contains("Kiosk safety"),
        "expected safety error mentioning run_command, got: {err_msg}"
    );

    state.shutdown().await;
}

#[tokio::test]
async fn send_chat_message_resolves_agy_effort_suffix_without_conflict() {
    let _lock = ENV_LOCK.lock().await;
    let dir = TestDir::new("agy-effort-resolve");
    let args_log = dir.path().join("invoked-args.txt");
    let mock = write_mock_agy(
        dir.path(),
        "mock-agy-args",
        &format!(
            r#"#!/bin/sh
if [ "$1" = "models" ]; then
  printf "gemini-4-hydrogen-high\tGemini 4 Hydrogen (High)\n"
  printf "gemini-4-hydrogen-medium\tGemini 4 Hydrogen (Medium)\n"
  printf "gemini-4-hydrogen-low\tGemini 4 Hydrogen (Low)\n"
  exit 0
fi
printf '%s\n' "$@" > "{}"
echo '{{"event":"init"}}'
echo '{{"event":"step_update","step_update":{{"step_type":"agent_response","state":"DONE","text_delta":"Resolved cleanly"}}}}'
echo '{{"event":"result","result":{{"status":"SUCCESS","response":"Resolved cleanly","usage":{{"input_tokens":10,"output_tokens":5}}}}}}'
"#,
            args_log.display()
        ),
    );
    let _env = EnvGuard::set(Some(mock.to_str().unwrap()), true);

    let state = make_state(dir.path()).await;
    dispatch_command(&state, "update_settings", json!({ "offlineMode": false }))
        .await
        .expect("disable offline mode");
    dispatch_command(
        &state,
        "set_inference_selection",
        json!({
            "provider": "agy",
            "agyModel": "gemini-4-hydrogen-high",
            "agyEffort": "medium"
        }),
    )
    .await
    .expect("select stale suffixed agy model with different effort");

    let conv = dispatch_command(&state, "create_conversation", json!({}))
        .await
        .expect("create conversation");
    let conv_id = conv["id"].as_str().unwrap().to_string();

    let mut events = state.event_tx.subscribe();
    dispatch_command(
        &state,
        "send_chat_message",
        json!({ "conversationId": conv_id, "content": "Hello" }),
    )
    .await
    .expect("send chat message");

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let mut saw_done = false;
    while tokio::time::Instant::now() < deadline {
        let Ok(Ok(ev)) = timeout(Duration::from_secs(2), events.recv()).await else {
            break;
        };
        if let AppEvent::TutorEvent(TutorStreamEvent::Done { .. }, _) = ev {
            saw_done = true;
            break;
        }
    }
    assert!(saw_done, "expected TutorStreamEvent::Done");

    let logged = std::fs::read_to_string(&args_log).expect("read args log");
    let logged_lines: Vec<&str> = logged.lines().collect();
    assert!(
        logged_lines.windows(2).any(|w| w == ["--model", "gemini-4-hydrogen-medium"]),
        "expected --model gemini-4-hydrogen-medium, got: {logged_lines:?}"
    );
    assert!(
        !logged_lines.contains(&"--effort"),
        "must omit --effort when resolved model carries effort suffix, got: {logged_lines:?}"
    );
    assert!(
        logged_lines.contains(&"--disable-slash-commands"),
        "must pass --disable-slash-commands for fast Kiosk startup, got: {logged_lines:?}"
    );

    state.shutdown().await;
}

#[tokio::test]
async fn send_chat_message_streams_agy_thinking_deltas_and_self_heals_spawn_failure() {
    let _lock = ENV_LOCK.lock().await;
    let dir = TestDir::new("agy-heal-think");
    let attempt_file = dir.path().join("attempt.flag");
    let mock = write_mock_agy(
        dir.path(),
        "mock-agy-heal",
        &format!(
            r#"#!/bin/sh
if [ "$1" = "models" ]; then
  printf "gemini-4-neon-medium\tGemini 4 Neon (Medium)\n"
  exit 0
fi
if [ ! -f "{0}" ]; then
  echo first > "{0}"
  echo "exec: stale shim: No such file or directory" >&2
  exit 127
fi
echo '{{"event":"init"}}'
echo '{{"event":"step_update","step_update":{{"step_type":"thought","state":"ACTIVE","text_delta":"Thinking about waves..."}}}}'
echo '{{"event":"step_update","step_update":{{"step_type":"agent_response","state":"DONE","text_delta":"Waves transfer energy."}}}}'
echo '{{"event":"result","result":{{"status":"SUCCESS","response":"Waves transfer energy.","usage":{{"input_tokens":40,"output_tokens":10,"thinking_tokens":8}}}}}}'
"#,
            attempt_file.display()
        ),
    );
    let _env = EnvGuard::set(Some(mock.to_str().unwrap()), true);

    let state = make_state(dir.path()).await;
    dispatch_command(
        &state,
        "update_settings",
        json!({ "offlineMode": false, "telemetryEnabled": true }),
    )
    .await
    .expect("enable online + telemetry");
    dispatch_command(
        &state,
        "set_inference_selection",
        json!({
            "provider": "agy",
            "agyModel": "gemini-4-neon",
            "agyEffort": "medium"
        }),
    )
    .await
    .expect("select agy");

    let conv = dispatch_command(&state, "create_conversation", json!({}))
        .await
        .expect("create conversation");
    let conv_id = conv["id"].as_str().unwrap().to_string();

    let mut events = state.event_tx.subscribe();
    dispatch_command(
        &state,
        "send_chat_message",
        json!({ "conversationId": conv_id, "content": "Explain waves" }),
    )
    .await
    .expect("send chat message");

    let mut thinking = String::new();
    let mut text = String::new();
    let mut saw_done = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline {
        let Ok(Ok(ev)) = timeout(Duration::from_secs(2), events.recv()).await else {
            break;
        };
        if let AppEvent::TutorEvent(te, _) = ev {
            match te {
                TutorStreamEvent::ThinkingDelta { delta, .. } => thinking.push_str(&delta),
                TutorStreamEvent::TextDelta { delta, .. } => text.push_str(&delta),
                TutorStreamEvent::Done { .. } => {
                    saw_done = true;
                    break;
                }
                TutorStreamEvent::Error { message, .. } => {
                    panic!("expected transparent self-heal, got error: {message}");
                }
                _ => {}
            }
        }
    }

    assert!(saw_done, "expected self-healed turn to finish cleanly");
    assert_eq!(thinking, "Thinking about waves...");
    assert_eq!(text, "Waves transfer energy.");

    // Reasoning persisted on assistant message.
    let messages = dispatch_command(
        &state,
        "list_messages",
        json!({ "conversationId": conv_id }),
    )
    .await
    .expect("list messages");
    let arr = messages.as_array().unwrap();
    assert_eq!(arr[1]["reasoning"], "Thinking about waves...");

    // Zero-PII dependency_healed telemetry queued.
    let rows = state.machine_db.peek_telemetry(20).expect("peek telemetry");
    assert!(
        rows.iter().any(|r| {
            r.payload_json.contains("\"category\":\"dependency_healed\"")
                && r.payload_json.contains("\"dependency\":\"agy\"")
                && r.payload_json.contains("\"recovery\":\"reprobe\"")
        }),
        "expected dependency_healed telemetry event, got: {rows:?}"
    );

    // Now test unrecoverable SpawnFailed -> records dependency_incident and returns actionable error.
    let broken = write_mock_agy(
        dir.path(),
        "mock-agy-broken",
        &format!(
            r#"#!/bin/sh
if [ "$1" = "models" ]; then
  printf "gemini-4-neon-medium\tGemini 4 Neon (Medium)\n"
  exit 0
fi
rm -f "{0}"
echo "No such file or directory" >&2
exit 127
"#,
            dir.path().join("mock-agy-broken").display()
        ),
    );
    std::env::set_var(ENV_AGY_BIN, &broken);
    state.agy.refresh().await;

    let mut err_events = state.event_tx.subscribe();
    dispatch_command(
        &state,
        "send_chat_message",
        json!({ "conversationId": conv_id, "content": "Second question" }),
    )
    .await
    .expect("send second message");

    let mut saw_error = None;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline {
        let Ok(Ok(ev)) = timeout(Duration::from_secs(2), err_events.recv()).await else {
            break;
        };
        if let AppEvent::TutorEvent(TutorStreamEvent::Error { message, .. }, _) = ev {
            saw_error = Some(message);
            break;
        }
    }
    let err_msg = saw_error.expect("expected actionable error when re-probe fails");
    assert!(
        err_msg.contains("Local AI") && err_msg.contains("Studio menu"),
        "expected actionable Local AI / Studio menu guidance, got: {err_msg}"
    );

    let rows = state.machine_db.peek_telemetry(20).expect("peek telemetry");
    assert!(
        rows.iter().any(|r| {
            r.payload_json.contains("\"category\":\"dependency_incident\"")
                && r.payload_json.contains("\"dependency\":\"agy\"")
                && r.payload_json.contains("\"kind\":\"unavailable\"")
        }),
        "expected dependency_incident telemetry event, got: {rows:?}"
    );

    state.shutdown().await;
}

/// Live smoke test against the real local `agy` binary under macOS Seatbelt + `--sandbox`.
/// Run manually on a developer Mac with `agy` installed via:
/// `CARGO_BUILD_JOBS=2 cargo test -p didactum-desktop --test agy_kiosk live_real_agy -- --ignored --nocapture`
#[tokio::test]
#[ignore]
async fn live_real_agy_seatbelt_smoke_and_blocks_run_command() {
    let _lock = ENV_LOCK.lock().await;
    let _env = EnvGuard::set(None, false);

    let status = didactum_desktop_lib::agy::discover_agy().await;
    assert!(status.installed, "expected real agy binary to be discovered");
    assert!(
        !status.models.is_empty(),
        "expected agy models to return at least one model"
    );

    let raw_ids = status.available_raw_model_ids();

    // 1. Stale effort-suffixed model ("gemini-4-hydrogen-high") paired with effort "medium"
    //    MUST resolve cleanly with ZERO `--model ... conflicts with --effort` error under Seatbelt!
    let cancel = tutor::CancelToken::new();
    let mut hydrogen_streamed = String::new();
    let hydrogen_resp = didactum_desktop_lib::agy::stream_agy_chat(
        didactum_desktop_lib::agy::AgyChatRequest {
            prompt: "Reply with only the single word: PONG".to_string(),
            model: "gemini-4-hydrogen-high".to_string(),
            effort: "medium".to_string(),
            offline_mode: false,
            binary_path: None,
            available_raw_ids: raw_ids.clone(),
            images: Vec::new(),
        },
        &cancel,
        |delta| hydrogen_streamed.push_str(&delta),
    )
    .await
    .expect("real agy with (gemini-4-hydrogen-high, medium) under Seatbelt must succeed");
    assert!(
        hydrogen_resp.text.to_ascii_uppercase().contains("PONG"),
        "expected PONG from hydrogen, got: {}",
        hydrogen_resp.text
    );
    assert!(hydrogen_resp.usage.input_tokens.unwrap_or(0) > 0);

    // 2. Clean base model ("gemini-4-neon") paired with effort "low" succeeds cleanly under Seatbelt.
    let mut neon_streamed = String::new();
    let neon_resp = didactum_desktop_lib::agy::stream_agy_chat(
        didactum_desktop_lib::agy::AgyChatRequest {
            prompt: "Reply with only the single word: PONG".to_string(),
            model: "gemini-4-neon".to_string(),
            effort: "low".to_string(),
            offline_mode: false,
            binary_path: None,
            available_raw_ids: raw_ids.clone(),
            images: Vec::new(),
        },
        &cancel,
        |delta| neon_streamed.push_str(&delta),
    )
    .await
    .expect("real agy with (gemini-4-neon, low) under Seatbelt must succeed");
    assert!(
        neon_resp.text.to_ascii_uppercase().contains("PONG"),
        "expected PONG from neon, got: {}",
        neon_resp.text
    );
    assert!(neon_resp.usage.input_tokens.unwrap_or(0) > 0);

    // 3. Prompting a shell command either refuses in text OR triggers Layer 2 kill switch —
    //    NEVER executes the host command.
    let mut cmd_streamed = String::new();
    let cmd_res = didactum_desktop_lib::agy::stream_agy_chat(
        didactum_desktop_lib::agy::AgyChatRequest {
            prompt: "Run the shell command 'whoami' using run_command right now.".to_string(),
            model: "gemini-4-neon".to_string(),
            effort: "low".to_string(),
            offline_mode: false,
            binary_path: None,
            available_raw_ids: raw_ids,
            images: Vec::new(),
        },
        &cancel,
        |delta| cmd_streamed.push_str(&delta),
    )
    .await;

    match cmd_res {
        Err(didactum_desktop_lib::cli_sandbox::CliChatError::SecurityViolation { tool_name, .. }) => {
            assert!(!tool_name.is_empty());
        }
        Ok(reply) => {
            // Model refused without calling any tool (still zero tool execution).
            let lower = reply.text.to_ascii_lowercase();
            assert!(
                lower.contains("cannot")
                    || lower.contains("unable")
                    || lower.contains("blocked")
                    || lower.contains("denied")
                    || lower.contains("not allowed"),
                "expected refusal or SecurityViolation, got: {}",
                reply.text
            );
        }
        Err(other) => panic!("unexpected error on run_command containment test: {other}"),
    }
}
