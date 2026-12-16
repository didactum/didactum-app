//! A stored file opened on the Stage, and a tutor turn grounded on the page in view.

use std::sync::Arc;
use std::time::Duration;

use base64::Engine;
use didactum_desktop_lib::commands::dispatch_command;
use didactum_desktop_lib::state::{AppState, AppStateConfig};
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::mpsc;

/// An oMLX that reports every completion request body and answers "ok".
async fn omlx() -> (String, mpsc::UnboundedReceiver<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let (tx, rx) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        while let Ok((mut sock, _)) = listener.accept().await {
            let tx = tx.clone();
            tokio::spawn(async move {
                let mut request = Vec::new();
                let mut chunk = [0u8; 16 * 1024];
                loop {
                    let n = sock.read(&mut chunk).await.unwrap_or(0);
                    request.extend_from_slice(&chunk[..n]);
                    let text = String::from_utf8_lossy(&request);
                    let complete = text.split_once("\r\n\r\n").is_some_and(|(head, body)| {
                        let length = head.lines().find_map(|l| {
                            l.to_ascii_lowercase().strip_prefix("content-length:")?.trim().parse::<usize>().ok()
                        });
                        body.len() >= length.unwrap_or(0)
                    });
                    if n == 0 || complete {
                        break;
                    }
                }
                let text = String::from_utf8_lossy(&request).into_owned();
                if !text.starts_with("POST ") {
                    let _ = sock.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await;
                    return;
                }
                let _ = tx.send(text);
                let delta = json!({"choices": [{"delta": {"content": "ok"}, "finish_reason": "stop"}]});
                let sse = format!("data: {delta}\n\ndata: [DONE]\n\n");
                let head = format!("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", sse.len());
                let _ = sock.write_all(format!("{head}{sse}").as_bytes()).await;
            });
        }
    });
    (url, rx)
}

#[tokio::test]
async fn a_stored_file_opens_in_pages_and_the_tutor_reads_the_page_in_view() {
    let (url, mut asked) = omlx().await;
    let dir = std::env::temp_dir().join(format!("didactum-source-{}", uuid::Uuid::new_v4().simple()));
    let state = Arc::new(
        AppState::init(AppStateConfig {
            data_dir: dir.clone(),
            extra_app_origins: Vec::new(),
            external_omlx_url: Some(url),
            external_omlx_api_key: None,
            omlx_binary_override: None,
        })
        .await
        .unwrap(),
    );
    let run = |cmd: &'static str, args: Value| {
        let state = Arc::clone(&state);
        async move { dispatch_command(&state, cmd, args).await.unwrap() }
    };
    run("update_settings", json!({ "activeModel": "mock" })).await;

    let sheet: String = (1..=130).map(|n| format!("question-{n:03}\n")).collect();
    let record = run(
        "upload_attachment",
        json!({
            "filename": "sheet.txt",
            "mimeType": "text/plain",
            "dataBase64": base64::engine::general_purpose::STANDARD.encode(sheet),
        }),
    )
    .await;

    // Exam lockdown still lets the learner read their own worksheet.
    run("kiosk_set_password", json!({ "newPassword": "correct horse" })).await;
    run("kiosk_enable", json!({})).await;

    let shown = run("open_attachment_showing", json!({ "attachmentId": record["id"] })).await;
    let pages = shown["pages"].as_array().unwrap();
    assert_eq!(pages.len(), 3);
    assert!(pages[1].as_str().unwrap().starts_with("question-061"));
    assert_eq!(shown["pageImageBase"], Value::Null);

    let conversation = run("create_conversation", json!({})).await;
    run(
        "send_chat_message",
        json!({
            "conversationId": conversation["id"],
            "content": "Help me with page 2.",
            "sourcePage": { "attachmentId": record["id"], "page": 2 },
        }),
    )
    .await;
    let request = tokio::time::timeout(Duration::from_secs(10), asked.recv()).await.unwrap().unwrap();
    assert!(request.contains("question-061") && request.contains("question-120"), "the page in view");
    assert!(!request.contains("question-060") && !request.contains("question-121"), "only that page");

    drop(state);
    let _ = std::fs::remove_dir_all(dir);
}
