//! End-to-end macOS Services selection ingest: AirDropInbox queue, size-cap truncation,
//! Library Sources persistence with sourceApp, offline flashcard drafting, and guided tutor mode.

use std::sync::Arc;
use std::time::Duration;

use didactum_desktop_lib::airdrop::{
    ServiceAction, ServiceSelectionInput, SERVICE_SELECTION_MAX_CHARS,
};
use didactum_desktop_lib::commands::dispatch_command;
use didactum_desktop_lib::state::{AppState, AppStateConfig};
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::mpsc;

async fn mock_local_engine() -> (String, mpsc::UnboundedReceiver<String>) {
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
                            l.to_ascii_lowercase()
                                .strip_prefix("content-length:")?
                                .trim()
                                .parse::<usize>()
                                .ok()
                        });
                        body.len() >= length.unwrap_or(0)
                    });
                    if n == 0 || complete {
                        break;
                    }
                }
                let text = String::from_utf8_lossy(&request).into_owned();
                if !text.starts_with("POST ") {
                    let _ = sock
                        .write_all(
                            b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                        )
                        .await;
                    return;
                }
                let _ = tx.send(text);
                let delta = json!({"choices": [{"delta": {"content": "What happens in the first step?"}, "finish_reason": "stop"}]});
                let sse = format!("data: {delta}\n\ndata: [DONE]\n\n");
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    sse.len()
                );
                let _ = sock
                    .write_all(format!("{head}{sse}").as_bytes())
                    .await;
            });
        }
    });
    (url, rx)
}

#[tokio::test]
async fn services_ingest_flashcards_flow_works_offline_and_lands_in_library_sources() {
    let dir = std::env::temp_dir().join(format!(
        "didactum-services-fc-{}",
        uuid::Uuid::new_v4().simple()
    ));
    let state = Arc::new(
        AppState::init(AppStateConfig {
            data_dir: dir.clone(),
            extra_app_origins: Vec::new(),
            external_server_url: Some("http://127.0.0.1:9".to_string()),
            external_server_api_key: None,
            local_engine_binary_override: None,
        })
        .await
        .unwrap(),
    );

    let passage = "Mitochondria are organelles that generate ATP for eukaryotic cells.\n\n\
        Oxidative phosphorylation produces ATP because protons flow down an electrochemical gradient.\n\n\
        Pyruvate oxidation links glycolysis in the cytosol to the citric acid cycle in the matrix.";

    let staged = state
        .airdrop
        .register_service_selection(
            &dir.join("service-inbox"),
            ServiceSelectionInput {
                action: ServiceAction::Flashcards,
                text: passage.to_string(),
                source_app: Some("Preview".to_string()),
            },
        )
        .expect("register service selection");

    // Cold-launch bootstrap snapshot carries pending arrival until ingested.
    let info = dispatch_command(&state, "get_app_info", json!({}))
        .await
        .unwrap();
    let pending = info["pendingArrivals"].as_array().unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0]["sourceApp"], "Preview");
    assert_eq!(pending[0]["serviceAction"], "flashcards");

    let conv = dispatch_command(&state, "create_conversation", json!({}))
        .await
        .unwrap();
    let ingested = dispatch_command(
        &state,
        "ingest_airdrop_file",
        json!({ "path": staged.path.display().to_string(), "conversationId": conv["id"] }),
    )
    .await
    .unwrap();
    assert_eq!(ingested["sourceApp"], "Preview");

    let remaining = dispatch_command(&state, "list_pending_arrivals", json!({}))
        .await
        .unwrap();
    assert!(remaining.as_array().unwrap().is_empty());

    let sources = dispatch_command(&state, "list_attachments", json!({}))
        .await
        .unwrap();
    let sources_arr = sources.as_array().unwrap();
    assert_eq!(sources_arr.len(), 1);
    assert_eq!(sources_arr[0]["id"], ingested["id"]);
    assert_eq!(sources_arr[0]["sourceApp"], "Preview");

    // Zero-network flashcard draft creation completes locally.
    let drafted = dispatch_command(
        &state,
        "draft_flashcards_from_attachment",
        json!({ "attachmentId": ingested["id"] }),
    )
    .await
    .unwrap();
    assert!(drafted["cardCount"].as_u64().unwrap() >= 3);
    let explainer_id = drafted["explainerId"].as_str().unwrap();
    let detail = dispatch_command(&state, "get_explainer", json!({ "idOrSlug": explainer_id }))
        .await
        .unwrap();
    assert_eq!(detail["kind"], "flashcards");
    assert!(detail["flashcards"].as_array().unwrap().len() >= 3);

    state.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn services_ingest_ask_flow_truncates_oversized_text_and_guides_without_answer() {
    let (url, mut asked) = mock_local_engine().await;
    let dir = std::env::temp_dir().join(format!(
        "didactum-services-ask-{}",
        uuid::Uuid::new_v4().simple()
    ));
    let state = Arc::new(
        AppState::init(AppStateConfig {
            data_dir: dir.clone(),
            extra_app_origins: Vec::new(),
            external_server_url: Some(url),
            external_server_api_key: None,
            local_engine_binary_override: None,
        })
        .await
        .unwrap(),
    );
    dispatch_command(&state, "update_settings", json!({ "activeModel": "mock" }))
        .await
        .unwrap();

    let oversized = format!(
        "Solve 2x + 6 = 14 step by step.\n\n{}",
        "momentum ".repeat(4200)
    );
    let total_chars = oversized.chars().count();
    assert!(total_chars > SERVICE_SELECTION_MAX_CHARS);

    let staged = state
        .airdrop
        .register_service_selection(
            &dir.join("service-inbox"),
            ServiceSelectionInput {
                action: ServiceAction::Ask,
                text: oversized,
                source_app: Some("Safari".to_string()),
            },
        )
        .expect("register oversized ask selection");

    let conv = dispatch_command(&state, "create_conversation", json!({}))
        .await
        .unwrap();
    let ingested = dispatch_command(
        &state,
        "ingest_airdrop_file",
        json!({ "path": staged.path.display().to_string(), "conversationId": conv["id"] }),
    )
    .await
    .unwrap();
    let extracted = ingested["extractedText"].as_str().unwrap();
    let kept = staged.kept_chars.unwrap();
    assert!(extracted.contains(&format!("kept {kept} of {total_chars} characters")));
    assert_eq!(ingested["sourceApp"], "Safari");

    dispatch_command(
        &state,
        "send_chat_message",
        json!({
            "conversationId": conv["id"],
            "content": "Guide me through this passage from Safari step by step.",
            "attachmentIds": [ingested["id"]],
            "serviceGuided": true,
        }),
    )
    .await
    .unwrap();

    let request = tokio::time::timeout(Duration::from_secs(10), asked.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(
        request.contains("NEVER hand over the exact problem answer"),
        "guided study directive must be sent to tutor"
    );
    assert!(
        request.contains("never hand over the exact problem answer directly"),
        "system prompt problem-guiding rule must be present"
    );

    let _ = Value::Null;
    state.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}
