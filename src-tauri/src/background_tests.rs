//! The three background callers against a scripted local engine.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tutor::CancelToken;

use super::YieldSignal;
use crate::cast::CastSnapshot;
use crate::cast_sight::{analyze_via_local_engine, CastRecap, SightAnalysisRequest, SightAnalyzeError, SightFeedback, SightVerdict};
use crate::state::{ActiveTurn, AppState, AppStateConfig};

#[derive(Debug, PartialEq)]
enum Seen {
    Asked,
    /// The client hung up on a call the server had not answered.
    Dropped,
}

/// A local engine that answers completions with `reply`, or holds them open while it is `None`.
async fn local_engine(reply: Option<&str>) -> (String, Arc<Mutex<Option<String>>>, mpsc::UnboundedReceiver<Seen>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let reply = Arc::new(Mutex::new(reply.map(str::to_string)));
    let (tx, rx) = mpsc::unbounded_channel();
    let script = Arc::clone(&reply);
    tokio::spawn(async move {
        while let Ok((mut sock, _)) = listener.accept().await {
            let (script, tx) = (Arc::clone(&script), tx.clone());
            tokio::spawn(async move {
                let mut buf = vec![0u8; 64 * 1024];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                if !buf[..n].starts_with(b"POST ") {
                    let _ = sock.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await;
                    return;
                }
                let _ = tx.send(Seen::Asked);
                let answer = script.lock().unwrap().clone();
                let Some(answer) = answer else {
                    while sock.read(&mut buf).await.is_ok_and(|n| n > 0) {}
                    let _ = tx.send(Seen::Dropped);
                    return;
                };
                let delta = serde_json::json!({"choices": [{"delta": {"content": answer}, "finish_reason": "stop"}]});
                let sse = format!("data: {delta}\n\ndata: [DONE]\n\n");
                let head = format!("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", sse.len());
                let _ = sock.write_all(format!("{head}{sse}").as_bytes()).await;
            });
        }
    });
    (url, reply, rx)
}

async fn state_for(url: &str) -> (Arc<AppState>, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!("didactum-background-{}", uuid::Uuid::new_v4().simple()));
    std::fs::create_dir_all(&dir).unwrap();
    let state = AppState::init(AppStateConfig {
        data_dir: dir.clone(),
        extra_app_origins: Vec::new(),
        external_server_url: Some(url.to_string()),
        external_server_api_key: None,
        local_engine_binary_override: None,
    })
    .await
    .expect("init state");
    let state = Arc::new(state);
    crate::commands::dispatch_command(&state, "update_settings", serde_json::json!({ "activeModel": "mock" }))
        .await
        .expect("set model");
    (state, dir)
}

async fn next(seen: &mut mpsc::UnboundedReceiver<Seen>) -> Seen {
    tokio::time::timeout(Duration::from_secs(5), seen.recv()).await.expect("mock local engine saw nothing").unwrap()
}

fn sight(state: &Arc<AppState>, url: &str) -> impl std::future::Future<Output = Result<SightVerdict, SightAnalyzeError>> {
    let request = SightAnalysisRequest {
        snapshot: CastSnapshot {
            id: "snap".into(),
            seq: 1,
            captured_at: 1,
            device_name: "iPad".into(),
            mime_type: "image/jpeg".into(),
            width: None,
            height: None,
            size_bytes: 4,
            dhash: 0,
            change_score: 40,
            tile_max_delta: 80,
            ocr_text: None,
            path: "/unused.jpg".into(),
        },
        image_bytes: vec![0xFF, 0xD8, 0xFF, 0xD9],
        ocr_text: Some("y = x^2".into()),
        timeline: Vec::new(),
        recent_utterances: Vec::new(),
        language: "English".into(),
    };
    let call = analyze_via_local_engine(url.into(), String::new(), "mock".into(), request, CancelToken::new(), YieldSignal::tutor_turns(state));
    async { call.await.map(|out| out.verdict) }
}

