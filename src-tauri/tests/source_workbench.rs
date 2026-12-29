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

/// A local engine that reports every completion request body and answers "ok".
async fn local_engine() -> (String, mpsc::UnboundedReceiver<String>) {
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
    let (url, mut asked) = local_engine().await;
    let dir = std::env::temp_dir().join(format!("didactum-source-{}", uuid::Uuid::new_v4().simple()));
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

fn two_page_pdf() -> Vec<u8> {
    let stream = |text: &str| format!("BT /F1 18 Tf 72 720 Td ({text}) Tj ET\n");
    let (a, b) = (stream("first-page"), stream("second-page"));
    let objects = [
        "1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n".to_string(),
        "2 0 obj\n<< /Type /Pages /Kids [3 0 R 6 0 R] /Count 2 >>\nendobj\n".to_string(),
        "3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 5 0 R >> >> /Contents 4 0 R >>\nendobj\n".to_string(),
        format!("4 0 obj\n<< /Length {} >>\nstream\n{a}endstream\nendobj\n", a.len()),
        "5 0 obj\n<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>\nendobj\n".to_string(),
        "6 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 5 0 R >> >> /Contents 7 0 R >>\nendobj\n".to_string(),
        format!("7 0 obj\n<< /Length {} >>\nstream\n{b}endstream\nendobj\n", b.len()),
    ];
    let mut pdf = b"%PDF-1.4\n".to_vec();
    let mut offsets = Vec::new();
    for object in &objects {
        offsets.push(pdf.len());
        pdf.extend_from_slice(object.as_bytes());
    }
    let xref = pdf.len();
    pdf.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes());
    for offset in offsets {
        pdf.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    pdf.extend_from_slice(
        format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", objects.len() + 1).as_bytes(),
    );
    pdf
}

async fn http_status(origin: &str, path: &str) -> String {
    let host = origin.trim_start_matches("http://");
    let mut sock = tokio::net::TcpStream::connect(host).await.unwrap();
    let request = format!("GET {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n");
    sock.write_all(request.as_bytes()).await.unwrap();
    let mut reply = Vec::new();
    sock.read_to_end(&mut reply).await.unwrap();
    String::from_utf8_lossy(&reply[..reply.len().min(40)]).into_owned()
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn a_pdf_is_parsed_once_however_it_is_opened_flipped_and_asked_about() {
    use std::sync::atomic::Ordering::Relaxed;
    let (url, mut asked) = local_engine().await;
    let dir = std::env::temp_dir().join(format!("didactum-source-{}", uuid::Uuid::new_v4().simple()));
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
    let run = |cmd: &'static str, args: Value| {
        let state = Arc::clone(&state);
        async move { dispatch_command(&state, cmd, args).await.unwrap() }
    };
    run("update_settings", json!({ "activeModel": "mock" })).await;
    let before = tutor::PDF_EXTRACTIONS.load(Relaxed);
    let record = run(
        "upload_attachment",
        json!({
            "filename": "two.pdf",
            "mimeType": "application/pdf",
            "dataBase64": base64::engine::general_purpose::STANDARD.encode(two_page_pdf()),
        }),
    )
    .await;
    assert_eq!(tutor::PDF_EXTRACTIONS.load(Relaxed), before + 1, "storing reads the PDF once");

    for _ in 0..2 {
        let shown = run("open_attachment_showing", json!({ "attachmentId": record["id"] })).await;
        assert!(shown["pages"][1].as_str().unwrap().contains("second-page"));
        let base = shown["pageImageBase"].as_str().unwrap().to_string();
        let (origin, path) = base.split_at(base.find("/a/").unwrap());
        for page in [1, 2, 1] {
            assert!(http_status(origin, &format!("{path}{page}")).await.contains(" 200 "));
        }
    }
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
    assert!(request.contains("second-page"));
    assert_eq!(tutor::PDF_EXTRACTIONS.load(Relaxed), before + 1, "open, flip and ask parse nothing again");

    drop(state);
    let _ = std::fs::remove_dir_all(dir);
}

/// A 2x2 24-bit BMP: a format AirDrop takes, with no extension or MIME type to go by.
fn tiny_bmp() -> Vec<u8> {
    let mut bmp = b"BM".to_vec();
    for field in [70u32, 0, 54, 40, 2, 2] {
        bmp.extend_from_slice(&field.to_le_bytes());
    }
    bmp.extend_from_slice(&[1, 0, 24, 0]);
    for field in [0u32, 16, 2835, 2835, 0, 0] {
        bmp.extend_from_slice(&field.to_le_bytes());
    }
    bmp.extend_from_slice(&[0, 0, 255, 0, 255, 0, 0, 0, 255, 0, 0, 255, 255, 255, 0, 0]);
    bmp
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn an_image_is_studied_and_cast_whatever_its_container() {
    let dir = std::env::temp_dir().join(format!("didactum-source-{}", uuid::Uuid::new_v4().simple()));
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
    let record = dispatch_command(
        &state,
        "upload_attachment",
        json!({ "filename": "scan", "dataBase64": base64::engine::general_purpose::STANDARD.encode(tiny_bmp()) }),
    )
    .await
    .expect("an image without an extension uploads");
    let shown = dispatch_command(&state, "open_attachment_showing", json!({ "attachmentId": record["id"] }))
        .await
        .unwrap();
    assert_eq!(shown["kind"], "image");

    state.cast.ingest_frame("iPad", Some("image/bmp"), tiny_bmp()).expect("a BMP frame is cast");
    assert_eq!(state.cast.latest_frame().expect("live frame").mime_type, "image/jpeg");

    drop(state);
    let _ = std::fs::remove_dir_all(dir);
}

/// 1x1 transparent PNG data URI for testing ink attachments.
const TINY_PNG_DATA_URI: &str = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNkYAAAAAYAAjCB0C8AAAAASUVORK5CYII=";

#[tokio::test]
async fn source_work_is_profile_scoped_attaches_ink_and_links_bidirectionally() {
    let (url, mut asked) = local_engine().await;
    let dir = std::env::temp_dir().join(format!("didactum-source-work-{}", uuid::Uuid::new_v4().simple()));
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
    let run = |cmd: &'static str, args: Value| {
        let state = Arc::clone(&state);
        async move { dispatch_command(&state, cmd, args).await.unwrap() }
    };
    run("update_settings", json!({ "activeModel": "mock" })).await;

    let sheet: String = (1..=130).map(|n| format!("problem-{n:03}\n")).collect();
    let record = run(
        "upload_attachment",
        json!({
            "filename": "calculus.txt",
            "mimeType": "text/plain",
            "dataBase64": base64::engine::general_purpose::STANDARD.encode(sheet),
        }),
    )
    .await;
    let att_id = record["id"].as_str().unwrap().to_string();

    // Save per-profile notes, ink strokes, lastPage, and zoom.
    let saved = run(
        "save_source_work",
        json!({
            "attachmentId": att_id,
            "lastPage": 2,
            "zoom": 1.3,
            "page": 2,
            "notes": "u = x^2",
            "inkStrokes": [[[10, 12], [24, 30]]],
        }),
    )
    .await;
    assert_eq!(saved["lastPage"], 2);
    assert_eq!(saved["zoom"], 1.3);
    assert_eq!(saved["pages"][0]["notes"], "u = x^2");

    // Reopening the attachment returns the persisted work.
    let shown = run("open_attachment_showing", json!({ "attachmentId": att_id })).await;
    assert_eq!(shown["work"]["lastPage"], 2);
    assert_eq!(shown["work"]["pages"][0]["inkStrokes"][0][1], json!([24.0, 30.0]));

    // Switching to another learner profile isolates source work and attachments completely.
    let p2 = run("profiles_create", json!({ "name": "Leo", "color": "#22c55e" })).await;
    let p2_id = p2["profile"]["id"].as_str().unwrap().to_string();
    run("profiles_switch", json!({ "id": p2_id })).await;
    assert!(dispatch_command(&state, "get_source_work", json!({ "attachmentId": att_id })).await.is_err());

    // Switching back restores Profile 1's source work intact.
    run("profiles_switch", json!({ "id": "default" })).await;
    let back = run("get_source_work", json!({ "attachmentId": att_id })).await;
    assert_eq!(back["pages"][0]["notes"], "u = x^2");

    // Sending Check my step attaches ink alongside sourcePage.
    let conversation = run("create_conversation", json!({})).await;
    run(
        "send_chat_message",
        json!({
            "conversationId": conversation["id"],
            "content": "Check my step on page 2.",
            "sourcePage": { "attachmentId": att_id, "page": 2 },
            "ink": TINY_PNG_DATA_URI,
        }),
    )
    .await;
    let request = tokio::time::timeout(Duration::from_secs(10), asked.recv()).await.unwrap().unwrap();
    assert!(request.contains("problem-061"), "page in view must reach tutor");
    assert!(request.contains(TINY_PNG_DATA_URI), "ink image must reach vision tutor alongside sourcePage");

    // Drafting flashcards or linking an explainer creates bidirectional links.
    let drafted = run(
        "draft_flashcards_from_attachment",
        json!({ "attachmentId": att_id, "page": 2 }),
    )
    .await;
    let explainer_id = drafted["explainerId"].as_str().unwrap();

    let work = run("get_source_work", json!({ "attachmentId": att_id })).await;
    assert_eq!(work["lessons"].as_array().unwrap().len(), 1);
    assert_eq!(work["lessons"][0]["explainerId"], explainer_id);
    assert_eq!(work["lessons"][0]["page"], 2);

    let showing = run("open_explainer_showing", json!({ "idOrSlug": explainer_id })).await;
    assert_eq!(showing["sources"].as_array().unwrap().len(), 1);
    assert_eq!(showing["sources"][0]["attachmentId"], att_id);
    assert_eq!(showing["sources"][0]["page"], 2);

    state.shutdown().await;
    let _ = std::fs::remove_dir_all(dir);
}
