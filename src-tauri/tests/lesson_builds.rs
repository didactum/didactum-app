//! Background lesson builds against a scripted model server, through the real command surface.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use db::BuildPatch;
use didactum_desktop_lib::claude_cli::{ENV_CLAUDE_BIN, ENV_CLAUDE_NO_SEATBELT, ENV_MCP_BIN};
use didactum_desktop_lib::commands::dispatch_command;
use didactum_desktop_lib::state::{AppEvent, AppState, AppStateConfig};
use protocol::types::BuildState;
use protocol::TutorStreamEvent;
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Semaphore;

const PATIENCE: Duration = Duration::from_secs(20);

struct TestDir(PathBuf);

impl TestDir {
    fn new() -> Self {
        let dir =
            std::env::temp_dir().join(format!("didactum-builds-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).expect("temp dir");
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

/* ---------------- the model server ---------------- */

struct Reply {
    body: String,
    /// Sent only once the gate opens.
    held: bool,
}

#[derive(Default)]
struct Script {
    chat: Mutex<VecDeque<Reply>>,
    builder: Mutex<VecDeque<Reply>>,
    chat_seen: Mutex<Vec<String>>,
    builder_seen: Mutex<Vec<String>>,
    gate: Option<Arc<Semaphore>>,
    /// One completion at a time, as some local servers do.
    single_file: Option<tokio::sync::Mutex<()>>,
}

fn sse(delta: Value, finish: &str) -> String {
    let chunk = json!({"choices":[{"delta": delta, "finish_reason": finish}]});
    format!("data: {chunk}\n\ndata: [DONE]\n\n")
}

fn say(text: &str) -> Reply {
    Reply {
        body: sse(json!({"content": text}), "stop"),
        held: false,
    }
}

fn calls(text: &str, calls: &[(&str, Value)]) -> Reply {
    let calls: Vec<Value> = calls
        .iter()
        .enumerate()
        .map(|(i, (name, args))| {
            json!({"index": i, "id": format!("c{i}"), "type": "function",
                   "function": {"name": name, "arguments": args.to_string()}})
        })
        .collect();
    Reply {
        body: sse(json!({"content": text, "tool_calls": calls}), "tool_calls"),
        held: false,
    }
}

fn held(mut reply: Reply) -> Reply {
    reply.held = true;
    reply
}

fn brief(title: &str, more: Value) -> (&'static str, Value) {
    let mut args = json!({"kind": "explainer", "title": title, "brief": "show why"});
    for (key, value) in more.as_object().cloned().unwrap_or_default() {
        args[key] = value;
    }
    ("make", args)
}

fn page(heading: &str) -> Reply {
    let html = format!(
        "<!doctype html><html><head><title>t</title></head><body><h1>{heading}</h1><p>Superposition of orthogonal sine harmonics, drawn term by term.</p><didactum-lab type=\"nodes\"></didactum-lab></body></html>"
    );
    calls(
        "",
        &[(
            "make",
            json!({"kind": "explainer", "title": "x", "summary": "s", "html": html}),
        )],
    )
}

async fn read_request(stream: &mut TcpStream) -> (String, Vec<u8>) {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    let head_end = loop {
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos;
        }
        let n = stream.read(&mut tmp).await.unwrap_or(0);
        if n == 0 {
            return (String::new(), Vec::new());
        }
        buf.extend_from_slice(&tmp[..n]);
    };
    let head = String::from_utf8_lossy(&buf[..head_end]).into_owned();
    let length = head
        .lines()
        .find_map(|l| {
            let (k, v) = l.split_once(':')?;
            k.eq_ignore_ascii_case("content-length")
                .then(|| v.trim().parse::<usize>().ok())?
        })
        .unwrap_or(0);
    let mut body = buf[head_end + 4..].to_vec();
    while body.len() < length {
        let n = stream.read(&mut tmp).await.unwrap_or(0);
        if n == 0 {
            break;
        }
        body.extend_from_slice(&tmp[..n]);
    }
    (head.lines().next().unwrap_or("").to_string(), body)
}

async fn answer(mut stream: TcpStream, script: Arc<Script>) {
    let (line, body) = read_request(&mut stream).await;
    if line.starts_with("GET ") {
        let payload = if line.contains("/health") {
            r#"{"status":"ok"}"#
        } else {
            r#"{"models":[{"id":"inkling-mock","loaded":true}]}"#
        };
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
            payload.len()
        );
        let _ = stream.write_all(response.as_bytes()).await;
        return;
    }
    let request: Value = serde_json::from_slice(&body).unwrap_or_default();
    let building = request["messages"][0]["content"]
        .as_str()
        .is_some_and(|s| s.starts_with("You write one study artifact"));
    let _slot = match &script.single_file {
        Some(lock) => Some(lock.lock().await),
        None => None,
    };
    let (queue, seen) = if building {
        (&script.builder, &script.builder_seen)
    } else {
        (&script.chat, &script.chat_seen)
    };
    let reply = queue
        .lock()
        .unwrap()
        .pop_front()
        .unwrap_or_else(|| say("ok"));
    seen.lock().unwrap().push(request.to_string());
    let head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n";
    let _ = stream.write_all(head.as_bytes()).await;
    if reply.held {
        let gate = script.gate.clone().expect("a held reply needs a gate");
        let mut probe = [0u8; 1];
        tokio::select! {
            permit = gate.acquire() => permit.expect("gate").forget(),
            // The client gave up on this stream.
            _ = stream.read(&mut probe) => return,
        }
    }
    let _ = stream.write_all(reply.body.as_bytes()).await;
    let _ = stream.shutdown().await;
}

struct Server {
    url: String,
    script: Arc<Script>,
    gate: Arc<Semaphore>,
}

impl Server {
    async fn start(chat: Vec<Reply>, builder: Vec<Reply>, single_file: bool) -> Self {
        let gate = Arc::new(Semaphore::new(0));
        let script = Arc::new(Script {
            chat: Mutex::new(chat.into()),
            builder: Mutex::new(builder.into()),
            gate: Some(Arc::clone(&gate)),
            single_file: single_file.then(Default::default),
            ..Script::default()
        });
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let serving = Arc::clone(&script);
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                tokio::spawn(answer(stream, Arc::clone(&serving)));
            }
        });
        Self { url, script, gate }
    }

    fn open_gate(&self) {
        self.gate.add_permits(1);
    }

    fn builder_requests(&self) -> Vec<String> {
        self.script.builder_seen.lock().unwrap().clone()
    }

    async fn builder_reached(&self, count: usize) {
        until(|| async { (self.builder_requests().len() >= count).then_some(()) }).await;
    }
}