fn recap() -> CastRecap {
    let note = SightFeedback {
        snapshot_id: "snap".into(),
        seq: 1,
        captured_at: 1,
        analyzed_at: 1,
        device_name: "iPad".into(),
        verdict: SightVerdict::OnTrack,
        headline: "Parabola".into(),
        feedback: "The vertex sits at the origin.".into(),
        observation: "Graphing y = x^2.".into(),
        suggested_prompt: None,
        topic: Some("Parabolas".into()),
        wrong_belief: None,
    };
    CastRecap { device_name: "iPad".into(), snapshots: Vec::new(), notes: vec![note], utterances: Vec::new(), misconceptions: Vec::new() }
}

fn has_card(state: &AppState, front: &str) -> bool {
    let db = state.db();
    let lessons = db.list_explainers(&Default::default()).unwrap();
    lessons.iter().any(|l| db.get_explainer(&l.id).unwrap().flashcards.iter().any(|c| c.front == front))
}

async fn wait_for_card(state: &AppState, front: &str) {
    for _ in 0..100 {
        if has_card(state, front) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("no card {front:?}");
}

#[tokio::test]
async fn a_tutor_turn_drops_every_background_call_and_the_recap_is_retried() {
    let (url, script, mut seen) = local_engine(None).await;
    let (state, dir) = state_for(&url).await;
    let turn = CancelToken::new();
    let prompt = Duration::from_secs(3);

    let call = tokio::spawn(sight(&state, &url));
    assert_eq!(next(&mut seen).await, Seen::Asked);
    state.register_turn("chat", ActiveTurn::new("t", turn.clone()));
    let out = tokio::time::timeout(prompt, call).await.expect("sight yields").unwrap();
    assert!(matches!(out, Err(SightAnalyzeError::Cancelled)), "{out:?}");
    assert_eq!(next(&mut seen).await, Seen::Dropped);
    state.finish_turn("chat", &turn);

    let steward = Arc::clone(&state);
    let call = tokio::spawn(async move { crate::steward::model_cards(&steward, "Motion", &["velocity".into()], "text").await });
    assert_eq!(next(&mut seen).await, Seen::Asked);
    state.register_turn("chat", ActiveTurn::new("t", turn.clone()));
    assert!(tokio::time::timeout(prompt, call).await.expect("steward yields").unwrap().is_empty());
    assert_eq!(next(&mut seen).await, Seen::Dropped);
    state.finish_turn("chat", &turn);

    crate::cast_lesson::save_recap(&state, &recap()).expect("save recap");
    assert_eq!(next(&mut seen).await, Seen::Asked);
    state.register_turn("chat", ActiveTurn::new("t", turn.clone()));
    assert_eq!(next(&mut seen).await, Seen::Dropped);
    *script.lock().unwrap() = Some(r#"{"summary":"Parabolas.","cards":[{"front":"Vertex?","back":"Origin"}]}"#.into());
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(seen.try_recv().is_err(), "the recap waits for the turn to end");
    state.finish_turn("chat", &turn);
    wait_for_card(&state, "Vertex?").await;

    state.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn fenced_and_thinking_replies_become_study_artifacts_in_all_three_callers() {
    let reply = "<think>maybe {\"cards\":[]}</think>Here you go:\n```json\n{\"verdict\":\"on_track\",\"feedback\":\"Good.\",\"summary\":\"Parabolas.\",\"cards\":[{\"front\":\"Vertex?\",\"back\":\"Origin\"}]}\n```\nEnjoy {this}.";
    let (url, _script, _seen) = local_engine(Some(reply)).await;
    let (state, dir) = state_for(&url).await;

    assert_eq!(sight(&state, &url).await.unwrap(), SightVerdict::OnTrack);
    let cards = crate::steward::model_cards(&state, "Motion", &["velocity".into()], "text").await;
    assert_eq!(cards.len(), 1, "{cards:?}");
    crate::cast_lesson::save_recap(&state, &recap()).expect("save recap");
    wait_for_card(&state, "Vertex?").await;

    state.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}