/* ---------------- the app ---------------- */

async fn call(state: &Arc<AppState>, cmd: &str, args: Value) -> Value {
    dispatch_command(state, cmd, args)
        .await
        .unwrap_or_else(|e| panic!("{cmd} failed: {e}"))
}

async fn open_app(dir: &TestDir, url: &str) -> Arc<AppState> {
    let state = Arc::new(
        AppState::init(AppStateConfig {
            data_dir: dir.path().to_path_buf(),
            extra_app_origins: Vec::new(),
            external_server_url: Some(url.to_string()),
            external_server_api_key: None,
            local_engine_binary_override: None,
        })
        .await
        .expect("init AppState"),
    );
    call(
        &state,
        "update_settings",
        json!({ "activeModel": "inkling-mock" }),
    )
    .await;
    state
}

async fn new_chat(state: &Arc<AppState>) -> String {
    let conv = call(state, "create_conversation", json!({})).await;
    conv["id"].as_str().unwrap().to_string()
}

async fn until<T, F: std::future::Future<Output = Option<T>>>(mut probe: impl FnMut() -> F) -> T {
    tokio::time::timeout(PATIENCE, async {
        loop {
            if let Some(found) = probe().await {
                return found;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("timed out")
}

/// Sends a message and waits until its reply is saved.
async fn send(state: &Arc<AppState>, conv: &str, text: &str) {
    let mut events = state.event_tx.subscribe();
    call(
        state,
        "send_chat_message",
        json!({ "conversationId": conv, "content": text }),
    )
    .await;
    tokio::time::timeout(PATIENCE, async {
        loop {
            match events.recv().await.expect("event") {
                AppEvent::TutorEvent(TutorStreamEvent::Done { .. }, _) => break,
                AppEvent::TutorEvent(TutorStreamEvent::Error { message, .. }, _) => {
                    panic!("{message}")
                }
                _ => {}
            }
        }
    })
    .await
    .expect("the chat never answered");
    until(|| async { (!state.has_active_turn(conv)).then_some(()) }).await;
}

async fn builds(state: &Arc<AppState>, conv: &str) -> Vec<Value> {
    let list = call(
        state,
        "list_lesson_builds",
        json!({ "conversationId": conv }),
    )
    .await;
    list.as_array().cloned().unwrap_or_default()
}

/// Waits until the chat's `at`th build is in `wanted`.
async fn build_in(state: &Arc<AppState>, conv: &str, at: usize, wanted: &str) -> Value {
    until(|| async {
        builds(state, conv)
            .await
            .get(at)
            .filter(|b| b["state"] == wanted)
            .cloned()
    })
    .await
}

/// What these tests made; a new library already holds its starter lessons.
async fn artifacts(state: &Arc<AppState>) -> Vec<Value> {
    let list = call(state, "list_explainers", json!({})).await;
    let mine = |a: &Value| {
        matches!(
            a["title"].as_str(),
            Some("Inverses" | "Zero" | "Inverses again")
        )
    };
    list.as_array()
        .into_iter()
        .flatten()
        .filter(|a| mine(a))
        .cloned()
        .collect()
}

fn asks_for(title: &str) -> Reply {
    calls("Try it first: what undoes it?", &[brief(title, json!({}))])
}

/* ---------------- T4-T9 ---------------- */

#[tokio::test]
async fn chat_answers_while_a_build_streams_and_the_build_lands() {
    let server = Server::start(
        vec![asks_for("Inverses"), say("Still here.")],
        vec![held(page("Inverses"))],
        false,
    )
    .await;
    let dir = TestDir::new();
    let state = open_app(&dir, &server.url).await;
    let conv = new_chat(&state).await;
    let mut events = state.event_tx.subscribe();

    send(&state, &conv, "Teach me inverses").await;
    server.builder_reached(1).await;
    send(&state, &conv, "Meanwhile, what is 3 x 4?").await;
    assert!(server.script.chat_seen.lock().unwrap()[1].contains("[BUILDS]"));
    assert_eq!(
        build_in(&state, &conv, 0, "building").await["phase"],
        "drafting"
    );
    assert!(artifacts(&state).await.is_empty());
    assert!(state.is_busy());

    server.open_gate();
    let done = build_in(&state, &conv, 0, "done").await;
    let made = artifacts(&state).await;
    assert_eq!(made.len(), 1);
    assert_eq!(done["explainerId"], made[0]["id"]);
    // The card hangs on the reply that asked, and the lesson arrives before the card says done.
    let messages = call(&state, "list_messages", json!({ "conversationId": conv })).await;
    assert_eq!(messages[1]["toolCalls"][0]["build"], done["id"]);
    assert_eq!(done["messageId"], messages[1]["id"]);
    let mut arrived = false;
    while let Ok(event) = events.try_recv() {
        match event {
            AppEvent::LibraryChanged(p) if p.fresh => {
                assert_eq!(
                    p.build_id.as_deref(),
                    done["id"].as_str(),
                    "a quiet build announced itself"
                );
                arrived = true;
            }
            AppEvent::LessonBuild(view) if view.state == protocol::types::BuildState::Done => {
                assert!(arrived, "done before the lesson was announced");
            }
            _ => {}
        }
    }
    assert!(arrived);
}

#[tokio::test]
async fn cancel_and_save_cannot_both_win() {
    let server = Server::start(
        vec![asks_for("Inverses"), asks_for("Zero")],
        vec![held(page("Inverses")), page("Zero")],
        false,
    )
    .await;
    let dir = TestDir::new();
    let state = open_app(&dir, &server.url).await;
    let conv = new_chat(&state).await;

    send(&state, &conv, "Teach me inverses").await;
    server.builder_reached(1).await;
    let id = builds(&state, &conv).await[0]["id"].clone();
    assert_eq!(
        call(&state, "cancel_lesson_build", json!({ "id": id })).await["state"],
        "cancelled"
    );
    server.open_gate();
    until(|| async { (state.builds.running_count() == 0).then_some(()) }).await;
    assert!(artifacts(&state).await.is_empty());

    // The other way round: once saved, Cancel changes nothing and says so without an error.
    send(&state, &conv, "Now zero").await;
    let done = build_in(&state, &conv, 1, "done").await;
    let late = call(&state, "cancel_lesson_build", json!({ "id": done["id"] })).await;
    assert_eq!(late["state"], "done");
    assert_eq!(artifacts(&state).await.len(), 1);
}

#[tokio::test]
async fn a_build_survives_restart_and_profile_switch() {
    let server = Server::start(
        vec![asks_for("Inverses")],
        vec![
            held(page("Inverses")),
            held(page("Inverses")),
            held(page("Inverses")),
        ],
        false,
    )
    .await;
    let dir = TestDir::new();
    let state = open_app(&dir, &server.url).await;
    let conv = new_chat(&state).await;
    let home = call(&state, "profiles_list", json!({})).await["activeProfileId"].clone();
    send(&state, &conv, "Teach me inverses").await;
    server.builder_reached(1).await;

    let mut events = state.event_tx.subscribe();
    call(
        &state,
        "profiles_create",
        json!({ "name": "Sibling", "switchTo": true }),
    )
    .await;
    until(|| async { (state.builds.running_count() == 0).then_some(()) }).await;
    assert!(
        artifacts(&state).await.is_empty(),
        "built into the other learner's library"
    );
    while let Ok(event) = events.try_recv() {
        assert!(
            !matches!(event, AppEvent::LessonBuild(_)),
            "another learner heard of the build"
        );
    }

    call(&state, "profiles_switch", json!({ "id": home })).await;
    server.builder_reached(2).await;
    state.shutdown().await;
    drop(state);

    let state = open_app(&dir, &server.url).await;
    state.builds.start(&state);
    server.builder_reached(3).await;
    server.open_gate();
    build_in(&state, &conv, 0, "done").await;
    assert_eq!(artifacts(&state).await.len(), 1);
}

/// The chat cannot know a build's id before it exists, so later turns are scripted then.
fn then_say(server: &Server, reply: Reply) {
    server.script.chat.lock().unwrap().push_back(reply);
}

fn change(id: &Value) -> Reply {
    let more = json!({"update": id, "brief": "use pizza slices"});
    calls("Changing it.", &[brief("Inverses", more)])
}

#[tokio::test]
async fn changing_a_running_build_updates_its_result() {
    let server = Server::start(
        vec![asks_for("Inverses")],
        vec![held(page("Draft")), page("With pizza"), page("Again")],
        false,
    )
    .await;
    let dir = TestDir::new();
    let state = open_app(&dir, &server.url).await;
    let conv = new_chat(&state).await;
    send(&state, &conv, "Teach me inverses").await;
    server.builder_reached(1).await;
    let first = builds(&state, &conv).await[0]["id"].clone();

    then_say(&server, change(&first));
    send(&state, &conv, "With pizza, please").await;
    assert_eq!(
        builds(&state, &conv).await.len(),
        1,
        "a change opened a second card"
    );
    server.open_gate();
    let done = build_in(&state, &conv, 0, "done").await;
    assert!(server.builder_requests()[1].contains("[STEER FROM TUTOR]: use pizza slices"));
    assert_eq!(artifacts(&state).await[0]["currentVersion"], 1);

    // Changing a finished build publishes the next version of the same artifact.
    then_say(&server, change(&first));
    send(&state, &conv, "Once more").await;
    let next = build_in(&state, &conv, 1, "done").await;
    assert_eq!(next["explainerId"], done["explainerId"]);
    assert_eq!(next["version"], 2);
    assert_eq!(artifacts(&state).await.len(), 1);
}

#[tokio::test]
async fn a_failed_build_is_remembered_by_the_change_to_it() {
    let refused = || calls("", &[("make", json!({"kind": "explainer", "title": "x"}))]);
    let server = Server::start(
        vec![asks_for("Inverses")],
        vec![refused(), refused(), refused(), page("Second go")],
        false,
    )
    .await;
    let dir = TestDir::new();
    let state = open_app(&dir, &server.url).await;
    let conv = new_chat(&state).await;
    send(&state, &conv, "Teach me inverses").await;
    let failed = build_in(&state, &conv, 0, "failed").await;
    assert_eq!(failed["retryable"], true);
    assert!(artifacts(&state).await.is_empty());

    then_say(&server, change(&failed["id"]));
    send(&state, &conv, "Try with pizza").await;
    let done = build_in(&state, &conv, 1, "done").await;
    assert_eq!(done["isUpdate"], false);
    let asked = &server.builder_requests()[3];
    assert!(asked.contains("show why") && asked.contains("use pizza slices"));
    assert_eq!(artifacts(&state).await.len(), 1);
}

#[tokio::test]
async fn arc_step_follows_its_build() {
    let plan = json!({"goal": "Understand inverses", "steps": [
        {"purpose": "explain", "kind": "explainer", "title": "Inverses"},
        {"purpose": "practise", "kind": "quiz", "title": "Check"}
    ]});
    let server = Server::start(
        vec![calls(
            "Start here.",
            &[("plan", plan), brief("Inverses", json!({"step": 1}))],
        )],
        vec![held(page("Inverses"))],
        false,
    )
    .await;
    let dir = TestDir::new();
    let state = open_app(&dir, &server.url).await;
    let conv = new_chat(&state).await;
    let arc = || -> Value {
        let raw = state
            .db()
            .get_conversation_arc(&conv)
            .unwrap()
            .expect("arc");
        serde_json::from_str(&raw).unwrap()
    };
    send(&state, &conv, "Teach me inverses").await;
    server.builder_reached(1).await;
    let id = builds(&state, &conv).await[0]["id"].clone();
    assert_eq!(arc()["steps"][0]["build_id"], id);

    // A second ask for the same step is refused while the first is written.
    then_say(
        &server,
        calls("", &[brief("Inverses again", json!({"step": 1}))]),
    );
    then_say(&server, say("It is on its way."));
    send(&state, &conv, "Where is it?").await;
    assert_eq!(builds(&state, &conv).await.len(), 1);

    server.open_gate();
    let done = build_in(&state, &conv, 0, "done").await;
    assert_eq!(arc()["steps"][0]["artifact_id"], done["explainerId"]);
    assert_eq!(arc()["steps"][0]["build_id"], Value::Null);
}

/// Evidence that names a board answers that board's step alone, and points at the made lesson.
#[tokio::test]
async fn board_evidence_completes_only_its_own_step() {
    let server = Server::start(Vec::new(), Vec::new(), false).await;
    let dir = TestDir::new();
    let state = open_app(&dir, &server.url).await;
    let conv = new_chat(&state).await;
    let arc = json!({"goal": "g", "steps": [
        {"purpose": "explore", "kind": "board", "title": "a", "artifact_id": "board-1"},
        {"purpose": "explain", "kind": "notebook", "title": "b", "artifact_id": "lesson-1"}
    ]});
    state.db().set_conversation_arc(&conv, Some(&arc.to_string())).unwrap();
    let bet = |board: &str| json!({"conversationId": conv, "summary": "bet 3", "explainerId": board});

    let other = call(&state, "arc_evidence", bet("board-2")).await;
    assert_eq!(other["arc"]["open"], Value::Null);
    let raw = state.db().get_conversation_arc(&conv).unwrap().unwrap();
    assert!(!raw.contains("bet 3"), "another board's bet completed this step: {raw}");

    let own = call(&state, "arc_evidence", bet("board-1")).await;
    assert_eq!(own["arc"]["open"], "lesson-1");
}

#[tokio::test]
async fn a_one_at_a_time_server_answers_chat_then_finishes_the_build() {
    let server = Server::start(
        vec![asks_for("Inverses"), say("Twelve.")],
        // Never released: only giving way frees the server.
        vec![held(page("Inverses")), page("Inverses")],
        true,
    )
    .await;
    let dir = TestDir::new();
    let state = open_app(&dir, &server.url).await;
    state.builds.set_give_way_after(Duration::from_millis(300));
    let conv = new_chat(&state).await;
    send(&state, &conv, "Teach me inverses").await;
    server.builder_reached(1).await;

    send(&state, &conv, "What is 3 x 4?").await;
    build_in(&state, &conv, 0, "done").await;
    assert_eq!(server.builder_requests().len(), 2);
    assert_eq!(artifacts(&state).await.len(), 1);
}

#[tokio::test]
async fn deleting_a_chat_cancels_every_open_build() {
    let server = Server::start(
        vec![asks_for("Inverses")],
        vec![held(page("Inverses"))],
        false,
    )
    .await;
    let dir = TestDir::new();
    let state = open_app(&dir, &server.url).await;
    let conv = new_chat(&state).await;
    send(&state, &conv, "Teach me inverses").await;
    server.builder_reached(1).await;
    for title in ["Zero", "Inverses again"] {
        then_say(&server, asks_for(title));
        send(&state, &conv, title).await;
    }
    let ids: Vec<String> = builds(&state, &conv)
        .await
        .iter()
        .map(|b| b["id"].as_str().unwrap().to_string())
        .collect();
    // One in every open state. The first two moves stand in for runs that are that far on.
    let force = |id: &str, from, to| {
        state
            .db()
            .move_build(id, &[from], to, BuildPatch::default())
            .unwrap()
    };
    force(&ids[0], BuildState::Building, BuildState::Saving).expect("saving");
    force(&ids[1], BuildState::Queued, BuildState::Building).expect("building");

    let mut events = state.event_tx.subscribe();
    call(&state, "delete_conversation", json!({ "id": conv })).await;

    let mut told = Vec::new();
    while let Ok(event) = events.try_recv() {
        if let AppEvent::LessonBuild(view) = event {
            assert_eq!(view.state, BuildState::Cancelled);
            told.push(view.id);
        }
    }
    told.sort();
    let mut wanted = ids.clone();
    wanted.sort();
    assert_eq!(told, wanted);
    // A save refused from here on may not put its build back.
    assert!(force(&ids[0], BuildState::Saving, BuildState::Building).is_none());

    server.open_gate();
    until(|| async { (state.builds.running_count() == 0).then_some(()) }).await;
    let rows = state.db().list_builds(&conv).unwrap();
    assert!(rows.iter().all(|b| b.state == BuildState::Cancelled));
    assert!(artifacts(&state).await.is_empty());
}

/* ---------------- a CLI model ---------------- */

/// Stands in for `claude`: keeps each call's arguments and input, and answers from the file
/// named for it. The builder's first reply waits for `go`.
const FAKE_CLAUDE: &str = r#"#!/bin/sh
case "$*" in
  *--version*) echo "2.1.336 (Claude Code)"; exit 0 ;;
  *--print*) ;;
  *) exit 0 ;;
esac
input=$(cat)
case "$*" in
  *"You write one study artifact"*) who=build ;;
  *) who=chat ;;
esac
n=1
while ! mkdir "$LOG/$who-$n" 2>/dev/null; do n=$((n+1)); done
printf '%s\n' "$@" > "$LOG/$who-$n/args"
printf '%s' "$input" > "$LOG/$who-$n/input"
if [ "$who-$n" = build-1 ]; then
  while [ ! -e "$LOG/go" ]; do sleep 0.05; done
fi
if [ -e "$LOG/$who-$n.reply" ]; then cat "$LOG/$who-$n.reply"; else cat "$LOG/ok.reply"; fi
"#;

fn claude_says(text: &str) -> String {
    let delta = json!({"type": "stream_event", "event": {
        "type": "content_block_delta", "index": 0,
        "delta": {"type": "text_delta", "text": text}
    }});
    let result = json!({"type": "result", "subtype": "success", "is_error": false, "result": "ok"});
    format!("{delta}\n{result}\n")
}

fn tag((name, arguments): (&str, Value)) -> String {
    format!(
        "<didactum_tool>{}</didactum_tool>",
        json!({"name": name, "arguments": arguments})
    )
}

#[tokio::test]
async fn a_claude_build_runs_its_tool_loop_without_the_live_mcp_tools() {
    use std::os::unix::fs::PermissionsExt;

    let log = TestDir::new();
    let bin = log.path().join("claude");
    let script = FAKE_CLAUDE.replace("$LOG", log.path().to_str().unwrap());
    std::fs::write(&bin, script).unwrap();
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    let reply = |name: &str, text: &str| {
        std::fs::write(log.path().join(format!("{name}.reply")), claude_says(text)).unwrap();
    };
    let read = |call: &str, what: &str| {
        std::fs::read_to_string(log.path().join(call).join(what)).unwrap_or_default()
    };
    reply("ok", "ok");
    reply("chat-1", &tag(brief("Inverses", json!({}))));
    reply(
        "build-1",
        &tag(("search_library", json!({"query": "inverses"}))),
    );
    let html = "<!doctype html><html><head><title>t</title></head><body><h1>Inverses</h1><p>Undo a multiplication by dividing.</p><didactum-lab type=\"nodes\"></didactum-lab></body></html>";
    reply(
        "build-2",
        &tag((
            "make",
            json!({"kind": "explainer", "title": "x", "summary": "s", "html": html}),
        )),
    );
    // Only this test uses the CLI provider, so nothing else reads these. Any executable will
    // do as the MCP server: it is configured, never started.
    std::env::set_var(ENV_CLAUDE_BIN, &bin);
    std::env::set_var(ENV_CLAUDE_NO_SEATBELT, "1");
    std::env::set_var(ENV_MCP_BIN, &bin);

    let server = Server::start(Vec::new(), Vec::new(), false).await;
    let dir = TestDir::new();
    let state = open_app(&dir, &server.url).await;
    call(&state, "update_settings", json!({ "offlineMode": false })).await;
    call(
        &state,
        "set_inference_selection",
        json!({ "provider": "claude", "claudeModel": "sonnet", "claudeEffort": "medium" }),
    )
    .await;
    let conv = new_chat(&state).await;
    send(&state, &conv, "Teach me inverses").await;
    until(|| async { log.path().join("build-1/input").exists().then_some(()) }).await;

    // A change sent while the builder is mid-reply reaches its next turn.
    let id = builds(&state, &conv).await[0]["id"].clone();
    let change = json!({"update": id, "brief": "use pizza slices"});
    reply("chat-2", &tag(brief("Inverses", change)));
    send(&state, &conv, "With pizza, please").await;
    std::fs::write(log.path().join("go"), "").unwrap();

    build_in(&state, &conv, 0, "done").await;
    assert_eq!(artifacts(&state).await.len(), 1);
    let second = read("build-2", "input");
    assert!(second.contains("search_library: "), "{second}");
    assert!(
        second.contains("[STEER FROM TUTOR]: use pizza slices"),
        "{second}"
    );
    // The chat reply gets the live tools; the build behind it gets none.
    assert!(read("chat-1", "args").contains("--mcp-config"));
    for call in ["build-1", "build-2"] {
        let args = read(call, "args");
        assert!(args.contains("--strict-mcp-config"));
        assert!(!args.contains("--mcp-config"), "{args}");
        assert!(!args.contains("--allowedTools"), "{args}");
    }

    for key in [ENV_CLAUDE_BIN, ENV_CLAUDE_NO_SEATBELT, ENV_MCP_BIN] {
        std::env::remove_var(key);
    }
}
