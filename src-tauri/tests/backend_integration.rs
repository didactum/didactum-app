use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::Engine as _;
use didactum_desktop_lib::commands::dispatch_command;
use didactum_desktop_lib::headless::HeadlessServer;
use didactum_desktop_lib::state::{ActiveTurn, AppEvent, AppState, AppStateConfig};
use protocol::TutorStreamEvent;
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Notify;
use tokio::time::timeout;

struct TestDir(PathBuf);

impl TestDir {
    fn new(prefix: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "didactum-u5a-{prefix}-{}",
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

fn crc32(data: &[u8]) -> u32 {
    let mut crc: u32 = 0xFFFF_FFFF;
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

fn adler32(data: &[u8]) -> u32 {
    let mut a: u32 = 1;
    let mut b: u32 = 0;
    for &byte in data {
        a = (a + u32::from(byte)) % 65521;
        b = (b + a) % 65521;
    }
    (b << 16) | a
}

fn push_png_chunk(out: &mut Vec<u8>, chunk_type: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    let start = out.len();
    out.extend_from_slice(chunk_type);
    out.extend_from_slice(data);
    let crc = crc32(&out[start..]);
    out.extend_from_slice(&crc.to_be_bytes());
}

fn make_valid_png_2x2() -> Vec<u8> {
    let mut png = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&2u32.to_be_bytes());
    ihdr.extend_from_slice(&2u32.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
    push_png_chunk(&mut png, b"IHDR", &ihdr);

    let raw: Vec<u8> = vec![
        0, 21, 37, 31, 255, 247, 209, 108, 255,
        0, 245, 241, 232, 255, 107, 79, 55, 255,
    ];
    let mut zlib = vec![0x78, 0x01, 0x01];
    let len = raw.len() as u16;
    zlib.extend_from_slice(&len.to_le_bytes());
    zlib.extend_from_slice(&(!len).to_le_bytes());
    zlib.extend_from_slice(&raw);
    zlib.extend_from_slice(&adler32(&raw).to_be_bytes());
    push_png_chunk(&mut png, b"IDAT", &zlib);
    push_png_chunk(&mut png, b"IEND", &[]);
    png
}

fn make_minimal_pdf(text: &str) -> Vec<u8> {
    let escaped = text
        .replace('\\', "\\\\")
        .replace('(', "\\(")
        .replace(')', "\\)");
    let stream_body = format!("BT /F1 18 Tf 72 720 Td ({escaped}) Tj ET\n");
    let objects = [
        "1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n".to_string(),
        "2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n".to_string(),
        "3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 5 0 R >> >> /Contents 4 0 R >>\nendobj\n".to_string(),
        format!(
            "4 0 obj\n<< /Length {} >>\nstream\n{}endstream\nendobj\n",
            stream_body.len(),
            stream_body
        ),
        "5 0 obj\n<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>\nendobj\n".to_string(),
    ];

    let mut pdf = b"%PDF-1.4\n".to_vec();
    let mut offsets = vec![0usize];
    for obj in &objects {
        offsets.push(pdf.len());
        pdf.extend_from_slice(obj.as_bytes());
    }
    let xref_offset = pdf.len();
    pdf.extend_from_slice(format!("xref\n0 {}\n", objects.len() + 1).as_bytes());
    pdf.extend_from_slice(b"0000000000 65535 f \n");
    for off in offsets.iter().skip(1) {
        pdf.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
    }
    pdf.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{}\n%%EOF\n",
            objects.len() + 1,
            xref_offset
        )
        .as_bytes(),
    );
    pdf
}

async fn read_http_request(stream: &mut TcpStream) -> (String, String, Vec<u8>) {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    let head_end = loop {
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos;
        }
        let n = stream.read(&mut tmp).await.expect("read req");
        assert!(n > 0, "unexpected EOF reading request");
        buf.extend_from_slice(&tmp[..n]);
    };
    let head = String::from_utf8_lossy(&buf[..head_end]).into_owned();
    let mut body = buf[head_end + 4..].to_vec();
    let first = head.lines().next().unwrap_or("");
    let mut parts = first.split_whitespace();
    let method = parts.next().unwrap_or("").to_string();
    let path = parts.next().unwrap_or("").to_string();

    let content_len = head
        .lines()
        .find_map(|line| {
            let (k, v) = line.split_once(':')?;
            k.eq_ignore_ascii_case("content-length")
                .then(|| v.trim().parse::<usize>().ok())
                .flatten()
        })
        .unwrap_or(0);

    while body.len() < content_len {
        let n = stream.read(&mut tmp).await.expect("read req body");
        if n == 0 {
            break;
        }
        body.extend_from_slice(&tmp[..n]);
    }
    body.truncate(content_len);
    (method, path, body)
}

async fn http_call(
    host_port: &str,
    method: &str,
    path: &str,
    body: Option<&[u8]>,
) -> (u16, String, Vec<u8>) {
    let mut stream = TcpStream::connect(host_port).await.expect("connect");
    let body_bytes = body.unwrap_or(&[]);
    let mut req = format!(
        "{method} {path} HTTP/1.1\r\nHost: {host_port}\r\nConnection: close\r\nContent-Length: {}\r\n",
        body_bytes.len()
    );
    if body.is_some() {
        req.push_str("Content-Type: application/json\r\n");
    }
    req.push_str("\r\n");
    stream.write_all(req.as_bytes()).await.unwrap();
    if !body_bytes.is_empty() {
        stream.write_all(body_bytes).await.unwrap();
    }
    stream.flush().await.unwrap();

    let mut resp = Vec::new();
    stream.read_to_end(&mut resp).await.unwrap();
    let sep = resp
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .expect("HTTP response separator");
    let head = String::from_utf8_lossy(&resp[..sep]).into_owned();
    let status: u16 = head
        .lines()
        .next()
        .unwrap()
        .split_whitespace()
        .nth(1)
        .unwrap()
        .parse()
        .unwrap();
    (status, head, resp[sep + 4..].to_vec())
}

fn sse_chunk(payload: &Value) -> String {
    format!("data: {}\n\n", serde_json::to_string(payload).unwrap())
}

async fn spawn_mock_local_engine() -> (String, Arc<Mutex<Vec<Value>>>) {
    spawn_mock_local_engine_serving("inkling-mock").await
}

async fn spawn_mock_local_engine_serving(model_id: &'static str) -> (String, Arc<Mutex<Vec<Value>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let recorded = Arc::new(Mutex::new(Vec::<Value>::new()));
    let recorded_clone = Arc::clone(&recorded);
    let turn_counter = Arc::new(AtomicUsize::new(0));

    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let rec = Arc::clone(&recorded_clone);
            let turns = Arc::clone(&turn_counter);
            tokio::spawn(async move {
                let (method, path, body) = read_http_request(&mut stream).await;
                if method == "GET" && path == "/health" {
                    let payload = r#"{"status":"ok"}"#;
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
                        payload.len()
                    );
                    let _ = stream.write_all(resp.as_bytes()).await;
                    return;
                }
                if method == "GET" && path == "/v1/models/status" {
                    let payload = format!(r#"{{"models":[{{"id":"{model_id}","loaded":true}}]}}"#);
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
                        payload.len()
                    );
                    let _ = stream.write_all(resp.as_bytes()).await;
                    return;
                }
                if method == "POST" && path == "/v1/chat/completions" {
                    let parsed: Value = serde_json::from_slice(&body).unwrap_or(json!({}));
                    rec.lock().unwrap().push(parsed);
                    let turn = turns.fetch_add(1, Ordering::SeqCst);

                    let sse_body = if turn == 0 {
                        let plan_args = json!({
                            "goal": "Understand Fourier harmonic synthesis",
                            "steps": [
                                { "purpose": "explain", "kind": "explainer", "title": "Fourier Harmonic Synthesis" },
                                { "purpose": "practise", "kind": "quiz", "title": "Fourier Mastery Quiz" },
                                { "purpose": "keep", "kind": "flashcards", "title": "Fourier Recall Deck" }
                            ]
                        })
                        .to_string();

                        let explainer_args = json!({
                            "kind": "explainer",
                            "step": 1,
                            "title": "Fourier Harmonic Synthesis",
                            "slug": "fourier-harmonic-synthesis",
                            "difficulty": "intermediate",
                            "summary": "Build periodic waveforms interactively from sinusoidal harmonics.",
                            "subject": "Mathematics",
                            "topic": "Fourier Analysis",
                            "tags": ["fourier", "harmonics"],
                            "html": "<!doctype html><html><head><title>Fourier</title></head><body><h1>Fourier Harmonic Synthesis</h1><p>Superposition of orthogonal sine harmonics.</p><didactum-lab type=\"nodes\"></didactum-lab></body></html>",
                            "version_note": "Initial lesson"
                        })
                        .to_string();

                        let flashcards_args = json!({
                            "kind": "flashcards",
                            "title": "Fourier Recall Deck",
                            "slug": "fourier-recall-deck",
                            "subject": "Mathematics",
                            "topic": "Fourier Analysis",
                            "tags": ["fourier", "cards"],
                            "cards": [
                                {
                                    "front": "What is the Gibbs phenomenon overshoot?",
                                    "back": "Roughly 9% overshoot near jump discontinuities.",
                                    "hint": "Think about partial sums at a step edge."
                                },
                                {
                                    "front": "State Parseval's theorem qualitatively.",
                                    "back": "Total signal energy in time equals total spectral energy in frequency."
                                }
                            ]
                        })
                        .to_string();

                        let organize_args = json!({
                            "explainer_id": "fourier-harmonic-synthesis",
                            "subject": "AP Physics",
                            "topic": "waves",
                            "tags": ["fourier", "harmonics", "dsp"],
                            "pinned": true
                        })
                        .to_string();

                        let mut out = String::new();
                        out.push_str(&sse_chunk(&json!({
                            "choices": [{"delta": {"reasoning_content": "Planning explainer, quiz, flashcards, and taxonomy."}}]
                        })));
                        for (idx, (id, name, args)) in [
                            ("call_1", "plan", plan_args),
                            ("call_2", "make", explainer_args),
                            ("call_3", "make", flashcards_args),
                            ("call_4", "organize_library", organize_args),
                        ]
                        .into_iter()
                        .enumerate()
                        {
                            out.push_str(&sse_chunk(&json!({
                                "choices": [{
                                    "delta": {
                                        "tool_calls": [{
                                            "index": idx,
                                            "id": id,
                                            "type": "function",
                                            "function": { "name": name, "arguments": args }
                                        }]
                                    }
                                }]
                            })));
                        }
                        out.push_str(&sse_chunk(&json!({
                            "choices": [{"delta": {}, "finish_reason": "tool_calls"}]
                        })));
                        out.push_str("data: [DONE]\n\n");
                        out
                    } else {
                        let mut out = String::new();
                        out.push_str(&sse_chunk(&json!({
                            "choices": [{"delta": {"content": "Created your Fourier lesson, mastery quiz, and SM-2 flashcard deck."}}]
                        })));
                        out.push_str(&sse_chunk(&json!({
                            "choices": [{"delta": {}, "finish_reason": "stop"}]
                        })));
                        out.push_str("data: [DONE]\n\n");
                        out
                    };

                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{sse_body}",
                        sse_body.len()
                    );
                    let _ = stream.write_all(resp.as_bytes()).await;
                }
            });
        }
    });

    (format!("http://127.0.0.1:{}", addr.port()), recorded)
}

#[tokio::test]
async fn full_command_dispatcher_and_tutor_round_trip() {
    let dir = TestDir::new("roundtrip");
    let (mock_url, recorded_reqs) = spawn_mock_local_engine().await;

    let state = Arc::new(
        AppState::init(AppStateConfig {
            data_dir: dir.path().to_path_buf(),
            extra_app_origins: Vec::new(),
            external_server_url: Some(mock_url),
            external_server_api_key: Some("test-key".to_string()),
            local_engine_binary_override: None,
        })
        .await
        .expect("init AppState"),
    );

    // 1. get_app_info + settings
    let info = dispatch_command(&state, "get_app_info", json!({}))
        .await
        .expect("get_app_info");
    assert!(info["contentOrigin"]
        .as_str()
        .unwrap()
        .starts_with("http://127.0.0.1:"));
    assert_eq!(info["theme"], "light");
    assert_eq!(info["localEngineStatus"]["running"], true);
    // The Studio mounts from this reply; a missing field sends it back to one call each.
    for field in ["settings", "subjects", "conversations", "castStatus", "foundSlugs"] {
        assert!(!info[field].is_null(), "get_app_info lost {field}");
    }
    assert!(info["appOrigins"]
        .as_array()
        .unwrap()
        .iter()
        .any(|o| o == "tauri://localhost"));

    let updated_settings = dispatch_command(
        &state,
        "update_settings",
        json!({ "theme": "dark", "onboardingCompleted": true }),
    )
    .await
    .expect("update_settings");
    assert_eq!(updated_settings["theme"], "dark");
    assert_eq!(updated_settings["onboardingCompleted"], true);

    // 2. create_conversation + upload_attachment (PDF + PNG)
    let conv = dispatch_command(&state, "create_conversation", json!({}))
        .await
        .expect("create_conversation");
    let conv_id = conv["id"].as_str().unwrap().to_string();
    assert_eq!(conv["title"], "New Study Session");

    let pdf_bytes = make_minimal_pdf(
        "Laplace Transform Resonant Poles and Fourier Spectrum lecture handout notes for study",
    );
    let pdf_att = dispatch_command(
        &state,
        "upload_attachment",
        json!({
            "conversationId": conv_id,
            "filename": "lecture_handout.pdf",
            "mimeType": "application/pdf",
            "dataBase64": base64::engine::general_purpose::STANDARD.encode(&pdf_bytes),
        }),
    )
    .await
    .expect("upload PDF attachment");
    let pdf_att_id = pdf_att["id"].as_str().unwrap().to_string();
    #[cfg(target_os = "macos")]
    assert!(
        pdf_att["extractedText"]
            .as_str()
            .unwrap_or("")
            .contains("Resonant Poles"),
        "expected PDFKit extracted text, got: {pdf_att}"
    );

    let png_bytes = make_valid_png_2x2();
    let png_att = dispatch_command(
        &state,
        "upload_attachment",
        json!({
            "conversationId": conv_id,
            "filename": "waveform.png",
            "mimeType": "image/png",
            "dataBase64": base64::engine::general_purpose::STANDARD.encode(&png_bytes),
        }),
    )
    .await
    .expect("upload PNG attachment");
    let png_att_id = png_att["id"].as_str().unwrap().to_string();
    {
        let cache = state.vision_cache.lock().unwrap();
        let cached = cache.get(&png_att_id).expect("PNG cached for VLM");
        assert!(cached[0].starts_with("data:image/jpeg;base64,"));
    }

    // 3. send_chat_message -> streams tool calls + Done after assistant message is persisted
    let starter_detail = dispatch_command(
        &state,
        "get_explainer",
        json!({ "idOrSlug": db::FLAGSHIP_STARTER_SLUG }),
    )
    .await
    .expect("flagship starter");
    let starter_id = starter_detail["id"].as_str().unwrap().to_string();

    let mut events_rx = state.event_tx.subscribe();
    let send_res = dispatch_command(
        &state,
        "send_chat_message",
        json!({
            "conversationId": conv_id,
            "content": "Teach me Fourier harmonic synthesis from my lecture handout",
            "attachmentIds": [pdf_att_id, png_att_id],
            "activeExplainerId": starter_id,
        }),
    )
    .await
    .expect("send_chat_message");
    assert_eq!(send_res["userMessage"]["attachments"].as_array().unwrap().len(), 2);

    let mut saw_library_changed = false;
    let mut saw_text_delta = false;
    let mut done_message_id = None;
    timeout(Duration::from_secs(10), async {
        loop {
            match events_rx.recv().await.expect("broadcast event") {
                AppEvent::LibraryChanged(_) => saw_library_changed = true,
                AppEvent::TutorEvent(TutorStreamEvent::TextDelta { .. }, _) => saw_text_delta = true,
                AppEvent::TutorEvent(TutorStreamEvent::Done { message_id, .. }, _) => {
                    done_message_id = Some(message_id);
                    break;
                }
                AppEvent::TutorEvent(TutorStreamEvent::Error { message, .. }, _) => {
                    panic!("unexpected tutor error: {message}");
                }
                _ => {}
            }
        }
    })
    .await
    .expect("timed out waiting for TutorStreamEvent::Done");

    assert!(saw_library_changed);
    assert!(saw_text_delta);
    let done_id = done_message_id.expect("Done message_id");

    // Verify assistant message was persisted BEFORE Done fired, and conversation was auto-titled
    let messages = dispatch_command(&state, "list_messages", json!({ "conversationId": conv_id }))
        .await
        .expect("list_messages");
    let msgs = messages.as_array().unwrap();
    assert_eq!(msgs.len(), 2);
    assert_eq!(msgs[1]["id"], done_id);
    assert_eq!(msgs[1]["role"], "assistant");
    assert_eq!(msgs[1]["toolCalls"].as_array().unwrap().len(), 4);
    assert!(msgs[1]["toolCalls"]
        .as_array()
        .unwrap()
        .iter()
        .all(|tc| tc["ok"] == true));

    let convs = dispatch_command(&state, "list_conversations", json!({}))
        .await
        .expect("list_conversations");
    assert_ne!(convs[0]["title"], "New Study Session");

    // Verify conversation trail captured Opened (B1a), Made (B1b), and message attachment (B1c).
    let trail_val = dispatch_command(
        &state,
        "list_conversation_trail",
        json!({ "conversationId": conv_id }),
    )
    .await
    .expect("list_conversation_trail");
    let trail = trail_val.as_array().expect("trail array");
    assert_eq!(trail.len(), 3, "expected opened starter + 2 made artifacts in trail: {trail_val}");
    assert_eq!(trail[0]["origin"], "opened");
    assert_eq!(trail[0]["explainerId"], starter_id);
    assert!(trail[0]["messageId"].is_null());
    let made_entries: Vec<&Value> = trail.iter().filter(|e| e["origin"] == "made").collect();
    assert_eq!(made_entries.len(), 2);
    assert!(
        made_entries.iter().all(|e| e["messageId"] == done_id),
        "all made trail entries must be attached to the saved assistant message: {trail_val}"
    );
    assert!(made_entries.iter().any(|e| e["slug"] == "fourier-harmonic-synthesis"));
    assert!(made_entries.iter().any(|e| e["slug"] == "fourier-recall-deck"));

    // Verify multimodal PNG image_url + PDF extracted text reached mock local engine
    {
        let reqs = recorded_reqs.lock().unwrap();
        assert_eq!(reqs.len(), 2);
        let first_req_str = serde_json::to_string(&reqs[0]).unwrap();
        assert!(first_req_str.contains("data:image/jpeg;base64,"));
        #[cfg(target_os = "macos")]
        assert!(first_req_str.contains("Resonant Poles"));
        let tool_msgs: Vec<&Value> = reqs[1]["messages"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|m| m["role"] == "tool")
            .collect();
        assert_eq!(tool_msgs.len(), 4);
        for tm in tool_msgs {
            let parsed_tool_res: Value =
                serde_json::from_str(tm["content"].as_str().unwrap()).unwrap();
            assert_eq!(parsed_tool_res["ok"], true, "tool result failed: {parsed_tool_res}");
        }
    }

    // 4. open_explainer_showing -> real loopback HTTP 200 with strict CSP + window.__DIDACTUM__
    let showing = dispatch_command(
        &state,
        "open_explainer_showing",
        json!({ "idOrSlug": "fourier-harmonic-synthesis" }),
    )
    .await
    .expect("open_explainer_showing");
    let showing_url = showing["url"].as_str().unwrap();
    let explainer_id = showing["explainer"]["id"].as_str().unwrap().to_string();
    // The tutor said "AP Physics" / "waves": the host filed it under the syllabus' spelling.
    assert_eq!(showing["explainer"]["subjectName"], "Physics");
    assert_eq!(showing["explainer"]["topicName"], "Optics & Waves");
    assert_eq!(showing["explainer"]["pinned"], true);

    let stripped = showing_url.strip_prefix("http://").unwrap();
    let (host_port, req_path) = stripped.split_once('/').unwrap();
    let (status, head, body) = http_call(host_port, "GET", &format!("/{req_path}"), None).await;
    assert_eq!(status, 200);
    let head_lower = head.to_ascii_lowercase();
    assert!(head_lower.contains("connect-src 'none'"), "CSP headers: {head}");
    assert!(head_lower.contains("frame-src 'none'"), "CSP headers: {head}");
    let body_str = String::from_utf8(body).unwrap();
    assert!(body_str.contains("window.__DIDACTUM__="));
    assert!(body_str.contains("Fourier Harmonic Synthesis"));

    // 5. explainer_action: quiz_submit + flashcard_rate + step_complete + ask_tutor
    {
        let host = didactum_desktop_lib::tutor_host::AppTutorHost::new(Arc::clone(&state));
        let mut turn = tutor::TurnMade::new();
        let quiz_out = tutor::execute_make(
            &host,
            &json!({
                "kind": "quiz",
                "title": "Fourier Mastery Quiz",
                "slug": "fourier-mastery-quiz",
                "summary": "Check understanding of Fourier harmonics.",
                "difficulty": "intermediate",
                "subject": "Mathematics",
                "topic": "Fourier Analysis",
                "tags": ["fourier", "quiz"],
                "questions": [
                    {
                        "prompt": "Which harmonics compose a symmetric square wave?",
                        "choices": ["Odd harmonics only", "Even harmonics only"],
                        "correct_index": 0,
                        "explanation": "Odd symmetry cancels even harmonic coefficients.",
                        "concept": "square-wave-symmetry"
                    },
                    {
                        "prompt": "What decays as 1/n in a square wave series?",
                        "choices": ["Harmonic amplitude", "Fundamental period"],
                        "correct_index": 0,
                        "explanation": "The nth odd harmonic amplitude scales as 4/(pi*n).",
                        "concept": "amplitude-decay"
                    }
                ]
            }),
            protocol::locale::DEFAULT_LOCALE,
            None,
            &mut turn,
        )
        .await;
        assert!(quiz_out.record.ok, "make quiz failed: {}", quiz_out.compact_json);
    }
    let quiz_res = dispatch_command(
        &state,
        "explainer_action",
        json!({
            "explainerId": "fourier-mastery-quiz",
            "name": "quiz_submit",
            "payload": {
                "correctCount": 1,
                "totalCount": 2,
                "missedConcepts": ["amplitude-decay"]
            }
        }),
    )
    .await
    .expect("quiz_submit");
    assert_eq!(quiz_res["ok"], true);
    assert!((quiz_res["result"]["attempt"]["score"].as_f64().unwrap() - 0.5).abs() < 1e-6);

    let quiz_detail = dispatch_command(
        &state,
        "get_explainer",
        json!({ "idOrSlug": "fourier-mastery-quiz" }),
    )
    .await
    .expect("get quiz");
    assert_eq!(quiz_detail["recentQuizzes"].as_array().unwrap().len(), 1);
    assert!((quiz_detail["masteryScore"].as_f64().unwrap() - 0.5).abs() < 1e-6);

    let due_before = dispatch_command(&state, "list_due_flashcards", json!({}))
        .await
        .expect("list_due_flashcards");
    // Two Fourier cards plus the 24 bundled starter cards every new learner begins with.
    assert_eq!(due_before.as_array().unwrap().len(), 2 + 24);
    let card_id = due_before
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["front"].as_str().is_some_and(|f| f.contains("Gibbs") || f.contains("Parseval")))
        .expect("a Fourier card is due")["id"]
        .as_str()
        .unwrap()
        .to_string();

    let rate_res = dispatch_command(
        &state,
        "explainer_action",
        json!({
            "explainerId": "fourier-recall-deck",
            "name": "flashcard_rate",
            "payload": { "cardId": card_id, "rating": "good" }
        }),
    )
    .await
    .expect("flashcard_rate");
    assert_eq!(rate_res["ok"], true);
    assert_eq!(rate_res["result"]["card"]["repetitions"], 1);
    assert_eq!(rate_res["result"]["card"]["intervalDays"], 1);

    let due_after = dispatch_command(&state, "list_due_flashcards", json!({}))
        .await
        .expect("list_due_flashcards after rating");
    assert_eq!(due_after.as_array().unwrap().len(), 1 + 24);

    let step_res = dispatch_command(
        &state,
        "explainer_action",
        json!({
            "explainerId": explainer_id,
            "name": "step_complete",
            "payload": { "step": 2, "total": 4 }
        }),
    )
    .await
    .expect("step_complete");
    assert_eq!(step_res["result"]["store"]["last_completed_step"], "2");

    let ask_res = dispatch_command(
        &state,
        "explainer_action",
        json!({
            "explainerId": explainer_id,
            "name": "ask_tutor",
            "payload": { "prompt": "Why does Gibbs overshoot stay at 9%?" }
        }),
    )
    .await
    .expect("ask_tutor");
    assert_eq!(ask_res["result"]["forwarded"], true);

    // 6. search_library finds explainer, flashcard, and PDF attachment text
    let exp_hits = dispatch_command(
        &state,
        "search_library",
        json!({ "query": { "q": "Harmonic", "scope": "explainers" } }),
    )
    .await
    .expect("search explainers");
    assert!(exp_hits
        .as_array()
        .unwrap()
        .iter()
        .any(|h| h["slug"] == "fourier-harmonic-synthesis"));

    let card_hits = dispatch_command(
        &state,
        "search_library",
        json!({ "query": { "q": "Gibbs", "scope": "flashcards" } }),
    )
    .await
    .expect("search flashcards");
    assert!(!card_hits.as_array().unwrap().is_empty());

    #[cfg(target_os = "macos")]
    {
        let att_hits = dispatch_command(
            &state,
            "search_library",
            json!({ "query": { "q": "Resonant", "scope": "attachments" } }),
        )
        .await
        .expect("search attachments");
        assert!(att_hits
            .as_array()
            .unwrap()
            .iter()
            .any(|h| h["title"] == "lecture_handout.pdf"));
    }

    // 7. export_explainer_html produces clean self-contained offline HTML
    let exported = dispatch_command(
        &state,
        "export_explainer_html",
        json!({ "explainerId": explainer_id }),
    )
    .await
    .expect("export_explainer_html");
    assert_eq!(exported["filename"], "fourier-harmonic-synthesis.html");
    let html = exported["html"].as_str().unwrap();
    assert!(html.contains("window.__DIDACTUM__"));
    assert!(html.contains("<style data-didactum-kit>"));
    assert!(html.contains("<script data-didactum-offline>"));
    assert!(html.contains("<script data-didactum-kit>"));
    assert!(!html.contains("http://127.0.0.1"));
    assert!(html.contains("data-didactum-lazy=\"labs\""), "lab pages export with their bundle");

    // 7.5. patch_explainer updates active showing to v2 & link_concepts populates concept graph
    {
        use didactum_desktop_lib::tutor_host::AppTutorHost;
        use tutor::{LinkConceptsRequest, PatchExplainerRequest, TutorHost};

        let host = AppTutorHost::new(Arc::clone(&state));
        let patched = host
            .patch_explainer(PatchExplainerRequest {
                explainer_id: explainer_id.clone(),
                title: None,
                summary: None,
                difficulty: None,
                tags: None,
                html: "<!doctype html><html><head><title>Fourier v2</title></head><body><h1>Fourier v2 Interactive</h1></body></html>".to_string(),
                version_note: "Added v2 interactive section".to_string(),
            })
            .await
            .expect("patch_explainer");
        assert_eq!(patched.version, 2);

        let token = showing["token"].as_str().unwrap();
        let v2_path = format!("/s/{token}/v/2/");
        let (st_v2, _, body_v2) = http_call(host_port, "GET", &v2_path, None).await;
        assert_eq!(st_v2, 200);
        assert!(String::from_utf8_lossy(&body_v2).contains("Fourier v2 Interactive"));

        host.link_concepts(LinkConceptsRequest {
            source_id: "fourier-harmonic-synthesis".to_string(),
            target_id: "fourier-mastery-quiz".to_string(),
            relation: protocol::LinkRelation::NextStep,
        })
        .await
        .expect("link_concepts");

        let graph = dispatch_command(&state, "list_concept_graph", json!({}))
            .await
            .expect("list_concept_graph");
        assert!(!graph["edges"].as_array().unwrap().is_empty());
    }

    // 8. delete_explainer revokes active showings
    let del = dispatch_command(
        &state,
        "delete_explainer",
        json!({ "explainerId": explainer_id }),
    )
    .await
    .expect("delete_explainer");
    assert_eq!(del["ok"], true);
    let (revoked_status, _, _) = http_call(host_port, "GET", &format!("/{req_path}"), None).await;
    assert_eq!(revoked_status, 404);

    state.shutdown().await;
}

#[tokio::test]
async fn headless_server_commands_sse_and_static_spa() {
    let dir = TestDir::new("headless");
    let web_dist = dir.path().join("web_dist");
    std::fs::create_dir_all(&web_dist).unwrap();
    std::fs::write(
        web_dist.join("index.html"),
        "<!doctype html><html><body>Didactum App Shell</body></html>",
    )
    .unwrap();
    std::fs::write(web_dist.join("app.js"), "console.log('didactum');").unwrap();

    let server = HeadlessServer::spawn(
        "127.0.0.1:0",
        web_dist,
        AppStateConfig {
            data_dir: dir.path().join("data"),
            extra_app_origins: Vec::new(),
            external_server_url: None,
            external_server_api_key: None,
            local_engine_binary_override: None,
        },
    )
    .await
    .expect("spawn HeadlessServer");

    let host_port = server.addr().to_string();
    let expected_origin = server.url().to_string();

    // 1. Static files + SPA fallback
    let (st_root, hd_root, body_root) = http_call(&host_port, "GET", "/", None).await;
    assert_eq!(st_root, 200);
    assert!(hd_root.to_ascii_lowercase().contains("text/html"));
    assert!(String::from_utf8_lossy(&body_root).contains("Didactum App Shell"));

    let (st_spa, _, body_spa) = http_call(&host_port, "GET", "/library/physics", None).await;
    assert_eq!(st_spa, 200);
    assert!(String::from_utf8_lossy(&body_spa).contains("Didactum App Shell"));

    let (st_js, hd_js, _) = http_call(&host_port, "GET", "/app.js", None).await;
    assert_eq!(st_js, 200);
    assert!(hd_js.to_ascii_lowercase().contains("javascript"));

    // 2. POST /api/cmd/get_app_info includes the headless server's own origin in appOrigins
    let (st_info, _, body_info) =
        http_call(&host_port, "POST", "/api/cmd/get_app_info", Some(b"{}")).await;
    assert_eq!(st_info, 200);
    let info: Value = serde_json::from_slice(&body_info).unwrap();
    assert!(info["appOrigins"]
        .as_array()
        .unwrap()
        .iter()
        .any(|o| o == &expected_origin));

    // 3. Unknown command returns 404 ApiError
    let (st_err, _, body_err) =
        http_call(&host_port, "POST", "/api/cmd/no_such_command", Some(b"{}")).await;
    assert_eq!(st_err, 404);
    let err_val: Value = serde_json::from_slice(&body_err).unwrap();
    assert_eq!(err_val["code"], "not_found");

    // 4. GET /api/events streams live SSE frames on mutations
    let mut sse_stream = TcpStream::connect(&host_port).await.unwrap();
    let sse_req = format!(
        "GET /api/events HTTP/1.1\r\nHost: {host_port}\r\nAccept: text/event-stream\r\n\r\n"
    );
    sse_stream.write_all(sse_req.as_bytes()).await.unwrap();
    sse_stream.flush().await.unwrap();

    // Read initial headers + `: connected` frame
    let mut initial_buf = vec![0u8; 1024];
    let n = timeout(Duration::from_secs(3), sse_stream.read(&mut initial_buf))
        .await
        .expect("SSE connect timeout")
        .unwrap();
    let initial_text = String::from_utf8_lossy(&initial_buf[..n]);
    assert!(initial_text.contains("text/event-stream"));

    // Trigger a library mutation via HTTP command
    let (st_sub, _, _) = http_call(
        &host_port,
        "POST",
        "/api/cmd/upsert_subject",
        Some(br#"{"name":"Thermodynamics"}"#),
    )
    .await;
    assert_eq!(st_sub, 200);

    let mut event_buf = Vec::new();
    let mut chunk = [0u8; 1024];
    timeout(Duration::from_secs(3), async {
        loop {
            let n = sse_stream.read(&mut chunk).await.unwrap();
            assert!(n > 0);
            event_buf.extend_from_slice(&chunk[..n]);
            let text = String::from_utf8_lossy(&event_buf);
            if text.contains("event: didactum:library-changed") {
                break;
            }
        }
    })
    .await
    .expect("SSE didactum:library-changed event");

    drop(sse_stream);
    server.shutdown().await;
}

#[tokio::test]
async fn stop_chat_generation_cancels_inflight_turn() {
    let dir = TestDir::new("cancel");
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let release = Arc::new(Notify::new());
    let release_srv = Arc::clone(&release);

    tokio::spawn(async move {
        let Ok((mut stream, _)) = listener.accept().await else {
            return;
        };
        let _ = read_http_request(&mut stream).await;
        let head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n";
        let _ = stream.write_all(head.as_bytes()).await;
        let first = sse_chunk(&json!({
            "choices": [{"delta": {"content": "Starting long derivation..."}}]
        }));
        let frame = format!("{:x}\r\n{first}\r\n", first.len());
        let _ = stream.write_all(frame.as_bytes()).await;
        let _ = stream.flush().await;
        // Hold stream open until test finishes or cancels.
        release_srv.notified().await;
    });

    let state = Arc::new(
        AppState::init(AppStateConfig {
            data_dir: dir.path().to_path_buf(),
            extra_app_origins: Vec::new(),
            external_server_url: Some(format!("http://127.0.0.1:{}", addr.port())),
            external_server_api_key: None,
            local_engine_binary_override: None,
        })
        .await
        .unwrap(),
    );

    // This mock never lists a loaded model, so the stored choice is what the turn runs on.
    dispatch_command(&state, "update_settings", json!({ "activeModel": "inkling-mock" }))
        .await
        .unwrap();
    let conv = dispatch_command(&state, "create_conversation", json!({}))
        .await
        .unwrap();
    let conv_id = conv["id"].as_str().unwrap().to_string();

    let mut rx = state.event_tx.subscribe();
    dispatch_command(
        &state,
        "send_chat_message",
        json!({ "conversationId": conv_id, "content": "Derive Maxwell equations" }),
    )
    .await
    .unwrap();

    // Wait for first streamed token before cancelling
    timeout(Duration::from_secs(5), async {
        loop {
            if let Ok(AppEvent::TutorEvent(TutorStreamEvent::TextDelta { .. }, _)) = rx.recv().await {
                break;
            }
        }
    })
    .await
    .expect("first delta");

    let stop_res = dispatch_command(
        &state,
        "stop_chat_generation",
        json!({ "conversationId": conv_id }),
    )
    .await
    .unwrap();
    assert_eq!(stop_res["stopped"], true);

    timeout(Duration::from_secs(5), async {
        loop {
            if let Ok(AppEvent::TutorEvent(TutorStreamEvent::Error { message, .. }, _)) = rx.recv().await {
                assert!(message.to_ascii_lowercase().contains("cancel"), "{message}");
                break;
            }
        }
    })
    .await
    .expect("cancelled error event");

    let saved = call(&state, "list_messages", json!({ "conversationId": conv_id })).await;
    assert_eq!(saved[1]["content"], "Starting long derivation...", "{saved}");

    release.notify_waiters();
    state.shutdown().await;
}

/// The model server dies mid-answer: what the learner read and what the tutor did stay.
#[tokio::test]
async fn a_failed_turn_keeps_the_partial_reply_and_finished_tool_calls() {
    let dir = TestDir::new("partial");
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let call = sse_chunk(&json!({"choices":[{"delta":{"content":"Checking your library.","tool_calls":[{
            "index":0,"id":"c1","type":"function",
            "function":{"name":"search_library","arguments":"{\"query\":\"waves\"}"}}]},
            "finish_reason":"tool_calls"}]}));
        let mut replies = [
            format!("{call}data: [DONE]\n\n"),
            sse_chunk(&json!({"choices":[{"delta":{"content":"Resonance happens when"}}]})),
        ]
        .into_iter();
        while let Ok((mut stream, _)) = listener.accept().await {
            let (_, path, _) = read_http_request(&mut stream).await;
            let body = if path == "/v1/chat/completions" { replies.next() } else { None };
            let status = if body.is_some() { "200 OK" } else { "404 Not Found" };
            let body = body.unwrap_or_default();
            let resp = format!(
                "HTTP/1.1 {status}\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n{body}"
            );
            let _ = stream.write_all(resp.as_bytes()).await;
        }
    });
    let state = init_state(&dir, Some(url)).await;
    call(&state, "update_settings", json!({ "activeModel": "inkling-mock" })).await;
    let conv = call(&state, "create_conversation", json!({})).await;
    let conv_id = conv["id"].as_str().unwrap().to_string();

    let mut rx = state.event_tx.subscribe();
    call(
        &state,
        "send_chat_message",
        json!({ "conversationId": conv_id, "content": "Explain resonance" }),
    )
    .await;
    timeout(Duration::from_secs(10), async {
        loop {
            if let Ok(AppEvent::TutorEvent(TutorStreamEvent::Error { .. }, _)) = rx.recv().await {
                break;
            }
        }
    })
    .await
    .expect("turn ends in an error");

    // Saved by the time the error reaches the app.
    let saved = call(&state, "list_messages", json!({ "conversationId": conv_id })).await;
    assert_eq!(saved[1]["role"], "assistant", "{saved}");
    assert_eq!(saved[1]["content"], "Checking your library.\n\nResonance happens when");
    assert_eq!(saved[1]["toolCalls"][0]["name"], "search_library");
    state.shutdown().await;
}

/// HTTP 507 mid-turn: the other loaded model makes room and the learner still gets an answer.
#[tokio::test]
async fn out_of_memory_unloads_the_other_model_and_answers() {
    let dir = TestDir::new("oom");
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let paths = Arc::new(Mutex::new(Vec::<String>::new()));
    let sink = Arc::clone(&paths);
    tokio::spawn(async move {
        let answer = sse_chunk(&json!({"choices":[{"delta":{"content":"Room made."},"finish_reason":"stop"}]}));
        let mut replies = [("507 Insufficient Storage", String::new()), ("200 OK", format!("{answer}data: [DONE]\n\n"))]
            .into_iter();
        while let Ok((mut stream, _)) = listener.accept().await {
            let (_, path, _) = read_http_request(&mut stream).await;
            sink.lock().unwrap().push(path.clone());
            let (status, body) = match path.as_str() {
                "/v1/chat/completions" => replies.next().expect("one resend only"),
                "/v1/models/status" => (
                    "200 OK",
                    r#"{"models":[{"id":"inkling-mock","loaded":true},{"id":"sight-7b","loaded":true}]}"#.to_string(),
                ),
                _ => ("200 OK", r#"{"status":"ok"}"#.to_string()),
            };
            let resp = format!(
                "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(resp.as_bytes()).await;
        }
    });
    let state = init_state(&dir, Some(url)).await;
    call(&state, "update_settings", json!({ "activeModel": "inkling-mock" })).await;
    let conv = call(&state, "create_conversation", json!({})).await;
    let conv_id = conv["id"].as_str().unwrap().to_string();

    let mut rx = state.event_tx.subscribe();
    call(&state, "send_chat_message", json!({ "conversationId": conv_id, "content": "Hi" })).await;
    timeout(Duration::from_secs(10), async {
        loop {
            match rx.recv().await {
                Ok(AppEvent::TutorEvent(TutorStreamEvent::Done { .. }, _)) => break,
                Ok(AppEvent::TutorEvent(TutorStreamEvent::Error { message, .. }, _)) => panic!("{message}"),
                _ => {}
            }
        }
    })
    .await
    .expect("turn finishes");

    let unloads: Vec<String> = paths.lock().unwrap().iter().filter(|p| p.ends_with("/unload")).cloned().collect();
    assert_eq!(unloads, ["/v1/models/sight-7b/unload"]);
    state.shutdown().await;
}

async fn init_state(dir: &TestDir, local_engine_url: Option<String>) -> Arc<AppState> {
    Arc::new(
        AppState::init(AppStateConfig {
            data_dir: dir.path().to_path_buf(),
            extra_app_origins: Vec::new(),
            external_server_url: local_engine_url,
            external_server_api_key: None,
            local_engine_binary_override: None,
        })
        .await
        .expect("init AppState"),
    )
}

#[tokio::test]
async fn kiosk_ipc_locks_and_unlocks_with_the_educator_password() {
    let dir = TestDir::new("kiosk-ipc");
    let state = init_state(&dir, None).await;

    let fresh = dispatch_command(&state, "kiosk_status", json!({})).await.unwrap();
    assert_eq!(fresh["active"], false);
    assert_eq!(fresh["hasPassword"], false);

    // No password yet: locking must refuse rather than trap the learner in with no way out.
    let refused = dispatch_command(&state, "kiosk_enable", json!({})).await.unwrap_err();
    assert!(refused.to_string().contains("password"), "{refused}");

    let made = dispatch_command(&state, "kiosk_set_password", json!({ "newPassword": "chalk-board" }))
        .await
        .unwrap();
    let code = made["recoveryCode"].as_str().unwrap();
    assert!(code.starts_with("DIDACTUM-"), "{code}");
    assert_eq!(made["status"]["hasPassword"], true);

    let locked = dispatch_command(&state, "kiosk_enable", json!({ "password": "chalk-board" }))
        .await
        .unwrap();
    assert_eq!(locked["status"]["active"], true);
    assert!(locked.get("recoveryCode").is_none(), "the code is shown once, at creation");

    let info = dispatch_command(&state, "get_app_info", json!({})).await.unwrap();
    assert_eq!(info["kioskStatus"]["active"], true);
    assert_eq!(info["learnerProfile"]["configured"], false);

    dispatch_command(&state, "kiosk_disable", json!({ "secret": "wrong-guess" }))
        .await
        .unwrap_err();
    assert!(state.kiosk.is_active(), "a wrong secret must leave the lock on");

    // `password` is accepted as an alias of `secret`.
    let open = dispatch_command(&state, "kiosk_disable", json!({ "password": "chalk-board" }))
        .await
        .unwrap();
    assert_eq!(open["active"], false);
    assert!(!state.kiosk.is_active());

    // Auto-enter is only changed by someone who knows the password.
    dispatch_command(&state, "kiosk_set_auto_enter", json!({ "password": "nope", "autoEnter": true }))
        .await
        .unwrap_err();
    let auto = dispatch_command(
        &state,
        "kiosk_set_auto_enter",
        json!({ "password": "chalk-board", "autoEnter": true }),
    )
    .await
    .unwrap();
    assert_eq!(auto["autoEnter"], true);
    state.shutdown().await;
}

#[tokio::test]
async fn learner_profile_ipc_merges_persists_and_is_shared_with_the_tutor_host() {
    use didactum_desktop_lib::tutor_host::AppTutorHost;
    use tutor::{SaveLearnerProfileRequest, TutorHost};

    let dir = TestDir::new("profile-ipc");
    let state = init_state(&dir, None).await;

    let initial = dispatch_command(&state, "get_learner_profile", json!({})).await.unwrap();
    assert_eq!(initial["configured"], false);
    assert_eq!(initial["language"], "en");
    assert_eq!(state.showings.locale().code, "en");

    let updated = dispatch_command(
        &state,
        "update_learner_profile",
        json!({ "who": "  nursing   student, Dallas ", "level": "advanced", "location": null }),
    )
    .await
    .unwrap();
    assert_eq!(updated["who"], "nursing student, Dallas");
    assert_eq!(updated["level"], "advanced");
    assert_eq!(updated["location"], "unspecified", "an unset bracket keeps its value");
    assert_eq!(updated["configured"], true);

    dispatch_command(&state, "update_learner_profile", json!({ "who": 7 }))
        .await
        .unwrap_err();

    // A save from the tutor's tool lands in the same row the editor reads, and exam_date sets the active syllabus target.
    let host = AppTutorHost::new(Arc::clone(&state));
    let from_tool = host
        .save_learner_profile(SaveLearnerProfileRequest {
            language: Some("Español".to_string()),
            exam_date: Some("2026-12-26".to_string()),
            ..Default::default()
        })
        .await
        .unwrap();
    // Any name for a supported language is stored as its tag, and pages boot with it.
    assert_eq!(from_tool.language, "es");
    assert_eq!(state.showings.locale().code, "es");
    assert_eq!(from_tool.who, "nursing student, Dallas", "the tool layers over the editor's brackets");
    let readiness = dispatch_command(&state, "get_exam_readiness", json!({})).await.unwrap();
    assert!(readiness["targetDate"].as_i64().is_some());
    let outline = host.list_library_outline().await.unwrap();
    assert!(outline.syllabus.as_ref().and_then(|s| s.target_date).is_some());
    dispatch_command(&state, "syllabus_set_target_date", json!({ "targetDate": null })).await.unwrap();
    assert!(dispatch_command(&state, "get_exam_readiness", json!({})).await.unwrap().is_null());
    assert_eq!(dispatch_command(&state, "pre_exam_sprint", json!({})).await.unwrap(), json!([]));
    let seen_by_tutor = host.get_learner_profile().await.unwrap().unwrap();
    assert_eq!(seen_by_tutor, from_tool);
    let reread = dispatch_command(&state, "get_learner_profile", json!({})).await.unwrap();
    assert_eq!(reread["language"], "es");
    dispatch_command(&state, "update_learner_profile", json!({ "language": "ar" }))
        .await
        .unwrap();
    assert_eq!(state.showings.locale().dir(), "rtl");

    // A blank bracket falls back to its default instead of leaving the tutor an empty line.
    let reset = dispatch_command(&state, "update_learner_profile", json!({ "who": "   " }))
        .await
        .unwrap();
    assert_eq!(reset["who"], "a learner");
    state.shutdown().await;
}

#[tokio::test]
async fn local_engine_ipc_names_the_served_model_and_never_updates_the_engine_itself() {
    let dir = TestDir::new("local-engine-ipc");
    let (mock_url, _recorded) = spawn_mock_local_engine_serving("Qwen4-35B-A3B-oQ4e-mtp").await;
    let state = init_state(&dir, Some(mock_url)).await;

    let status = dispatch_command(&state, "local_engine_status", json!({})).await.unwrap();
    assert_eq!(status["running"], true);
    assert_eq!(status["loadedModels"][0], "Qwen4-35B-A3B-oQ4e-mtp");

    let models = dispatch_command(&state, "local_engine_models", json!({})).await.unwrap();
    let served = models
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["id"] == "Qwen4-35B-A3B-oQ4e-mtp")
        .expect("the served model is listed");
    assert_eq!(served["family"], "qwen4");
    assert_eq!(served["installed"], true);

    // A stored choice the server no longer serves must not shadow the live model.
    dispatch_command(&state, "update_settings", json!({ "activeModel": "gone-model" }))
        .await
        .unwrap();
    let settings = dispatch_command(&state, "get_settings", json!({})).await.unwrap();
    assert_eq!(settings["activeModel"], "Qwen4-35B-A3B-oQ4e-mtp");

    // The engine is replaced only by an app update.
    let update = dispatch_command(&state, "local_engine_check_update", json!({})).await.unwrap();
    assert_eq!(update["updateAvailable"], false);
    let err = dispatch_command(&state, "local_engine_update", json!({})).await.unwrap_err();
    assert!(err.to_string().contains("updates with Didactum"), "{err}");
    state.shutdown().await;
}

/// Live QA: a file AirDropped while the tutor is mid-lesson used to be missed. The watcher runs
/// on its own task with no lock shared with the turn, so arrivals are announced (and can be
/// ingested) while a generation is still streaming.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn airdrop_arrivals_are_announced_and_ingested_while_a_lesson_is_generating() {
    use didactum_desktop_lib::airdrop::AirDropConfig;

    let dir = TestDir::new("airdrop");
    let downloads = dir.path().join("Downloads");
    std::fs::create_dir_all(&downloads).unwrap();
    std::fs::write(downloads.join("already-here.pdf"), make_minimal_pdf("old")).unwrap();

    // A local engine that streams one token and then never finishes: the turn stays in flight.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let release = Arc::new(Notify::new());
    let release_srv = Arc::clone(&release);
    tokio::spawn(async move {
        let Ok((mut stream, _)) = listener.accept().await else { return };
        let _ = read_http_request(&mut stream).await;
        let head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n";
        let _ = stream.write_all(head.as_bytes()).await;
        let first = sse_chunk(&json!({ "choices": [{ "delta": { "content": "Building the lesson..." } }] }));
        let _ = stream.write_all(format!("{:x}\r\n{first}\r\n", first.len()).as_bytes()).await;
        let _ = stream.flush().await;
        release_srv.notified().await;
    });

    let state = init_state(&dir, Some(format!("http://127.0.0.1:{}", addr.port()))).await;
    dispatch_command(&state, "update_settings", json!({ "activeModel": "inkling-mock" }))
        .await
        .unwrap();
    let conv = dispatch_command(&state, "create_conversation", json!({})).await.unwrap();
    let conv_id = conv["id"].as_str().unwrap().to_string();

    let mut rx = state.event_tx.subscribe();
    state.start_airdrop_watcher(AirDropConfig {
        interval: Duration::from_millis(250),
        ..AirDropConfig::new(&downloads)
    });
    dispatch_command(
        &state,
        "send_chat_message",
        json!({ "conversationId": conv_id, "content": "Teach me photosynthesis" }),
    )
    .await
    .unwrap();
    timeout(Duration::from_secs(5), async {
        loop {
            if let Ok(AppEvent::TutorEvent(TutorStreamEvent::TextDelta { .. }, _)) = rx.recv().await {
                break;
            }
        }
    })
    .await
    .expect("the lesson is streaming");

    let heic: &[u8] = include_bytes!("../../crates/tutor/tests/fixtures/tiny.heic");
    let arrivals: [(&str, Vec<u8>); 4] = [
        ("leaf.png", make_valid_png_2x2()),
        ("chapter.pdf", make_minimal_pdf("Chlorophyll absorbs red and blue light strongly")),
        ("notes.docx", docx_with_text("Stomata open in daylight")),
        ("IMG_0042.HEIC", heic.to_vec()),
    ];
    // Partial, hidden and lying files land too; none may be announced.
    std::fs::write(downloads.join("big.pdf.download"), b"%PDF-1.4 partial").unwrap();
    std::fs::write(downloads.join("movie.heic.part"), heic).unwrap();
    std::fs::write(downloads.join(".secret.pdf"), make_minimal_pdf("hidden")).unwrap();
    std::fs::write(downloads.join("fake.pdf"), b"MZ this is not a pdf").unwrap();

    let mut announced = Vec::new();
    for (name, bytes) in &arrivals {
        std::fs::write(downloads.join(name), bytes).unwrap();
        let event = timeout(Duration::from_secs(2), async {
            loop {
                if let Ok(AppEvent::AirDropReceived { filename, path, kind, size_bytes, .. }) = rx.recv().await {
                    break (filename, path, kind, size_bytes);
                }
            }
        })
        .await
        .unwrap_or_else(|_| panic!("{name} was not announced within 2 s of landing"));
        assert_eq!(event.0, *name);
        assert_eq!(event.3, bytes.len() as u64);
        announced.push(event);
    }
    assert!(
        state.active_turns.lock().unwrap().contains_key(&conv_id),
        "the lesson was still generating the whole time"
    );
    let kinds: Vec<&str> = announced.iter().map(|e| e.2.as_str()).collect();
    assert_eq!(kinds, ["image", "pdf", "docx", "image"]);

    // Nothing else is announced: not the pre-existing file, not the partial/hidden/fake ones.
    tokio::time::sleep(Duration::from_millis(900)).await;
    while let Ok(ev) = rx.try_recv() {
        if let AppEvent::AirDropReceived { filename, .. } = ev {
            panic!("unexpected announcement of {filename}");
        }
    }

    // Ingest the Word file mid-generation, straight from disk.
    let docx_path = &announced[2].1;
    let record = timeout(
        Duration::from_secs(5),
        dispatch_command(
            &state,
            "ingest_airdrop_file",
            json!({ "path": docx_path, "conversationId": conv_id }),
        ),
    )
    .await
    .expect("ingest is not blocked by the running turn")
    .expect("ingest succeeds");
    assert_eq!(record["filename"], "notes.docx");
    assert!(record["extractedText"].as_str().unwrap().contains("Stomata open in daylight"));

    // Only announced files can be read this way.
    let refused = dispatch_command(
        &state,
        "ingest_airdrop_file",
        json!({ "path": downloads.join("already-here.pdf") }),
    )
    .await
    .unwrap_err();
    assert_eq!(refused.code, protocol::ErrorCode::Forbidden);

    release.notify_waiters();
    state.shutdown().await;
}

/// A one-paragraph `.docx`, stored (uncompressed) so the fixture needs no zip crate.
fn docx_with_text(text: &str) -> Vec<u8> {
    let xml = format!(
        r#"<w:document xmlns:w="w"><w:body><w:p><w:r><w:t>{text}</w:t></w:r></w:p></w:body></w:document>"#
    );
    let name = b"word/document.xml";
    let data = xml.as_bytes();
    let crc = crc32(data);
    let mut header = Vec::new();
    for v in [20u16, 0, 0, 0, 0] {
        header.extend_from_slice(&v.to_le_bytes()); // version, flags, stored, time, date
    }
    header.extend_from_slice(&crc.to_le_bytes());
    header.extend_from_slice(&(data.len() as u32).to_le_bytes());
    header.extend_from_slice(&(data.len() as u32).to_le_bytes());
    header.extend_from_slice(&(name.len() as u16).to_le_bytes());
    header.extend_from_slice(&0u16.to_le_bytes());

    let mut zip = 0x0403_4b50u32.to_le_bytes().to_vec();
    zip.extend_from_slice(&header);
    zip.extend_from_slice(name);
    zip.extend_from_slice(data);
    let cd_offset = zip.len() as u32;
    let mut central = 0x0201_4b50u32.to_le_bytes().to_vec();
    central.extend_from_slice(&20u16.to_le_bytes());
    central.extend_from_slice(&header);
    central.extend_from_slice(&[0; 10]); // comment len, disk, internal and external attrs
    central.extend_from_slice(&0u32.to_le_bytes()); // local header offset
    central.extend_from_slice(name);
    zip.extend_from_slice(&central);
    zip.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    zip.extend_from_slice(&[0; 4]);
    zip.extend_from_slice(&1u16.to_le_bytes());
    zip.extend_from_slice(&1u16.to_le_bytes());
    zip.extend_from_slice(&(central.len() as u32).to_le_bytes());
    zip.extend_from_slice(&cd_offset.to_le_bytes());
    zip.extend_from_slice(&0u16.to_le_bytes());
    zip
}

#[tokio::test]
async fn app_updates_refuse_while_kiosk_is_locked_and_honour_offline_mode() {
    let dir = TestDir::new("app-update");
    let state = init_state(&dir, None).await;

    // A healthy start leaves the stamp a pending relaunch waits for.
    assert!(dir.path().join("update_boot_ok").is_file());

    // A typo is refused before it is stored.
    let bad = dispatch_command(&state, "app_update_set_source", json!({ "source": "dist" }))
        .await
        .unwrap_err();
    assert!(bad.to_string().contains("update source"), "{bad}");

    // Offline (the default): a network source is blocked without a request being made.
    let saved = dispatch_command(
        &state,
        "app_update_set_source",
        json!({ "source": "https://updates.invalid/latest.json" }),
    )
    .await
    .unwrap();
    assert_eq!(saved["updateUrl"], "https://updates.invalid/latest.json");
    let status = dispatch_command(&state, "app_update_check", json!({})).await.unwrap();
    assert_eq!((status["state"].as_str(), status["blocked"].as_str()), (Some("blocked"), Some("offline_mode")));

    // A local folder is allowed offline; an empty one simply has no manifest.
    let folder = dir.path().join("dist");
    std::fs::create_dir_all(&folder).unwrap();
    dispatch_command(&state, "app_update_set_source", json!({ "source": folder.display().to_string() }))
        .await
        .unwrap();
    let missing = dispatch_command(&state, "app_update_check", json!({})).await.unwrap_err();
    assert!(missing.to_string().contains("no update manifest"), "{missing}");

    dispatch_command(&state, "kiosk_set_password", json!({ "newPassword": "chalk-board" }))
        .await
        .unwrap();
    dispatch_command(&state, "kiosk_enable", json!({ "password": "chalk-board" }))
        .await
        .unwrap();
    let refused = dispatch_command(&state, "app_update_apply", json!({})).await.unwrap_err();
    assert!(refused.to_string().contains("Kiosk Mode"), "{refused}");
    // Refused before anything was stopped: the app keeps serving.
    dispatch_command(&state, "get_settings", json!({})).await.unwrap();
    dispatch_command(&state, "kiosk_disable", json!({ "password": "chalk-board" }))
        .await
        .unwrap();

    // Unlocked, with nothing staged, applying is a plain refusal too.
    let nothing = dispatch_command(&state, "app_update_apply", json!({})).await.unwrap_err();
    assert!(nothing.to_string().contains("no update is ready"), "{nothing}");
}

/* ---------------- learner profiles ---------------- */

async fn write_explainer(state: &Arc<AppState>, title: &str, slug: &str) -> String {
    use didactum_desktop_lib::tutor_host::AppTutorHost;
    use protocol::{Difficulty, ExplainerKind};
    use tutor::{CreateExplainerRequest, TutorHost};

    let host = AppTutorHost::new(Arc::clone(state));
    host.create_explainer(CreateExplainerRequest {
        title: title.to_string(),
        slug: slug.to_string(),
        kind: ExplainerKind::Explainer,
        difficulty: Difficulty::Introductory,
        summary: format!("{title} in one page"),
        subject_name: None,
        topic_name: None,
        tags: Vec::new(),
        html: format!("<!doctype html><html><body><h1>{title}</h1></body></html>"),
        version_note: "first".to_string(),
    })
    .await
    .expect("create explainer")
    .explainer_id
}

async fn get(url: &str) -> u16 {
    let stripped = url.strip_prefix("http://").unwrap();
    let (host_port, path) = stripped.split_once('/').unwrap();
    http_call(host_port, "GET", &format!("/{path}"), None).await.0
}

async fn call(state: &Arc<AppState>, cmd: &str, args: Value) -> Value {
    dispatch_command(state, cmd, args)
        .await
        .unwrap_or_else(|e| panic!("{cmd} failed: {e}"))
}

async fn count(state: &Arc<AppState>, cmd: &str) -> usize {
    call(state, cmd, json!({})).await.as_array().map_or(0, Vec::len)
}

#[tokio::test]
async fn learners_are_fully_partitioned_and_switching_back_finds_everything_intact() {
    let dir = TestDir::new("profiles-partition");
    let state = init_state(&dir, None).await;
    let mut events = state.event_tx.subscribe();

    let maya = call(&state, "profiles_create", json!({ "name": "Maya", "color": "#E11D48", "switchTo": true })).await;
    let maya_id = maya["profile"]["id"].as_str().unwrap().to_string();
    assert_eq!(maya["activeProfileId"], maya_id.as_str());
    assert_eq!(maya["profile"]["color"], "#e11d48");
    let leo = call(&state, "profiles_create", json!({ "name": "Leo", "color": "#16a34a" })).await;
    let leo_id = leo["profile"]["id"].as_str().unwrap().to_string();
    assert_eq!(leo["activeProfileId"], maya_id.as_str(), "creating without switchTo stays put");
    assert_eq!(leo["profiles"].as_array().unwrap().len(), 3);

    call(&state, "create_conversation", json!({ "title": "Maya's fractions" })).await;
    write_explainer(&state, "Fractions", "fractions").await;
    call(&state, "update_settings", json!({ "theme": "dark", "skin": "modern" })).await;
    call(&state, "update_learner_profile", json!({ "language": "ar" })).await;
    call(&state, "syllabus_import_text", json!({ "name": "Maya's Year 7", "text": "Maths\n- Fractions" })).await;
    let showing = call(&state, "open_explainer_showing", json!({ "idOrSlug": "fractions" })).await;
    let maya_url = showing["url"].as_str().unwrap().to_string();
    assert_eq!(get(&maya_url).await, 200);

    let switched = call(&state, "profiles_switch", json!({ "id": leo_id })).await;
    assert_eq!(switched["activeProfileId"], leo_id.as_str());
    let announced = loop {
        match timeout(Duration::from_secs(2), events.recv()).await.unwrap().unwrap() {
            AppEvent::ProfileSwitched(p) if p.id == leo_id => break p,
            _ => {}
        }
    };
    assert_eq!(announced.name, "Leo");

    assert_eq!(count(&state, "list_conversations").await, 0);
    assert_eq!(count(&state, "list_explainers").await, 6, "a new learner starts with the bundled starters");
    assert_eq!(call(&state, "get_settings", json!({})).await["theme"], "light");
    assert_eq!(call(&state, "get_settings", json!({})).await["skin"], "classic");
    assert_eq!(state.showings.locale().code, "en", "the language is the learner's own");
    assert_eq!(call(&state, "syllabus_get_active", json!({})).await["name"], "Standard Syllabus");
    assert_eq!(get(&maya_url).await, 404, "Maya's open lesson must not be served to Leo");
    dispatch_command(&state, "get_explainer", json!({ "idOrSlug": "fractions" }))
        .await
        .unwrap_err();
    write_explainer(&state, "Volcanoes", "volcanoes").await;
    assert_eq!(count(&state, "list_explainers").await, 7);

    call(&state, "profiles_switch", json!({ "id": maya_id })).await;
    let convs = call(&state, "list_conversations", json!({})).await;
    assert_eq!(convs.as_array().unwrap().len(), 1);
    assert_eq!(convs[0]["title"], "Maya's fractions");
    let explainers = call(&state, "list_explainers", json!({})).await;
    assert_eq!(explainers.as_array().unwrap().len(), 7);
    assert!(explainers.as_array().unwrap().iter().any(|e| e["slug"] == "fractions"));
    assert!(!explainers.as_array().unwrap().iter().any(|e| e["slug"] == "volcanoes"), "Leo's lesson stays Leo's");
    assert_eq!(call(&state, "get_settings", json!({})).await["theme"], "dark");
    assert_eq!(call(&state, "get_settings", json!({})).await["skin"], "modern");
    dispatch_command(&state, "update_settings", json!({ "skin": "neon" }))
        .await
        .unwrap_err();
    assert_eq!(state.showings.locale().dir(), "rtl", "Maya's Arabic comes back with her");
    assert_eq!(call(&state, "syllabus_get_active", json!({})).await["name"], "Maya's Year 7");
    let again = call(&state, "open_explainer_showing", json!({ "idOrSlug": "fractions" })).await;
    let again_url = again["url"].as_str().unwrap();
    let stripped = again_url.strip_prefix("http://").unwrap();
    let (host_port, path) = stripped.split_once('/').unwrap();
    let (status, _headers, showing_bytes) = http_call(host_port, "GET", &format!("/{path}"), None).await;
    let showing_body = String::from_utf8_lossy(&showing_bytes);
    assert_eq!(status, 200, "same port, Maya's files again");
    assert!(showing_body.contains("\"skin\":\"modern\""), "bootstrap carries skin: {showing_body}");
    let exported = call(&state, "export_explainer_html", json!({ "idOrSlug": "fractions", "explainerId": again["explainer"]["id"] })).await;
    let exported_html = exported["html"].as_str().unwrap();
    assert!(exported_html.contains("data-theme=\"dark\""));
    assert!(exported_html.contains("data-skin=\"modern\""));

    // The registry survives a restart, active learner included.
    state.shutdown().await;
    drop(state);
    let state = init_state(&dir, None).await;
    let listed = call(&state, "profiles_list", json!({})).await;
    assert_eq!(listed["activeProfileId"], maya_id.as_str());
    assert_eq!(state.showings.locale().code, "ar");
    assert_eq!(count(&state, "list_explainers").await, 7);
    state.shutdown().await;
}

#[tokio::test]
async fn switching_learners_never_unlocks_or_resets_kiosk_mode() {
    let dir = TestDir::new("profiles-kiosk");
    let state = init_state(&dir, None).await;
    call(&state, "kiosk_set_password", json!({ "newPassword": "chalk-board" })).await;
    call(&state, "kiosk_enable", json!({ "password": "chalk-board" })).await;
    // Five wrong guesses, as the lockout records them (real guesses cost 600k PBKDF2 rounds each).
    let until = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
        + 15_000;
    state.machine_db.set_setting("kiosk_failed_attempts", &json!(5)).unwrap();
    state.machine_db.set_setting("kiosk_locked_until_ms", &json!(until)).unwrap();
    let before = call(&state, "kiosk_status", json!({})).await;
    assert_eq!(before["active"], true);
    assert_eq!(before["failedAttempts"], 5);
    assert_eq!(before["lockedUntilMs"], until);
    let hashes = |state: &Arc<AppState>| {
        ["kiosk_password_hash", "kiosk_recovery_hash"]
            .map(|key| state.machine_db.get_setting(key).unwrap())
    };
    let hashes_before = hashes(&state);
    assert!(hashes_before.iter().all(Option::is_some));

    // A learner can add and switch to a brand-new profile while locked, with no password...
    let fresh = call(&state, "profiles_create", json!({ "name": "Leo", "switchTo": true })).await;
    let fresh_id = fresh["profile"]["id"].as_str().unwrap().to_string();
    // ...and that profile brings no Kiosk state of its own.
    assert_eq!(call(&state, "kiosk_status", json!({})).await, before);
    assert!(state.kiosk.is_active());
    assert_eq!(hashes(&state), hashes_before);
    assert_eq!(state.db().get_setting("kiosk_password_hash").unwrap(), None);
    let still_locked_out = dispatch_command(&state, "kiosk_disable", json!({ "secret": "chalk-board" }))
        .await
        .unwrap_err();
    assert!(still_locked_out.to_string().contains("Too many failed attempts"), "{still_locked_out}");

    // Back again: nothing about the lock moved either way.
    call(&state, "profiles_switch", json!({ "id": "default" })).await;
    assert_eq!(call(&state, "kiosk_status", json!({})).await, before);

    // Deleting a learner's work waits for the educator.
    let refused = dispatch_command(&state, "profiles_delete", json!({ "id": fresh_id }))
        .await
        .unwrap_err();
    assert!(refused.to_string().contains("Unlock"), "{refused}");
    state.shutdown().await;
}

#[tokio::test]
async fn the_last_learner_cannot_be_deleted_and_deleting_the_active_one_switches_first() {
    let dir = TestDir::new("profiles-delete");
    let state = init_state(&dir, None).await;
    let only = call(&state, "profiles_list", json!({})).await;
    assert_eq!(only["activeProfileId"], "default");
    assert_eq!(only["profiles"][0]["name"], "Learner 1");
    let refused = dispatch_command(&state, "profiles_delete", json!({ "id": "default" }))
        .await
        .unwrap_err();
    assert!(refused.to_string().contains("last learner"), "{refused}");

    let leo = call(&state, "profiles_create", json!({ "name": "Leo", "switchTo": true })).await;
    let leo_id = leo["profile"]["id"].as_str().unwrap().to_string();
    write_explainer(&state, "Volcanoes", "volcanoes").await;
    let leo_dir = dir.path().join("profiles").join(&leo_id);
    assert!(leo_dir.join("didactum.db").exists());

    let renamed = call(&state, "profiles_rename", json!({ "id": leo_id, "name": " Leonardo ", "color": "#0ea5e9" })).await;
    assert_eq!(renamed["profile"]["name"], "Leonardo");
    dispatch_command(&state, "profiles_rename", json!({ "id": leo_id, "name": "" }))
        .await
        .unwrap_err();
    dispatch_command(&state, "profiles_switch", json!({ "id": "../machine" }))
        .await
        .unwrap_err();

    let after = call(&state, "profiles_delete", json!({ "id": leo_id })).await;
    assert_eq!(after["activeProfileId"], "default");
    assert_eq!(after["profiles"].as_array().unwrap().len(), 1);
    assert!(!leo_dir.exists(), "a deleted learner's files are gone");
    assert_eq!(count(&state, "list_explainers").await, 6);
    state.shutdown().await;
}

#[tokio::test]
async fn a_single_learner_install_upgrades_with_its_work_and_kiosk_password_intact() {
    let dir = TestDir::new("profiles-upgrade");
    // Lay out the pre-profiles install: one database and one blob store at the root.
    {
        let legacy = db::DidactumDb::open(&dir.path().join("didactum.db")).unwrap();
        let kiosk = didactum_desktop_lib::kiosk::KioskManager::new();
        kiosk.set_password(&legacy, None, "chalk-board").unwrap();
        legacy.create_conversation("Before profiles", None, None).unwrap();
        legacy.set_setting("learner_profile", &json!({ "configured": true, "who": "night-shift nurse" })).unwrap();
    }

    let state = init_state(&dir, None).await;
    let listed = call(&state, "profiles_list", json!({})).await;
    assert_eq!(listed["activeProfileId"], "default");
    let convs = call(&state, "list_conversations", json!({})).await;
    assert_eq!(convs[0]["title"], "Before profiles");
    assert_eq!(call(&state, "get_learner_profile", json!({})).await["who"], "night-shift nurse");
    assert_eq!(call(&state, "kiosk_status", json!({})).await["hasPassword"], true);
    call(&state, "kiosk_enable", json!({ "password": "chalk-board" })).await;
    assert!(state.kiosk.is_active(), "the old password still locks");
    call(&state, "kiosk_disable", json!({ "secret": "chalk-board" })).await;
    state.shutdown().await;
}

#[tokio::test]
async fn frontend_errors_are_scrubbed_capped_and_forgotten_when_sharing_stops() {
    let dir = TestDir::new("frontend-errors");
    let state = init_state(&dir, None).await;
    let home = format!("/{}/hana", ["Us", "ers"].concat());
    let args = json!({
        "category": "frontend_error",
        "summary": format!("TypeError: x is undefined at {home}/a.js?token=abc"),
        "stackFrame": "at render (index.js:10:4)",
    });
    let mut queued = Vec::new();
    for _ in 0..6 {
        queued.push(call(&state, "telemetry_report_frontend_error", args.clone()).await["queued"].clone());
    }
    assert_eq!(queued, [true, true, true, true, true, false].map(Value::from));
    assert!(dispatch_command(&state, "telemetry_report_frontend_error", json!({ "summary": " " })).await.is_err());

    let rows = state.machine_db.peek_diagnostics(10).unwrap();
    assert_eq!(rows.len(), 5);
    let report: Value = serde_json::from_str(&rows[0].payload_json).unwrap();
    assert_eq!(report["summary"], "TypeError: x is undefined at /Users/<redacted>/a.js");
    assert_eq!(report["log_lines"], json!(["at render (index.js:10:4)"]));
    assert!(report["install_id"].as_str().is_some_and(|id| id.len() == 36));

    call(&state, "update_settings", json!({ "telemetryEnabled": false })).await;
    assert_eq!(state.machine_db.diagnostics_len().unwrap(), 0, "turning sharing off drops reports");
    assert_eq!(state.machine_db.telemetry_queue_len().unwrap(), 0, "and queued events");
}

/* ---------------- silent updates ---------------- */

mod silent_updates {
    use super::*;
    use didactum_desktop_lib::commands::{apply_staged_update, resume_after_update};
    use didactum_desktop_lib::updater::{self, Trigger};
    use sha2::{Digest, Sha256};
    use std::os::unix::fs::PermissionsExt;

    fn script(path: &Path, body: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn fake_app(app: &Path, version: &str) {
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
        script(&app.join("Contents/MacOS/didactum-desktop"), "#!/bin/sh\nexit 0\n");
    }

    fn bundle_version(app: &Path) -> String {
        let plist = std::fs::read_to_string(app.join("Contents/Info.plist")).unwrap();
        let after = plist.split("CFBundleShortVersionString</key>\n<string>").nth(1).unwrap();
        after.split('<').next().unwrap().to_string()
    }

    /// A distribution folder holding `version`, as `distribute-local.mjs --dist` writes it.
    fn dist_folder(root: &Path, version: &str) -> PathBuf {
        let build = root.join("build");
        fake_app(&build.join("Didactum.app"), version);
        let dist = root.join("dist");
        std::fs::create_dir_all(&dist).unwrap();
        let archive = dist.join("Didactum.app.tar.gz");
        let status = std::process::Command::new("/usr/bin/tar")
            .env("COPYFILE_DISABLE", "1")
            .arg("-czf")
            .arg(&archive)
            .arg("-C")
            .arg(&build)
            .arg("Didactum.app")
            .status()
            .unwrap();
        assert!(status.success());
        let bytes = std::fs::read(&archive).unwrap();
        let manifest = json!({
            "version": version, "sha256": hex::encode(Sha256::digest(&bytes)), "size": bytes.len(),
            "url": "Didactum.app.tar.gz", "notes": "Faster quizzes",
        });
        std::fs::write(dist.join("latest.json"), manifest.to_string()).unwrap();
        dist
    }

    struct Staged {
        state: Arc<AppState>,
        app: PathBuf,
        exe: PathBuf,
        data: PathBuf,
    }

    /// A running `Didactum.app` with 99.0.0 verified and staged beside it. `codesign`
    /// and Launch Services are stubbed; nothing touches AppKit.
    async fn staged(dir: &TestDir) -> Staged {
        let root = dir.path().canonicalize().unwrap();
        let data = root.join("data");
        let state = Arc::new(
            AppState::init(AppStateConfig {
                data_dir: data.clone(),
                extra_app_origins: Vec::new(),
                external_server_url: None,
                external_server_api_key: None,
                local_engine_binary_override: None,
            })
            .await
            .expect("init AppState"),
        );
        script(&root.join("bin/codesign"), "#!/bin/sh\nexit 0\n");
        state.updater.set_tools(updater::Tools {
            tar: "/usr/bin/tar".into(),
            xattr: "/usr/bin/true".into(),
            codesign: root.join("bin/codesign"),
            plutil: "/usr/bin/plutil".into(),
            lsregister: "/usr/bin/true".into(),
        });
        // An unsigned folder build on an ad-hoc binary needs the local override.
        state.updater.set_trust(updater::Trust {
            allow_unsigned_local: true,
            ..updater::Trust::default()
        });
        let app = root.join("Applications/Didactum.app");
        fake_app(&app, updater::current_version());
        let exe = app.join("Contents/MacOS/didactum-desktop");
        let dist = dist_folder(&root, "99.0.0");
        let setting = format!("file://{}", dist.display());
        let ready = state.updater.check_and_stage(Some(&setting), true, &exe).await.unwrap();
        assert_eq!(ready.unwrap().version, "99.0.0");
        Staged { state, app, exe, data }
    }

    fn setting(state: &AppState, key: &str) -> Option<Value> {
        state.machine_db.get_setting(key).unwrap().filter(|v| !v.is_null())
    }

    fn update_events(state: &AppState) -> Vec<Value> {
        state
            .machine_db
            .peek_telemetry(100)
            .unwrap()
            .into_iter()
            .filter(|row| row.event_type == "app.update")
            .map(|row| serde_json::from_str(&row.payload_json).unwrap())
            .collect()
    }

    #[tokio::test]
    async fn the_public_feed_is_built_in_and_a_distribution_folder_overrides_it() {
        let dir = TestDir::new("update-feed");
        let state = init_state(&dir, None).await;
        // Offline (the default): the built-in feed is named but never fetched.
        let status = call(&state, "app_update_check", json!({})).await;
        assert_eq!(
            status["source"],
            "https://github.com/didactum/didactum-app/releases/latest/download/latest.json"
        );
        assert_eq!((status["sourceOrigin"].as_str(), status["blocked"].as_str()), (Some("default"), Some("offline_mode")));

        let folder = dir.path().join("usb");
        std::fs::create_dir_all(&folder).unwrap();
        call(&state, "app_update_set_source", json!({ "source": folder.display().to_string() })).await;
        dispatch_command(&state, "app_update_check", json!({})).await.unwrap_err();
        let status = call(&state, "app_update_status", json!({})).await;
        assert_eq!(status["sourceOrigin"], "settings");
        assert_eq!(status["source"], folder.join("latest.json").display().to_string());
        state.shutdown().await;
    }

    #[tokio::test]
    async fn a_silent_update_waits_for_the_lesson_then_relaunches_into_kiosk_mode_for_the_same_learner() {
        let dir = TestDir::new("update-kiosk");
        let Staged { state, app, exe, data } = staged(&dir).await;
        call(&state, "kiosk_set_password", json!({ "newPassword": "chalk-board" })).await;
        let ada = call(&state, "profiles_create", json!({ "name": "Ada", "switchTo": true })).await;
        let ada = ada["profile"]["id"].as_str().unwrap().to_string();
        let conversation = call(&state, "create_conversation", json!({})).await["id"].as_str().unwrap().to_string();
        call(&state, "list_messages", json!({ "conversationId": conversation })).await;
        call(&state, "kiosk_enable", json!({ "password": "chalk-board" })).await;

        // A lesson is streaming: neither sleep nor idle may cut it off.
        state
            .active_turns
            .lock()
            .unwrap()
            .insert(conversation.clone(), ActiveTurn::new("lesson", tutor::CancelToken::new()));
        assert!(state.is_generating());
        let ready = state.updater.ready().is_some();
        assert_eq!(updater::silent_trigger(ready, state.is_generating(), true, Duration::MAX, Duration::ZERO), None);
        let refused = apply_staged_update(&state, Trigger::Idle, &exe).await.unwrap_err();
        assert!(refused.to_string().contains("lesson"), "{refused}");
        assert_eq!(bundle_version(&app), updater::current_version(), "nothing moved");
        state.active_turns.lock().unwrap().clear();

        // Idle counts from the last thing the learner did; sleep does not wait for it.
        let ten_minutes = Duration::from_secs(updater::DEFAULT_IDLE_APPLY_SECS);
        call(&state, "list_explainers", json!({})).await;
        assert!(state.idle_duration() < ten_minutes);
        assert_eq!(updater::silent_trigger(ready, false, false, state.idle_duration(), ten_minutes), None);
        assert_eq!(updater::silent_trigger(ready, false, true, state.idle_duration(), ten_minutes), Some(Trigger::Sleep));
        let trigger = updater::silent_trigger(ready, false, false, state.idle_duration(), Duration::ZERO);
        assert_eq!(trigger, Some(Trigger::Idle));

        // A learner's quit stays locked; only the updater's own relaunch may exit.
        assert!(!state.may_exit());
        let applied = apply_staged_update(&state, Trigger::Idle, &exe).await.unwrap();
        state.updater_relaunching.store(true, std::sync::atomic::Ordering::SeqCst);
        assert!(state.may_exit());
        assert!(state.kiosk.is_active(), "the lock is never lifted, only the exit let through");

        assert_eq!(bundle_version(&app), "99.0.0");
        assert_eq!(bundle_version(&updater::previous_path(&app)), updater::current_version());
        let relaunch = applied.relaunch.expect("a silent update relaunches");
        assert_eq!((relaunch.pid, relaunch.window_secs), (std::process::id(), 10));
        assert_eq!(relaunch.stamp, data.join(updater::BOOT_OK_STAMP));
        assert_eq!(setting(&state, updater::RESUME_KIOSK), Some(json!(true)));
        assert_eq!(setting(&state, updater::RESUME_PROFILE), Some(json!(ada)));
        assert_eq!(setting(&state, updater::RESUME_CONVERSATION), Some(json!(conversation)));
        assert_eq!(setting(&state, updater::PENDING_TO), Some(json!("99.0.0")));
        assert_eq!(setting(&state, updater::PENDING_TRIGGER), Some(json!("idle")));
        drop(state);

        // The new build starts (this test binary plays it): Kiosk Mode and Ada come back.
        let next = init_state_at(&data).await;
        assert!(data.join(updater::BOOT_OK_STAMP).is_file());
        assert!(!next.kiosk.is_active() && next.active_profile_id() == ada);
        next.machine_db
            .set_setting(updater::PENDING_TO, &json!(updater::current_version()))
            .unwrap();
        let report = resume_after_update(&next, Some(&app));
        assert_eq!(report.outcome, Some("applied"));
        assert!(report.kiosk_resumed && next.kiosk.is_active());
        assert_eq!(report.profile_restored.as_deref(), Some(ada.as_str()));
        assert_eq!(call(&next, "app_update_resume", json!({})).await["conversationId"], json!(conversation));
        assert_eq!(call(&next, "app_update_resume", json!({})).await["conversationId"], Value::Null);
        for key in [updater::RESUME_KIOSK, updater::RESUME_PROFILE, updater::RESUME_CONVERSATION]
            .iter()
            .chain(updater::PENDING_KEYS)
        {
            assert_eq!(setting(&next, key), None, "{key} is one-shot");
        }
        let events = update_events(&next);
        let applied = events.iter().find(|e| e["outcome"] == "applied").expect("app.update applied");
        assert_eq!((&applied["trigger"], &applied["in_kiosk"]), (&json!("idle"), &json!(true)));
        assert_eq!(applied["to_version"], updater::current_version());

        // A second start finds nothing to resume.
        next.kiosk.disable(&next.machine_db, "chalk-board").unwrap();
        assert_eq!(resume_after_update(&next, Some(&app)), Default::default());
        assert!(!next.kiosk.is_active());
        next.shutdown().await;
    }

    async fn init_state_at(data: &Path) -> Arc<AppState> {
        Arc::new(
            AppState::init(AppStateConfig {
                data_dir: data.to_path_buf(),
                extra_app_origins: Vec::new(),
                external_server_url: None,
                external_server_api_key: None,
                local_engine_binary_override: None,
            })
            .await
            .expect("init AppState"),
        )
    }

    #[tokio::test]
    async fn quitting_swaps_the_staged_build_in_without_relaunching() {
        let dir = TestDir::new("update-quit");
        let Staged { state, app, exe, .. } = staged(&dir).await;
        let applied = apply_staged_update(&state, Trigger::Quit, &exe).await.unwrap();
        assert!(applied.relaunch.is_none(), "the learner's next launch starts it");
        // Two renames on one volume; the old `prev` is removed off the critical path.
        assert!(applied.swap < Duration::from_millis(50), "{:?}", applied.swap);
        assert_eq!(bundle_version(&app), "99.0.0");
        assert!(state.updater.ready().is_none());
        assert_eq!(setting(&state, updater::PENDING_TRIGGER), Some(json!("quit")));
        assert_eq!(setting(&state, updater::RESUME_PROFILE), None, "nothing to resume on quit");
    }

    #[tokio::test]
    async fn a_rolled_back_build_is_reported_once_and_cleared() {
        let dir = TestDir::new("update-rollback");
        let state = init_state(&dir, None).await;
        assert!(dir.path().join(updater::BOOT_OK_STAMP).is_file(), "a healthy start is stamped");
        let app = dir.path().join("Applications/Didactum.app");
        fake_app(&app, updater::current_version());
        let failed = updater::failed_path(&app);
        fake_app(&failed, "99.0.0");
        for (key, value) in [
            (updater::PENDING_FROM, json!(updater::current_version())),
            (updater::PENDING_TO, json!("99.0.0")),
            (updater::PENDING_TRIGGER, json!("sleep")),
            (updater::PENDING_IN_KIOSK, json!(false)),
            (updater::RESUME_KIOSK, json!(true)),
        ] {
            state.machine_db.set_setting(key, &value).unwrap();
        }

        let report = resume_after_update(&state, Some(&app));
        assert_eq!(report.outcome, Some("rolled_back"));
        assert!(!failed.exists(), "the broken build is removed");
        assert!(!report.kiosk_resumed && !state.kiosk.is_active(), "no password, no lock");
        assert_eq!(setting(&state, updater::RESUME_KIOSK), None);
        let events = update_events(&state);
        let rolled = events.iter().find(|e| e["outcome"] == "rolled_back").expect("app.update rolled_back");
        assert_eq!((&rolled["to_version"], &rolled["trigger"]), (&json!("99.0.0"), &json!("sleep")));
        assert_eq!(setting(&state, updater::UNBOOTABLE_KEY), Some(json!("99.0.0")), "not offered again");
        assert_eq!(resume_after_update(&state, Some(&app)).outcome, None, "reported once");
        state.shutdown().await;
    }
}

#[tokio::test]
async fn tutor_host_organize_library_full_lifecycle_emits_events_and_cleans_blobs() {
    use didactum_desktop_lib::tutor_host::AppTutorHost;
    use protocol::{Difficulty, ExplainerKind};
    use tutor::tools::{parse_organize_library_args, FlashcardInput, OrganizeLibraryResult};
    use tutor::{CreateExplainerRequest, CreateFlashcardsRequest, TutorHost};

    let dir = TestDir::new("org-lib-mgmt");
    let state = Arc::new(
        AppState::init(AppStateConfig {
            data_dir: dir.path().to_path_buf(),
            extra_app_origins: Vec::new(),
            external_server_url: None,
            external_server_api_key: None,
            local_engine_binary_override: None,
        })
        .await
        .expect("init AppState"),
    );

    let host = AppTutorHost::new(Arc::clone(&state));
    let mut events_rx = state.event_tx.subscribe();

    let drain_library_events = |rx: &mut tokio::sync::broadcast::Receiver<AppEvent>| -> Vec<didactum_desktop_lib::state::LibraryChangedPayload> {
        let mut out = Vec::new();
        while let Ok(ev) = rx.try_recv() {
            if let AppEvent::LibraryChanged(payload) = ev {
                out.push(payload);
            }
        }
        out
    };
    let drain_library_changed = |rx: &mut tokio::sync::broadcast::Receiver<AppEvent>| -> usize {
        let events = drain_library_events(rx);
        for ev in &events {
            assert!(!ev.fresh, "organize_library event must have fresh == false: {ev:?}");
        }
        events.len()
    };

    // Seed an initial Explainer item (writes both SQLite row and index.html blob on disk).
    let created = host
        .create_explainer(CreateExplainerRequest {
            title: "Initial Draft".to_string(),
            slug: "initial-draft".to_string(),
            kind: ExplainerKind::Explainer,
            difficulty: Difficulty::Introductory,
            summary: "Draft notes.".to_string(),
            subject_name: None,
            topic_name: None,
            tags: vec!["draft".to_string()],
            html: "<!doctype html><html><body><h1>Draft</h1></body></html>".to_string(),
            version_note: "v1".to_string(),
        })
        .await
        .expect("seed explainer");
    let seed_events = drain_library_events(&mut events_rx);
    assert_eq!(seed_events.len(), 1);
    assert!(seed_events[0].fresh, "create_explainer must set fresh == true");
    assert_eq!(seed_events[0].title.as_deref(), Some("Initial Draft"));
    assert_eq!(seed_events[0].kind.as_deref(), Some("explainer"));
    assert!(state
        .blobs()
        .read_explainer_file(&created.explainer_id, 1, "index.html")
        .is_ok());

    // 1. create_subject (with nested topic, custom color & icon)
    let create_sub_req = parse_organize_library_args(&json!({
        "action": "create_subject",
        "subject": "Astro",
        "topic": "Planets",
        "subject_color": "#55aaee",
        "subject_icon": "sparkles"
    }))
    .unwrap();
    let create_sub_res = host.organize_library(create_sub_req).await.expect("create_subject");
    let (subject_id, topic_id) = match create_sub_res {
        OrganizeLibraryResult::CreateSubject {
            subject_id,
            subject_name,
            topic_id,
            topic_name,
        } => {
            assert_eq!(subject_name, "Astro");
            assert_eq!(topic_name.as_deref(), Some("Planets"));
            (subject_id, topic_id.expect("topic_id"))
        }
        other => panic!("unexpected result: {other:?}"),
    };
    assert_eq!(drain_library_changed(&mut events_rx), 1, "create_subject must emit library_changed");

    // 2. list (read-only — must NOT emit library_changed)
    let list_res = host
        .organize_library(parse_organize_library_args(&json!({ "action": "list" })).unwrap())
        .await
        .expect("list");
    match list_res {
        OrganizeLibraryResult::List { subjects, items } => {
            let astro = subjects.iter().find(|s| s.id == subject_id).expect("Astro in subjects");
            assert_eq!(astro.topics.len(), 1);
            assert_eq!(astro.topics[0].id, topic_id);
            let draft = items.iter().find(|i| i.id == created.explainer_id).expect("item in list");
            assert_eq!(draft.kind, ExplainerKind::Explainer);
        }
        other => panic!("unexpected result: {other:?}"),
    }
    assert_eq!(drain_library_changed(&mut events_rx), 0, "list must not emit library_changed");

    // 3. update_item: reclassify Explainer -> Lesson, rename title, move to Astro/Planets, pin & tag
    let update_req = parse_organize_library_args(&json!({
        "action": "update_item",
        "explainer_id": created.explainer_id,
        "title": "Exoplanet Orbits",
        "summary": "Keplerian orbits interactive lesson.",
        "kind": "lesson",
        "difficulty": "advanced",
        "subject": "Astro",
        "topic": "Planets",
        "tags": ["orbits", "astro"],
        "pinned": true
    }))
    .unwrap();
    let update_res = host.organize_library(update_req).await.expect("update_item");
    match update_res {
        OrganizeLibraryResult::UpdateItem {
            explainer_id,
            title,
            kind,
            difficulty,
            subject_name,
            topic_name,
            tags,
            pinned,
            ..
        } => {
            assert_eq!(explainer_id, created.explainer_id);
            assert_eq!(title, "Exoplanet Orbits");
            assert_eq!(kind, ExplainerKind::Lesson);
            assert_eq!(difficulty, Difficulty::Advanced);
            assert_eq!(subject_name.as_deref(), Some("Astro"));
            assert_eq!(topic_name.as_deref(), Some("Planets"));
            assert_eq!(tags, vec!["orbits", "astro"]);
            assert!(pinned);
        }
        other => panic!("unexpected result: {other:?}"),
    }
    assert_eq!(drain_library_changed(&mut events_rx), 1, "update_item must emit library_changed");

    // Verify list filter by kind=lesson finds the reclassified item, and empty-query search_library works too.
    let lessons = host
        .organize_library(
            parse_organize_library_args(&json!({ "action": "list", "kind": "lesson", "subject": "Astro" }))
                .unwrap(),
        )
        .await
        .expect("filtered list");
    match lessons {
        OrganizeLibraryResult::List { items, .. } => {
            assert_eq!(items.len(), 1);
            assert_eq!(items[0].title, "Exoplanet Orbits");
        }
        other => panic!("unexpected result: {other:?}"),
    }
    let filtered_hits = host
        .search_library(
            tutor::tools::parse_search_library_args(&json!({ "query": "", "subject": "Astro", "pinned_only": true }))
                .unwrap(),
        )
        .await
        .expect("empty-query search_library");
    assert_eq!(filtered_hits.len(), 1);
    assert_eq!(filtered_hits[0].title, "Exoplanet Orbits");

    // 4. rename_subject (case-insensitive match)
    let rename_sub_res = host
        .organize_library(
            parse_organize_library_args(&json!({
                "action": "rename_subject",
                "subject": "astro",
                "new_name": "Astrophysics"
            }))
            .unwrap(),
        )
        .await
        .expect("rename_subject");
    match rename_sub_res {
        OrganizeLibraryResult::RenameSubject {
            subject_id: sid,
            old_name,
            name,
        } => {
            assert_eq!(sid, subject_id);
            assert_eq!(old_name, "Astro");
            assert_eq!(name, "Astrophysics");
        }
        other => panic!("unexpected result: {other:?}"),
    }
    assert_eq!(drain_library_changed(&mut events_rx), 1, "rename_subject must emit library_changed");

    // 5. rename_topic (by name under renamed subject)
    let rename_top_res = host
        .organize_library(
            parse_organize_library_args(&json!({
                "action": "rename_topic",
                "subject": "Astrophysics",
                "topic": "planets",
                "new_name": "Exoplanets"
            }))
            .unwrap(),
        )
        .await
        .expect("rename_topic");
    match rename_top_res {
        OrganizeLibraryResult::RenameTopic {
            topic_id: tid,
            subject_name,
            old_name,
            name,
            ..
        } => {
            assert_eq!(tid, topic_id);
            assert_eq!(subject_name, "Astrophysics");
            assert_eq!(old_name, "Planets");
            assert_eq!(name, "Exoplanets");
        }
        other => panic!("unexpected result: {other:?}"),
    }
    assert_eq!(drain_library_changed(&mut events_rx), 1, "rename_topic must emit library_changed");

    // Verify unfiling (empty string subject) clears subject & topic on update_item.
    let unfile_res = host
        .organize_library(
            parse_organize_library_args(&json!({
                "action": "update_item",
                "explainer_id": created.explainer_id,
                "subject": ""
            }))
            .unwrap(),
        )
        .await
        .expect("unfile item");
    match unfile_res {
        OrganizeLibraryResult::UpdateItem {
            subject_id,
            subject_name,
            topic_id,
            topic_name,
            ..
        } => {
            assert!(subject_id.is_none() && subject_name.is_none());
            assert!(topic_id.is_none() && topic_name.is_none());
        }
        other => panic!("unexpected result: {other:?}"),
    }
    assert_eq!(drain_library_changed(&mut events_rx), 1);

    // 6. delete_item: removes BOTH DB row AND blob files from disk!
    let del_item_res = host
        .organize_library(
            parse_organize_library_args(&json!({
                "action": "delete_item",
                "explainer_id": created.explainer_id
            }))
            .unwrap(),
        )
        .await
        .expect("delete_item");
    match del_item_res {
        OrganizeLibraryResult::DeleteItem {
            deleted_id,
            deleted_title,
        } => {
            assert_eq!(deleted_id, created.explainer_id);
            assert_eq!(deleted_title, "Exoplanet Orbits");
        }
        other => panic!("unexpected result: {other:?}"),
    }
    assert_eq!(drain_library_changed(&mut events_rx), 1, "delete_item must emit library_changed");
    assert!(state.db().get_explainer(&created.explainer_id).is_err(), "DB row must be deleted");
    assert!(
        state.blobs().read_explainer_file(&created.explainer_id, 1, "index.html").is_err(),
        "blob dir must be removed"
    );

    // 7. delete_topic (resolved uniquely across tree without subject hint)
    let del_top_res = host
        .organize_library(
            parse_organize_library_args(&json!({
                "action": "delete_topic",
                "topic": "Exoplanets"
            }))
            .unwrap(),
        )
        .await
        .expect("delete_topic");
    match del_top_res {
        OrganizeLibraryResult::DeleteTopic {
            topic_id: tid,
            name,
            deleted,
            ..
        } => {
            assert_eq!(tid, topic_id);
            assert_eq!(name, "Exoplanets");
            assert!(deleted);
        }
        other => panic!("unexpected result: {other:?}"),
    }
    assert_eq!(drain_library_changed(&mut events_rx), 1, "delete_topic must emit library_changed");

    // 8. delete_subject (resolved by id)
    let del_sub_res = host
        .organize_library(
            parse_organize_library_args(&json!({
                "action": "delete_subject",
                "subject": subject_id
            }))
            .unwrap(),
        )
        .await
        .expect("delete_subject");
    match del_sub_res {
        OrganizeLibraryResult::DeleteSubject {
            subject_id: sid,
            name,
            deleted,
        } => {
            assert_eq!(sid, subject_id);
            assert_eq!(name, "Astrophysics");
            assert!(deleted);
        }
        other => panic!("unexpected result: {other:?}"),
    }
    assert_eq!(drain_library_changed(&mut events_rx), 1, "delete_subject must emit library_changed");

    // Final tree has neither Astrophysics nor Exoplanets.
    let remaining = state.db().list_subjects_tree().unwrap();
    assert!(!remaining.iter().any(|s| s.id == subject_id));

    // A newly created lesson announces fresh == true with its title and kind.
    host.create_explainer(CreateExplainerRequest {
        title: "Orbital Mechanics".to_string(),
        slug: "orbital-mechanics".to_string(),
        kind: ExplainerKind::Lesson,
        difficulty: Difficulty::Intermediate,
        summary: "Kepler's laws.".to_string(),
        subject_name: None,
        topic_name: None,
        tags: vec![],
        html: "<!doctype html><html><body><h1>Orbital Mechanics</h1></body></html>".to_string(),
        version_note: "v1".to_string(),
    })
    .await
    .expect("create lesson");
    let created_events = drain_library_events(&mut events_rx);
    assert_eq!(created_events.len(), 1);
    assert!(created_events[0].fresh);
    assert_eq!(created_events[0].title.as_deref(), Some("Orbital Mechanics"));
    assert_eq!(created_events[0].kind.as_deref(), Some("lesson"));

    // A new flashcard deck announces fresh == true with kind == "flashcards".
    host.create_flashcards(CreateFlashcardsRequest {
        explainer_id: None,
        title: Some("Orbital Terms".to_string()),
        slug: Some("orbital-terms".to_string()),
        subject_name: None,
        topic_name: None,
        tags: vec![],
        cards: vec![FlashcardInput {
            front: "Perihelion".to_string(),
            back: "Closest point in an orbit to the Sun".to_string(),
            hint: None,
        }],
        deck_html: None,
    })
    .await
    .expect("create flashcards deck");
    let deck_events = drain_library_events(&mut events_rx);
    assert_eq!(deck_events.len(), 1);
    assert!(deck_events[0].fresh);
    assert_eq!(deck_events[0].title.as_deref(), Some("Orbital Terms"));
    assert_eq!(deck_events[0].kind.as_deref(), Some("flashcards"));

    state.shutdown().await;
}

#[tokio::test]
async fn set_inference_selection_to_local_engine_preserves_nested_agy_status() {
    use std::os::unix::fs::PermissionsExt;
    use didactum_desktop_lib::agy::{ENV_AGY_BIN, ENV_NO_SEATBELT};

    let dir = TestDir::new("agy-local-engine-roundtrip");
    let mock_agy = dir.path().join("mock-agy");
    std::fs::write(
        &mock_agy,
        r#"#!/bin/sh
if [ "$1" = "models" ]; then
  printf "gemini-4-neon-high\tGemini 4 Neon (High)\n"
  exit 0
fi
exit 0
"#,
    )
    .expect("write mock agy");
    let mut perms = std::fs::metadata(&mock_agy).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&mock_agy, perms).unwrap();

    struct RestoreEnv {
        prev_bin: Option<String>,
        prev_no_sb: Option<String>,
    }
    impl Drop for RestoreEnv {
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
    let _env_guard = RestoreEnv {
        prev_bin: std::env::var(ENV_AGY_BIN).ok(),
        prev_no_sb: std::env::var(ENV_NO_SEATBELT).ok(),
    };
    std::env::set_var(ENV_AGY_BIN, &mock_agy);
    std::env::set_var(ENV_NO_SEATBELT, "1");

    let state = Arc::new(
        AppState::init(AppStateConfig {
            data_dir: dir.path().to_path_buf(),
            extra_app_origins: Vec::new(),
            external_server_url: None,
            external_server_api_key: None,
            local_engine_binary_override: Some(dir.path().join("no-local-engine")),
        })
        .await
        .expect("init AppState"),
    );

    // Turn off Strict Offline Mode and select agy first.
    dispatch_command(&state, "update_settings", json!({ "offlineMode": false }))
        .await
        .expect("disable offline mode");
    let on_agy = dispatch_command(
        &state,
        "set_inference_selection",
        json!({ "provider": "agy", "agyModel": "gemini-4-neon-high", "agyEffort": "high" }),
    )
    .await
    .expect("select agy");
    assert_eq!(on_agy["provider"], "agy");
    assert_eq!(on_agy["agy"]["installed"], true);
    assert!(!on_agy["agy"]["models"].as_array().unwrap().is_empty());

    // Switch to the local engine (with optional localEngineModel) — payload MUST keep nested `agy` intact.
    let on_local_engine = dispatch_command(
        &state,
        "set_inference_selection",
        json!({ "provider": "local_engine", "localEngineModel": "gemma-4-12B-it-MLX-4bit" }),
    )
    .await
    .expect("switch to local_engine");
    assert_eq!(on_local_engine["provider"], "local_engine");
    assert_eq!(on_local_engine["engineProvider"], "local_engine");
    assert_eq!(on_local_engine["installed"], true);
    assert_eq!(on_local_engine["agy"]["installed"], true);
    let agy_models = on_local_engine["agy"]["models"]
        .as_array()
        .expect("nested agy.models must be an array");
    assert!(!agy_models.is_empty(), "nested agy.models must stay populated");
    assert_eq!(
        state.get_settings().unwrap().active_model.as_deref(),
        Some("gemma-4-12B-it-MLX-4bit")
    );

    // Switch right back to agy cleanly.
    let back_to_agy = dispatch_command(
        &state,
        "set_inference_selection",
        json!({ "provider": "agy" }),
    )
    .await
    .expect("switch back to agy");
    assert_eq!(back_to_agy["provider"], "agy");
    assert_eq!(back_to_agy["agy"]["installed"], true);

    state.shutdown().await;
}

/* ---------------- 8-scenario fake-engine lifecycle matrix ---------------- */

mod local_engine_lifecycle_matrix {
    use super::*;
    use std::collections::VecDeque;
    use std::os::unix::fs::PermissionsExt;
    use local_engine::supervisor::HealOutcome;

    #[derive(Clone)]
    enum ChatBehavior {
        Ok(&'static str),
        Status(u16, String),
        RejectImagesOnceThenOk(&'static str),
        StreamAbortMidChunk,
    }

    struct FakeLocalEngineState {
        required_bearer: Option<String>,
        health_status: u16,
        health_body: Value,
        expose_status_endpoint: bool,
        loaded_models: Vec<String>,
        available_models: Vec<String>,
        default_load_status: u16,
        oom_models: Vec<String>,
        load_507_until_unloaded: Vec<(String, String)>,
        chat_queue: VecDeque<ChatBehavior>,
        default_chat: ChatBehavior,
        requests: Vec<(String, String, Option<String>, Value)>,
    }

    impl FakeLocalEngineState {
        fn new(loaded: Vec<&str>, available: Vec<&str>) -> Self {
            Self {
                required_bearer: None,
                health_status: 200,
                health_body: json!({"status": "healthy"}),
                expose_status_endpoint: true,
                loaded_models: loaded.into_iter().map(str::to_string).collect(),
                available_models: available.into_iter().map(str::to_string).collect(),
                default_load_status: 200,
                oom_models: Vec::new(),
                load_507_until_unloaded: Vec::new(),
                chat_queue: VecDeque::new(),
                default_chat: ChatBehavior::Ok("Matrix response ready."),
                requests: Vec::new(),
            }
        }
    }

    struct FakeLocalEngineServer {
        url: String,
        state: Arc<Mutex<FakeLocalEngineState>>,
    }

    impl FakeLocalEngineServer {
        async fn start(initial: FakeLocalEngineState) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}", listener.local_addr().unwrap());
            let state = Arc::new(Mutex::new(initial));
            let shared = Arc::clone(&state);

            tokio::spawn(async move {
                while let Ok((mut stream, _)) = listener.accept().await {
                    let st = Arc::clone(&shared);
                    tokio::spawn(async move {
                        let (method, path, auth, body) = read_req_with_auth(&mut stream).await;
                        let parsed: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
                        let action = {
                            let mut s = st.lock().unwrap();
                            s.requests.push((method.clone(), path.clone(), auth.clone(), parsed.clone()));
                            let auth_ok = s
                                .required_bearer
                                .as_deref()
                                .is_none_or(|k| auth.as_deref() == Some(&format!("Bearer {k}")));

                            if method == "GET" && path == "/health" {
                                RouteReply::Json(s.health_status, s.health_body.clone())
                            } else if !auth_ok {
                                RouteReply::Json(401, json!({"error": {"message": "invalid api key"}}))
                            } else if method == "GET" && path == "/v1/models/status" {
                                if !s.expose_status_endpoint {
                                    RouteReply::Json(404, json!({"detail": "not found"}))
                                } else {
                                    let mut all = Vec::new();
                                    for id in &s.loaded_models {
                                        all.push(json!({"id": id, "loaded": true}));
                                    }
                                    for id in &s.available_models {
                                        if !s.loaded_models.contains(id) {
                                            all.push(json!({"id": id, "loaded": false}));
                                        }
                                    }
                                    RouteReply::Json(200, json!({"models": all}))
                                }
                            } else if method == "GET" && path == "/v1/models" {
                                let mut ids = s.loaded_models.clone();
                                for id in &s.available_models {
                                    if !ids.contains(id) {
                                        ids.push(id.clone());
                                    }
                                }
                                let data: Vec<Value> = ids.into_iter().map(|id| json!({"id": id})).collect();
                                RouteReply::Json(200, json!({"object": "list", "data": data}))
                            } else if method == "POST"
                                && path.starts_with("/v1/models/")
                                && path.ends_with("/unload")
                            {
                                let raw = &path["/v1/models/".len()..path.len() - "/unload".len()];
                                let id = raw.replace("%2F", "/").replace("%2f", "/");
                                s.loaded_models.retain(|m| m != &id);
                                RouteReply::Json(200, json!({"status": "unloaded", "model": id}))
                            } else if method == "POST"
                                && path.starts_with("/v1/models/")
                                && path.ends_with("/load")
                            {
                                let raw = &path["/v1/models/".len()..path.len() - "/load".len()];
                                let id = raw.replace("%2F", "/").replace("%2f", "/");
                                let known = s.loaded_models.contains(&id)
                                    || s.available_models.contains(&id)
                                    || s.oom_models.contains(&id)
                                    || s.load_507_until_unloaded.iter().any(|(t, _)| t == &id);
                                if !known {
                                    RouteReply::Json(404, json!({"detail": format!("Model not found: {id}")}))
                                } else if s.oom_models.contains(&id) {
                                    RouteReply::Json(507, json!({"detail": "not enough memory on device"}))
                                } else if let Some((_, blocker)) = s
                                    .load_507_until_unloaded
                                    .iter()
                                    .find(|(target, blocker)| target == &id && s.loaded_models.contains(blocker))
                                    .cloned()
                                {
                                    RouteReply::Json(
                                        507,
                                        json!({"detail": format!("unload {blocker} first")}),
                                    )
                                } else if s.default_load_status != 200 {
                                    RouteReply::Json(s.default_load_status, json!({"detail": "load failed"}))
                                } else {
                                    if !s.loaded_models.contains(&id) {
                                        s.loaded_models.push(id.clone());
                                    }
                                    RouteReply::Json(200, json!({"status": "loaded", "model": id}))
                                }
                            } else if method == "POST" && path == "/v1/chat/completions" {
                                let behavior = s.chat_queue.pop_front().unwrap_or_else(|| s.default_chat.clone());
                                match behavior {
                                    ChatBehavior::Ok(text) => RouteReply::SseDone(text.to_string()),
                                    ChatBehavior::Status(code, detail) => {
                                        RouteReply::Json(code, json!({"error": {"message": detail}}))
                                    }
                                    ChatBehavior::RejectImagesOnceThenOk(text) => {
                                        let has_img = parsed.to_string().contains("image_url");
                                        if has_img {
                                            RouteReply::Json(
                                                400,
                                                json!({"error": {"message": "This model does not support images"}}),
                                            )
                                        } else {
                                            RouteReply::SseDone(text.to_string())
                                        }
                                    }
                                    ChatBehavior::StreamAbortMidChunk => RouteReply::SseAbortMidChunk,
                                }
                            } else {
                                RouteReply::Json(404, json!({"detail": "not found"}))
                            }
                        };

                        match action {
                            RouteReply::Json(code, body) => {
                                let text = body.to_string();
                                let resp = format!(
                                    "HTTP/1.1 {code} Status\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}",
                                    text.len()
                                );
                                let _ = stream.write_all(resp.as_bytes()).await;
                            }
                            RouteReply::SseDone(text) => {
                                let sse = format!(
                                    "{}{}{}",
                                    sse_chunk(&json!({"choices":[{"delta":{"content": text}}]})),
                                    sse_chunk(&json!({"choices":[{"delta":{},"finish_reason":"stop"}]})),
                                    "data: [DONE]\n\n"
                                );
                                let resp = format!(
                                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{sse}",
                                    sse.len()
                                );
                                let _ = stream.write_all(resp.as_bytes()).await;
                            }
                            RouteReply::SseAbortMidChunk => {
                                let _ = stream
                                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n")
                                    .await;
                                let chunk = sse_chunk(&json!({"choices":[{"delta":{"content":"Starting explanation..."}}]}));
                                let frame = format!("{:x}\r\n{chunk}\r\n", chunk.len());
                                let _ = stream.write_all(frame.as_bytes()).await;
                                let _ = stream.flush().await;
                                // Drop TCP without `0\r\n\r\n` terminator to force mid-stream abort.
                                drop(stream);
                            }
                        }
                    });
                }
            });

            Self { url, state }
        }
    }

    enum RouteReply {
        Json(u16, Value),
        SseDone(String),
        SseAbortMidChunk,
    }

    async fn read_req_with_auth(stream: &mut TcpStream) -> (String, String, Option<String>, Vec<u8>) {
        let mut buf = Vec::new();
        let mut tmp = [0u8; 4096];
        let head_end = loop {
            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                break pos;
            }
            let n = stream.read(&mut tmp).await.unwrap_or(0);
            if n == 0 {
                return (String::new(), String::new(), None, Vec::new());
            }
            buf.extend_from_slice(&tmp[..n]);
        };
        let head = String::from_utf8_lossy(&buf[..head_end]).into_owned();
        let mut body = buf[head_end + 4..].to_vec();
        let first = head.lines().next().unwrap_or("");
        let mut parts = first.split_whitespace();
        let method = parts.next().unwrap_or("").to_string();
        let path = parts.next().unwrap_or("").to_string();
        let auth = head.lines().find_map(|line| {
            let (k, v) = line.split_once(':')?;
            k.eq_ignore_ascii_case("authorization")
                .then(|| v.trim().to_string())
        });
        let content_len = head
            .lines()
            .find_map(|line| {
                let (k, v) = line.split_once(':')?;
                k.eq_ignore_ascii_case("content-length")
                    .then(|| v.trim().parse::<usize>().ok())
                    .flatten()
            })
            .unwrap_or(0);
        while body.len() < content_len {
            let n = stream.read(&mut tmp).await.unwrap_or(0);
            if n == 0 {
                break;
            }
            body.extend_from_slice(&tmp[..n]);
        }
        body.truncate(content_len);
        (method, path, auth, body)
    }

    async fn init_external(dir: &TestDir, url: &str, key: Option<&str>) -> Arc<AppState> {
        Arc::new(
            AppState::init(AppStateConfig {
                data_dir: dir.path().to_path_buf(),
                extra_app_origins: Vec::new(),
                external_server_url: Some(url.to_string()),
                external_server_api_key: key.map(str::to_string),
                local_engine_binary_override: None,
            })
            .await
            .expect("init AppState with external fake engine"),
        )
    }

    async fn init_managed(dir: &TestDir, binary: PathBuf) -> Arc<AppState> {
        Arc::new(
            AppState::init(AppStateConfig {
                data_dir: dir.path().to_path_buf(),
                extra_app_origins: Vec::new(),
                external_server_url: None,
                external_server_api_key: None,
                local_engine_binary_override: Some(binary),
            })
            .await
            .expect("init AppState with managed fake engine"),
        )
    }

    fn write_fake_model(models_dir: &Path, relative: &str, model_type: &str) {
        let dir = models_dir.join(relative);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("config.json"), format!(r#"{{"model_type":"{model_type}"}}"#)).unwrap();
        std::fs::write(dir.join("model.safetensors"), b"fake-weights-payload").unwrap();
    }

    fn write_managed_script(path: &Path, body: &str) {
        std::fs::write(path, body).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    async fn send_and_wait(
        state: &Arc<AppState>,
        conv_id: &str,
        content: &str,
        attachment_ids: Vec<String>,
    ) -> Result<String, String> {
        let mut rx = state.event_tx.subscribe();
        dispatch_command(
            state,
            "send_chat_message",
            json!({
                "conversationId": conv_id,
                "content": content,
                "attachmentIds": attachment_ids,
            }),
        )
        .await
        .map_err(|e| e.to_string())?;

        timeout(Duration::from_secs(10), async {
            let mut text = String::new();
            loop {
                match rx.recv().await.expect("broadcast event") {
                    AppEvent::TutorEvent(TutorStreamEvent::TextDelta { conversation_id, delta }, _)
                        if conversation_id == conv_id =>
                    {
                        text.push_str(&delta);
                    }
                    AppEvent::TutorEvent(TutorStreamEvent::Done { conversation_id, .. }, _)
                        if conversation_id == conv_id =>
                    {
                        return Ok(text);
                    }
                    AppEvent::TutorEvent(TutorStreamEvent::Error { conversation_id, message }, _)
                        if conversation_id == conv_id =>
                    {
                        return Err(message);
                    }
                    _ => {}
                }
            }
        })
        .await
        .expect("chat turn did not finish within 10s")
    }

    static MANAGED_TEST_LOCK: std::sync::OnceLock<tokio::sync::Mutex<()>> =
        std::sync::OnceLock::new();

    fn managed_lock() -> &'static tokio::sync::Mutex<()> {
        MANAGED_TEST_LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
    }

    const MANAGED_LIFECYCLE_MOCK: &str = r#"#!/usr/bin/env python3
import http.server, json, os, socketserver, sys, threading

expiry = threading.Timer(60, os._exit, [3])
expiry.daemon = True
expiry.start()

argv = sys.argv[1:]
flags = {a: b for a, b in zip(argv, argv[1:]) if a.startswith("--")}
if "--model-dir" not in flags or "--no-ssd-cache" not in argv:
    sys.exit("unexpected args: %r" % argv)
host, port = flags["--host"], int(flags["--port"])
base = os.path.join(os.path.dirname(os.path.abspath(__file__)), "local-engine")
model_dir = flags["--model-dir"]
key = os.environ["DADE_API_KEY"]

discovered = []
for root_d, _, files in os.walk(model_dir):
    if "config.json" in files:
        rel = os.path.relpath(root_d, model_dir).replace("\\", "/")
        discovered.append(rel)
discovered.sort()
state = {"loaded": discovered[:1]}
with open(os.path.join(base, "launches.jsonl"), "a") as f:
    f.write(json.dumps({"pid": os.getpid(), "key": key, "discovered": discovered}) + "\n")

class H(http.server.BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass
    def reply(self, code, body, ct="application/json"):
        data = body.encode() if isinstance(body, str) else json.dumps(body).encode()
        self.send_response(code)
        self.send_header("Content-Type", ct)
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)
    def authed(self):
        return self.headers.get("Authorization") == "Bearer " + key
    def do_GET(self):
        if self.path == "/health":
            ready = os.path.exists(os.path.join(base, "ready"))
            if ready:
                default_m = state["loaded"][0] if state["loaded"] else None
                self.reply(200, {"status": "ok", "default_model": default_m})
            else:
                self.reply(503, {"status": "loading"})
        elif not self.authed():
            self.reply(401, {"detail": "unauthorized"})
        elif self.path == "/v1/models/status":
            self.reply(200, {"models": [{"id": m, "loaded": m in state["loaded"]} for m in discovered]})
        elif self.path == "/v1/models":
            self.reply(200, {"object": "list", "data": [{"id": m} for m in discovered]})
        else:
            self.reply(404, {})
    def do_POST(self):
        length = int(self.headers.get("Content-Length", "0"))
        _ = self.rfile.read(length) if length else b""
        if not self.authed():
            self.reply(401, {"detail": "unauthorized"})
            return
        if self.path == "/admin/api/reload":
            self.reply(401, {"detail": "admin auth required"})
            return
        if self.path.startswith("/v1/models/") and self.path.endswith("/unload"):
            mid = self.path[len("/v1/models/"):-len("/unload")].replace("%2F", "/").replace("%2f", "/")
            state["loaded"] = [m for m in state["loaded"] if m != mid]
            self.reply(200, {"status": "unloaded", "model": mid})
            return
        if self.path.startswith("/v1/models/") and self.path.endswith("/load"):
            mid = self.path[len("/v1/models/"):-len("/load")].replace("%2F", "/").replace("%2f", "/")
            if mid in discovered or any(m.rsplit("/", 1)[-1] == mid for m in discovered):
                state["loaded"] = [mid]
                self.reply(200, {"status": "loaded", "model": mid})
            else:
                self.reply(404, {"detail": f"Model not found: {mid}"})
            return
        if self.path == "/v1/chat/completions":
            sse = (
                'data: {"choices":[{"delta":{"content":"Managed cold-boot reply."}}]}\n\n'
                'data: {"choices":[{"delta":{},"finish_reason":"stop"}]}\n\n'
                'data: [DONE]\n\n'
            )
            self.reply(200, sse, ct="text/event-stream")
            return
        self.reply(404, {})

class S(socketserver.ThreadingMixIn, socketserver.TCPServer):
    allow_reuse_address = True
    daemon_threads = True
S((host, port), H).serve_forever()
"#;

    #[tokio::test]
    async fn scenario_1_cold_boot_from_loading_to_ready_and_serves_chat() {
        let _guard = managed_lock().lock().await;
        let dir = TestDir::new("matrix-cold-boot");
        let bin = dir.path().join("mock-dade");
        write_managed_script(&bin, MANAGED_LIFECYCLE_MOCK);
        write_fake_model(&dir.path().join("models"), "mlx-community/gemma-3-12b-it-4bit", "gemma3");

        let state = init_managed(&dir, bin).await;
        let initial = call(&state, "local_engine_status", json!({})).await;
        assert_eq!(initial["installed"], true);
        assert_eq!(initial["running"], false);

        // Cold boot: `/health` initially returns 503 {"status":"loading"}.
        let booting = call(&state, "local_engine_start", json!({})).await;
        assert_eq!(booting["running"], true);
        assert_eq!(booting["loading"], true);
        assert!(booting["lastError"].is_null());

        // Model finishes loading into memory -> healthy + Gemma 3 active + chat succeeds.
        std::fs::write(dir.path().join("local-engine/ready"), "").unwrap();
        let ready = call(&state, "local_engine_status", json!({})).await;
        assert_eq!(ready["running"], true);
        assert_eq!(ready["loading"], false);
        assert_eq!(ready["activeModel"], "mlx-community/gemma-3-12b-it-4bit");

        let models = call(&state, "local_engine_models", json!({})).await;
        let gemma = models
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["repoId"] == "mlx-community/gemma-3-12b-it-4bit")
            .unwrap();
        assert_eq!(gemma["installed"], true);

        let conv = call(&state, "create_conversation", json!({})).await;
        let reply = send_and_wait(&state, conv["id"].as_str().unwrap(), "Hello", Vec::new())
            .await
            .expect("chat after cold boot");
        assert_eq!(reply, "Managed cold-boot reply.");
        state.shutdown().await;
    }

    #[tokio::test]
    async fn scenario_2_model_mismatch_resolves_canonical_id_and_guards_stale_choice() {
        let dir = TestDir::new("matrix-mismatch");
        write_fake_model(&dir.path().join("models"), "local-only/missing-model", "mlx");
        let srv = FakeLocalEngineServer::start(FakeLocalEngineState::new(
            vec!["Inkling-2-Mini-oQ4e-mtp"],
            vec!["lmstudio-community/gemma-4-12B-it-MLX-4bit"],
        ))
        .await;
        let state = init_external(&dir, &srv.url, None).await;

        // Selecting leaf ID resolves owner-prefixed server ID (`lmstudio-community/gemma-4-12B-it-MLX-4bit`).
        let switched = call(
            &state,
            "local_engine_set_active_model",
            json!({ "modelId": "gemma-4-12B-it-MLX-4bit" }),
        )
        .await;
        assert_eq!(switched["activeModel"], "lmstudio-community/gemma-4-12B-it-MLX-4bit");

        // Stale activeModel in settings MUST NOT override the live served model in `get_settings` OR chat requests!
        call(&state, "update_settings", json!({ "activeModel": "gone-model" })).await;
        let settings = call(&state, "get_settings", json!({})).await;
        assert_eq!(settings["activeModel"], "lmstudio-community/gemma-4-12B-it-MLX-4bit");

        let conv = call(&state, "create_conversation", json!({})).await;
        let conv_id = conv["id"].as_str().unwrap();
        send_and_wait(&state, conv_id, "Explain gravity", Vec::new())
            .await
            .expect("turn must use resolved served model");
        {
            let st = srv.state.lock().unwrap();
            let chat_req = st
                .requests
                .iter()
                .rev()
                .find(|(m, p, _, _)| m == "POST" && p == "/v1/chat/completions")
                .expect("chat completion recorded");
            assert_eq!(
                chat_req.3["model"],
                "lmstudio-community/gemma-4-12B-it-MLX-4bit"
            );
        }

        // Invalid model-name guard rejects empty and control characters with InvalidInput / BadRequest.
        assert!(matches!(
            state.local_engine.set_active_model("").await,
            Err(local_engine::LocalEngineError::InvalidInput(_))
        ));
        assert!(matches!(
            state.local_engine.set_active_model("bad\nmodel").await,
            Err(local_engine::LocalEngineError::InvalidInput(_))
        ));
        let ctrl_err = dispatch_command(&state, "local_engine_set_active_model", json!({ "modelId": "bad\nmodel" }))
            .await
            .unwrap_err();
        assert_eq!(ctrl_err.code, protocol::ErrorCode::BadRequest, "{ctrl_err}");

        // A local model neither the connected server nor the engine can run says so.
        let disjoint = dispatch_command(
            &state,
            "local_engine_set_active_model",
            json!({ "modelId": "missing-model" }),
        )
        .await
        .unwrap_err();
        assert!(disjoint.to_string().contains("cannot run missing-model"), "{disjoint}");

        // Chat completion 404 model mismatch surfaces clean error event without hanging.
        srv.state
            .lock()
            .unwrap()
            .chat_queue
            .push_back(ChatBehavior::Status(404, "Model not found".into()));
        let err = send_and_wait(&state, conv_id, "Trigger 404", Vec::new())
            .await
            .unwrap_err();
        assert!(err.contains("404"), "{err}");
        state.shutdown().await;
    }

    #[tokio::test]
    async fn a_turn_stopped_while_it_waits_for_a_model_keeps_nothing_and_frees_the_chat() {
        let dir = TestDir::new("stop-while-waiting");
        let srv = FakeLocalEngineServer::start(FakeLocalEngineState::new(vec!["gemma-4-12B-it-MLX-4bit"], vec![])).await;
        let state = init_external(&dir, &srv.url, None).await;
        {
            let mut s = srv.state.lock().unwrap();
            s.health_status = 503;
            s.health_body = json!({"status": "loading"});
        }
        assert_eq!(call(&state, "local_engine_status", json!({})).await["loading"], true);
        let conv = call(&state, "create_conversation", json!({})).await;
        let conv_id = conv["id"].as_str().unwrap().to_string();

        let send = |turn: &str| {
            let (state, args) = (Arc::clone(&state), json!({ "conversationId": conv_id, "turnId": turn, "content": turn }));
            tokio::spawn(async move { dispatch_command(&state, "send_chat_message", args).await })
        };
        let waits = || async {
            timeout(Duration::from_secs(5), async {
                while !state.has_active_turn(&conv_id) {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            })
            .await
            .expect("the turn is there while it waits");
        };
        let stopped = send("turn-1");
        waits().await;
        let stop = call(&state, "stop_chat_generation", json!({ "conversationId": conv_id, "turnId": "turn-1" })).await;
        assert_eq!(stop["stopped"], true);
        let refused = timeout(Duration::from_secs(5), stopped).await.expect("stops at once").unwrap().unwrap_err();
        assert_eq!(refused.code, protocol::ErrorCode::Cancelled);

        // The next one waits in its place, and a Stop that comes late for the first leaves it there.
        let next = send("turn-2");
        waits().await;
        let late = call(&state, "stop_chat_generation", json!({ "conversationId": conv_id, "turnId": "turn-1" })).await;
        assert_eq!(late["stopped"], false);
        {
            let mut s = srv.state.lock().unwrap();
            s.health_status = 200;
            s.health_body = json!({"status": "healthy"});
        }
        let taken = timeout(Duration::from_secs(20), next).await.expect("the engine is ready").unwrap().unwrap();
        assert_eq!(taken["userMessage"]["content"], "turn-2");
        let kept = call(&state, "list_messages", json!({ "conversationId": conv_id })).await;
        let asked: Vec<_> = kept.as_array().unwrap().iter().filter(|m| m["role"] == "user").map(|m| m["content"].clone()).collect();
        assert_eq!(asked, ["turn-2"], "{kept}");
        state.shutdown().await;
    }

    #[tokio::test]
    async fn scenario_3_503_stall_stays_nonfatal_and_the_turn_waits_it_out() {
        let dir = TestDir::new("matrix-503");
        let srv = FakeLocalEngineServer::start(FakeLocalEngineState::new(
            vec!["gemma-4-12B-it-MLX-4bit"],
            vec![],
        ))
        .await;
        let state = init_external(&dir, &srv.url, None).await;

        {
            let mut s = srv.state.lock().unwrap();
            s.health_status = 503;
            s.health_body = json!({"status": "loading"});
            s.chat_queue
                .push_back(ChatBehavior::Status(503, "model still loading".into()));
        }

        let loading = call(&state, "local_engine_status", json!({})).await;
        assert_eq!(loading["running"], true);
        assert_eq!(loading["loading"], true);
        assert!(loading["lastError"].is_null(), "{loading}");

        // A message sent mid-load waits for the server and resends past the 503.
        let conv = call(&state, "create_conversation", json!({})).await;
        let conv_id = conv["id"].as_str().unwrap();
        let fake = Arc::clone(&srv.state);
        let loaded = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(500)).await;
            let mut s = fake.lock().unwrap();
            s.health_status = 200;
            s.health_body = json!({"status": "healthy"});
        });
        let reply = send_and_wait(&state, conv_id, "Warming up", Vec::new())
            .await
            .expect("the turn outlasts the 503");
        assert_eq!(reply, "Matrix response ready.");
        loaded.await.unwrap();
        state.shutdown().await;
    }

    #[tokio::test]
    async fn scenario_4_507_oom_auto_unloads_and_surfaces_persistent_oom() {
        let dir = TestDir::new("matrix-oom");
        let mut init = FakeLocalEngineState::new(vec!["model-a"], vec!["model-b", "model-c"]);
        init.load_507_until_unloaded = vec![("model-b".into(), "model-a".into())];
        init.oom_models = vec!["model-c".into()];
        let srv = FakeLocalEngineServer::start(init).await;
        let state = init_external(&dir, &srv.url, None).await;
        let initial = call(&state, "local_engine_status", json!({})).await;
        assert_eq!(initial["loadedModels"], json!(["model-a"]));

        // Switching to model-b hits 507, auto-unloads model-a, and succeeds on retry.
        let switched = call(&state, "local_engine_set_active_model", json!({ "modelId": "model-b" })).await;
        assert_eq!(switched["activeModel"], "model-b");
        assert_eq!(switched["loadedModels"], json!(["model-b"]));

        // Persistent 507 on model-c surfaces memory error, records Oom507, and leaves activeModel intact.
        let err = dispatch_command(&state, "local_engine_set_active_model", json!({ "modelId": "model-c" }))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("not enough memory"), "{err}");
        assert!(
            state
                .local_engine
                .recent_logs()
                .iter()
                .any(|l| l.contains("HTTP 507")),
            "expected Oom507 fault note in log ring"
        );
        assert_eq!(call(&state, "get_settings", json!({})).await["activeModel"], "model-b");

        // Chat-time 507 that survives the one resend also emits Error and clears active_turns.
        for _ in 0..2 {
            srv.state
                .lock()
                .unwrap()
                .chat_queue
                .push_back(ChatBehavior::Status(507, "kv cache OOM".into()));
        }
        let conv = call(&state, "create_conversation", json!({})).await;
        let chat_err = send_and_wait(&state, conv["id"].as_str().unwrap(), "Big prompt", Vec::new())
            .await
            .unwrap_err();
        assert!(chat_err.contains("507"), "{chat_err}");
        assert!(!state.is_generating());
        state.shutdown().await;
    }

    #[tokio::test]
    async fn scenario_5_remote_auth_and_offline_zero_phone_home() {
        let dir = TestDir::new("matrix-auth");
        let mut init = FakeLocalEngineState::new(vec!["gemma-4-12B-it-MLX-4bit"], vec![]);
        init.required_bearer = Some("classroom-key-42".into());
        let srv = FakeLocalEngineServer::start(init).await;

        // Wrong API key surfaces Auth401 fault + rejects chat.
        let bad_state = init_external(&dir, &srv.url, Some("wrong-key")).await;
        let bad_status = call(&bad_state, "local_engine_status", json!({})).await;
        assert!(
            bad_status["lastError"]
                .as_str()
                .is_some_and(|e| e.contains("API key")),
            "{bad_status}"
        );
        assert!(bad_state
            .local_engine
            .recent_logs()
            .iter()
            .any(|l| l.contains("HTTP 401")));
        call(&bad_state, "update_settings", json!({ "activeModel": "gemma-4-12B-it-MLX-4bit" })).await;
        let bad_conv = call(&bad_state, "create_conversation", json!({})).await;
        let chat_err = send_and_wait(&bad_state, bad_conv["id"].as_str().unwrap(), "Auth?", Vec::new())
            .await
            .unwrap_err();
        assert!(chat_err.contains("401"), "{chat_err}");
        bad_state.shutdown().await;

        // Matching API key succeeds across status, model load, and SSE chat.
        let dir_ok = TestDir::new("matrix-auth-ok");
        let ok_state = init_external(&dir_ok, &srv.url, Some("classroom-key-42")).await;
        let ok_status = call(&ok_state, "local_engine_status", json!({})).await;
        assert!(ok_status["lastError"].is_null(), "{ok_status}");
        let ok_conv = call(&ok_state, "create_conversation", json!({})).await;
        let reply = send_and_wait(&ok_state, ok_conv["id"].as_str().unwrap(), "Hello", Vec::new())
            .await
            .expect("authenticated chat succeeds");
        assert_eq!(reply, "Matrix response ready.");

        // Standalone offline integrity (zero phone-home): non-loopback external heal & cloud providers stay blocked.
        let mut remote_cfg = local_engine::LocalEngineConfig::new(dir_ok.path().join("local-engine"), dir_ok.path().join("models"));
        remote_cfg.external_base_url = Some("http://phone-home.invalid:8000".into());
        assert_eq!(
            local_engine::LocalEngineSupervisor::new(remote_cfg).heal_if_crashed().await,
            HealOutcome::Offline
        );
        let upd = call(&ok_state, "app_update_check", json!({})).await;
        assert_eq!(upd["blocked"], "offline_mode");
        let cloud_err = dispatch_command(
            &ok_state,
            "set_inference_selection",
            json!({ "provider": "agy" }),
        )
        .await
        .unwrap_err();
        assert_eq!(cloud_err.code, protocol::ErrorCode::Forbidden);
        ok_state.shutdown().await;
    }

    #[tokio::test]
    async fn scenario_6_fallback_recovers_v1_models_and_vision_400_text_only() {
        let dir = TestDir::new("matrix-fallback");
        let mut init = FakeLocalEngineState::new(vec!["text-only-tutor"], vec![]);
        init.expose_status_endpoint = false;
        init.chat_queue
            .push_back(ChatBehavior::RejectImagesOnceThenOk("Text-only fallback answer."));
        init.default_chat = ChatBehavior::Ok("Text-only fallback answer.");
        let srv = FakeLocalEngineServer::start(init).await;
        let state = init_external(&dir, &srv.url, None).await;

        // `/v1/models/status` returned 404 -> supervisor fell back to `/v1/models`.
        let status = call(&state, "local_engine_status", json!({})).await;
        assert_eq!(status["loadedModels"], json!(["text-only-tutor"]));
        assert_eq!(status["activeModel"], "text-only-tutor");

        let conv = call(&state, "create_conversation", json!({})).await;
        let conv_id = conv["id"].as_str().unwrap();
        let png = make_valid_png_2x2();
        let att = call(
            &state,
            "upload_attachment",
            json!({
                "conversationId": conv_id,
                "filename": "diagram.png",
                "mimeType": "image/png",
                "dataBase64": base64::engine::general_purpose::STANDARD.encode(&png),
            }),
        )
        .await;
        let att_id = att["id"].as_str().unwrap().to_string();

        let reply = send_and_wait(&state, conv_id, "Describe this", vec![att_id])
            .await
            .expect("vision 400 fallback succeeds text-only");
        assert_eq!(reply, "Text-only fallback answer.");

        let chat_reqs: Vec<Value> = srv
            .state
            .lock()
            .unwrap()
            .requests
            .iter()
            .filter(|(m, p, _, _)| m == "POST" && p == "/v1/chat/completions")
            .map(|(_, _, _, b)| b.clone())
            .collect();
        assert_eq!(chat_reqs.len(), 2);
        assert!(chat_reqs[0].to_string().contains("image_url"));
        assert!(!chat_reqs[1].to_string().contains("image_url"));
        state.shutdown().await;
    }

    #[tokio::test]
    async fn scenario_7_managed_restart_rotates_key_and_rescans_models() {
        let _guard = managed_lock().lock().await;
        let dir = TestDir::new("matrix-restart");
        let bin = dir.path().join("mock-dade");
        write_managed_script(&bin, MANAGED_LIFECYCLE_MOCK);
        std::fs::create_dir_all(dir.path().join("local-engine")).unwrap();
        std::fs::write(dir.path().join("local-engine/ready"), "").unwrap();
        let models_dir = dir.path().join("models");
        write_fake_model(&models_dir, "qwen3-local", "qwen3");

        let state = init_managed(&dir, bin).await;
        call(&state, "local_engine_start", json!({})).await;

        // A new model arrives on disk; `/admin/api/reload` returns 401 -> restarts the engine & rotates key.
        write_fake_model(&models_dir, "mlx-community/gemma-3-12b-it-4bit", "gemma3");
        let switched = call(
            &state,
            "local_engine_set_active_model",
            json!({ "modelId": "gemma-3-12b-it-4bit" }),
        )
        .await;
        assert_eq!(switched["activeModel"], "mlx-community/gemma-3-12b-it-4bit");

        // The offline switch leaves the engine running.
        let online = call(&state, "local_engine_set_offline_mode", json!({ "offline": false })).await;
        assert_eq!(online["offlineMode"], false);
        let offline = call(&state, "local_engine_set_offline_mode", json!({ "offline": true })).await;
        assert_eq!(offline["offlineMode"], true);

        // User stop stays stopped (heal_if_crashed returns UserStopped), then manual start relaunches.
        let stopped = call(&state, "local_engine_stop", json!({})).await;
        assert_eq!(stopped["running"], false);
        assert_eq!(state.local_engine.heal_if_crashed().await, HealOutcome::UserStopped);
        let restarted = call(&state, "local_engine_start", json!({})).await;
        assert_eq!(restarted["running"], true);

        let launches: Vec<Value> = std::fs::read_to_string(dir.path().join("local-engine/launches.jsonl"))
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(launches.len(), 3, "{launches:?}");
        assert_ne!(launches[0]["pid"], launches[1]["pid"]);
        assert_ne!(launches[0]["key"], launches[1]["key"]);
        state.shutdown().await;
    }

    #[tokio::test]
    async fn scenario_8_stream_abort_cleans_up_midstream_drop_and_recovers() {
        let dir = TestDir::new("matrix-abort");
        let mut init = FakeLocalEngineState::new(vec!["gemma-4-12B-it-MLX-4bit"], vec![]);
        init.chat_queue.push_back(ChatBehavior::StreamAbortMidChunk);
        let srv = FakeLocalEngineServer::start(init).await;
        let state = init_external(&dir, &srv.url, None).await;
        assert_eq!(
            call(&state, "local_engine_status", json!({})).await["activeModel"],
            "gemma-4-12B-it-MLX-4bit"
        );

        let conv = call(&state, "create_conversation", json!({})).await;
        let conv_id = conv["id"].as_str().unwrap();

        let err = send_and_wait(&state, conv_id, "First attempt", Vec::new())
            .await
            .unwrap_err();
        assert!(
            err.contains("SSE stream read error") || err.contains("request"),
            "{err}"
        );
        assert!(!state.is_generating(), "aborted turn must release active_turns");

        // Next turn on the same conversation succeeds cleanly.
        let reply = send_and_wait(&state, conv_id, "Retry attempt", Vec::new())
            .await
            .expect("conversation must recover after stream abort");
        assert_eq!(reply, "Matrix response ready.");

        state.shutdown().await;
    }
}

/// Issue #64: the key for someone else's server is saved machine-wide, survives a restart,
/// is never echoed back to the UI, and is an educator's call in Kiosk Mode.
#[tokio::test]
async fn external_server_api_key_persists_redacted_and_kiosk_locked() {
    let dir = TestDir::new("local-engine-api-key");
    let nowhere = Some("http://127.0.0.1:9".to_string());
    let state = init_state(&dir, nowhere.clone()).await;
    call(&state, "local_engine_set_api_key", json!({ "apiKey": "  sk-entered \n" })).await;
    assert_eq!(state.local_engine.api_key().as_deref(), Some("sk-entered"));
    let settings = call(&state, "get_settings", json!({})).await;
    assert_eq!(settings["localEngineApiKeySet"], true);
    assert!(!settings.to_string().contains("sk-entered"), "{settings}");

    state.shutdown().await;
    drop(state);
    let state = init_state(&dir, nowhere).await;
    assert_eq!(state.local_engine.api_key().as_deref(), Some("sk-entered"));

    call(&state, "kiosk_set_password", json!({ "newPassword": "chalk-board" })).await;
    call(&state, "kiosk_enable", json!({ "password": "chalk-board" })).await;
    let refused = dispatch_command(&state, "local_engine_set_api_key", json!({ "apiKey": null }))
        .await
        .unwrap_err();
    assert_eq!(refused.code, protocol::ErrorCode::Forbidden);
    assert_eq!(state.local_engine.api_key().as_deref(), Some("sk-entered"));
    state.shutdown().await;
}

/// A data folder left by 1.6.0, which calls the engine `omlx` on disk and in settings, opens with
/// its engine folder, models, provider and server key, and stays usable by 1.6.0 after a rollback.
#[tokio::test]
async fn a_library_from_1_6_0_keeps_its_engine_folder_models_provider_and_key() {
    let dir = TestDir::new("upgrade-from-1-6-0");
    let nowhere = Some("http://127.0.0.1:9".to_string());
    let old = dir.path().join("omlx");
    let model = dir.path().join("models/mlx-community/Kept-4bit/config.json");
    std::fs::create_dir_all(old.join("bin")).unwrap();
    std::fs::write(old.join("bin/dade-server"), "engine").unwrap();
    std::fs::write(old.join("on-device-model"), "mlx-community/Kept-4bit").unwrap();
    std::fs::create_dir_all(model.parent().unwrap()).unwrap();
    std::fs::write(&model, "{}").unwrap();
    {
        let machine = db::DidactumDb::open(&dir.path().join("machine.db")).unwrap();
        machine.set_setting("engine_provider", &json!("omlx")).unwrap();
        machine.set_setting("omlx_api_key", &json!("sk-from-1-6-0")).unwrap();
        machine.set_setting("active_model", &json!("mlx-community/Kept-4bit")).unwrap();
    }

    // The second launch finds the folder already moved.
    for launch in 1..=2 {
        let state = init_state(&dir, nowhere.clone()).await;
        let new = dir.path().join("local-engine");
        assert_eq!(state.local_engine_dir, new, "launch {launch}");
        assert!(std::fs::symlink_metadata(&new).unwrap().is_dir());
        assert_eq!(std::fs::read_to_string(new.join("bin/dade-server")).unwrap(), "engine");
        assert_eq!(std::fs::read_to_string(new.join("on-device-model")).unwrap(), "mlx-community/Kept-4bit");
        assert!(model.is_file());
        // A rolled-back 1.6.0 still finds everything under the old names.
        assert_eq!(std::fs::read_link(&old).unwrap(), std::path::Path::new("local-engine"));
        assert_eq!(state.machine_db.get_setting("omlx_api_key").unwrap(), Some(json!("sk-from-1-6-0")));

        let settings = state.get_settings().unwrap();
        assert_eq!(settings.engine_provider, "local_engine");
        assert_eq!(settings.active_model.as_deref(), Some("mlx-community/Kept-4bit"));
        assert!(settings.local_engine_api_key_set);
        assert_eq!(state.local_engine.api_key().as_deref(), Some("sk-from-1-6-0"));
        state.shutdown().await;
    }

    // Clearing the key clears the old copy too: it must not come back at the next launch.
    let state = init_state(&dir, nowhere.clone()).await;
    call(&state, "local_engine_set_api_key", json!({ "apiKey": null })).await;
    assert_eq!(state.machine_db.get_setting("omlx_api_key").unwrap(), None);
    state.shutdown().await;
    drop(state);
    let state = init_state(&dir, nowhere).await;
    assert!(!state.get_settings().unwrap().local_engine_api_key_set);

    // A caller that still names the old provider selects, and saves, the current one.
    call(&state, "set_inference_selection", json!({ "provider": "omlx" })).await;
    assert_eq!(state.machine_db.get_setting("engine_provider").unwrap(), Some(json!("local_engine")));
    state.shutdown().await;
}

#[test]
fn vision_cache_evicts_least_recently_used_first() {
    use didactum_desktop_lib::state::VisionCache;
    let mut cache = VisionCache::default();
    for i in 0..VisionCache::CAPACITY {
        cache.insert(format!("a{i}"), vec![format!("u{i}")]);
    }
    // Reading a0 makes a1 the oldest.
    assert!(cache.get_recent("a0").is_some());
    cache.insert("fresh".into(), vec!["f".into()]);
    assert_eq!(cache.len(), VisionCache::CAPACITY);
    assert!(cache.get("a0").is_some());
    assert!(cache.get("a1").is_none());
    assert!(cache.get("fresh").is_some());
}

#[tokio::test]
async fn send_recovers_dropped_vision_cache_off_the_runtime_and_writes_it_back() {
    let dir = TestDir::new("vision-recover");
    let (mock_url, recorded_reqs) = spawn_mock_local_engine().await;
    let state = init_state(&dir, Some(mock_url)).await;
    dispatch_command(&state, "update_settings", json!({ "onboardingCompleted": true, "activeModel": "inkling-mock" }))
        .await
        .unwrap();
    let conv = dispatch_command(&state, "create_conversation", json!({}))
        .await
        .unwrap();
    let conv_id = conv["id"].as_str().unwrap().to_string();
    let png_att = dispatch_command(
        &state,
        "upload_attachment",
        json!({
            "conversationId": conv_id,
            "filename": "waveform.png",
            "mimeType": "image/png",
            "dataBase64": base64::engine::general_purpose::STANDARD.encode(make_valid_png_2x2()),
        }),
    )
    .await
    .unwrap();
    let id = png_att["id"].as_str().unwrap().to_string();

    // A restart (or eviction) loses the cache; the turn must rebuild it from the blob on disk.
    state.vision_cache.lock().unwrap().clear();
    let mut events_rx = state.event_tx.subscribe();
    dispatch_command(
        &state,
        "send_chat_message",
        json!({ "conversationId": conv_id, "content": "Describe this plot", "attachmentIds": [id] }),
    )
    .await
    .unwrap();
    timeout(Duration::from_secs(10), async {
        loop {
            match events_rx.recv().await.unwrap() {
                AppEvent::TutorEvent(TutorStreamEvent::Done { .. }, _) => break,
                AppEvent::TutorEvent(TutorStreamEvent::Error { message, .. }, _) => {
                    panic!("unexpected tutor error: {message}")
                }
                _ => {}
            }
        }
    })
    .await
    .expect("timed out waiting for Done");

    {
        let cache = state.vision_cache.lock().unwrap();
        let cached = cache.get(&id).expect("cache written back on miss");
        assert!(cached[0].starts_with("data:image/jpeg;base64,"));
    }
    let first = serde_json::to_string(&recorded_reqs.lock().unwrap()[0]).unwrap();
    assert!(first.contains("data:image/jpeg;base64,"));
    assert!(state.attachment_gates.lock().unwrap().is_empty());
}

#[tokio::test]
async fn text_only_endpoint_and_persisted_vision_sidecar_skip_blob_reprocessing() {
    let dir = TestDir::new("vision-sidecar-textonly");
    let (mock_url, recorded_reqs) = spawn_mock_local_engine_serving("sidecar-test-model").await;
    let state = init_state(&dir, Some(mock_url.clone())).await;
    dispatch_command(
        &state,
        "update_settings",
        json!({ "onboardingCompleted": true, "activeModel": "sidecar-test-model" }),
    )
    .await
    .unwrap();
    let conv = dispatch_command(&state, "create_conversation", json!({}))
        .await
        .unwrap();
    let conv_id = conv["id"].as_str().unwrap().to_string();

    let photo_bytes = include_bytes!("../../crates/tutor/tests/fixtures/two_lines.png");
    let png_att = dispatch_command(
        &state,
        "upload_attachment",
        json!({
            "conversationId": conv_id,
            "filename": "notes_photo.png",
            "mimeType": "image/png",
            "dataBase64": base64::engine::general_purpose::STANDARD.encode(photo_bytes),
        }),
    )
    .await
    .unwrap();
    let png_id = png_att["id"].as_str().unwrap().to_string();
    let png_storage = png_att["storagePath"].as_str().unwrap().to_string();
    #[cfg(target_os = "macos")]
    assert!(
        png_att["extractedText"]
            .as_str()
            .unwrap_or("")
            .contains("Photosynthesis"),
        "expected OCR extracted text on photo, got: {png_att}"
    );

    let pdf_bytes = make_minimal_pdf("Didactum offline study notes with enough native text to skip OCR");
    let pdf_att = dispatch_command(
        &state,
        "upload_attachment",
        json!({
            "conversationId": conv_id,
            "filename": "notes.pdf",
            "mimeType": "application/pdf",
            "dataBase64": base64::engine::general_purpose::STANDARD.encode(&pdf_bytes),
        }),
    )
    .await
    .unwrap();
    let pdf_id = pdf_att["id"].as_str().unwrap().to_string();
    let pdf_storage = pdf_att["storagePath"].as_str().unwrap().to_string();

    // Remove the raw attachment files so only the persisted `.didactum-vision-uris.json`
    // sidecar remains; clearing RAM cache must still recover the PNG data URI for a VLM.
    let blobs_root = state.blobs().root().to_path_buf();
    std::fs::remove_file(blobs_root.join(&png_storage)).expect("remove raw png");
    std::fs::remove_file(blobs_root.join(&pdf_storage)).expect("remove raw pdf");
    state.vision_cache.lock().unwrap().clear();

    let mut events_rx = state.event_tx.subscribe();
    dispatch_command(
        &state,
        "send_chat_message",
        json!({ "conversationId": conv_id, "content": "Explain", "attachmentIds": [png_id, pdf_id] }),
    )
    .await
    .unwrap();
    timeout(Duration::from_secs(10), async {
        loop {
            match events_rx.recv().await.unwrap() {
                AppEvent::TutorEvent(TutorStreamEvent::Done { .. }, _) => break,
                AppEvent::TutorEvent(TutorStreamEvent::Error { message, .. }, _) => {
                    panic!("unexpected tutor error: {message}")
                }
                _ => {}
            }
        }
    })
    .await
    .expect("timed out waiting for VLM turn");

    let req0 = serde_json::to_string(&recorded_reqs.lock().unwrap()[0]).unwrap();
    assert!(req0.contains("data:image/jpeg;base64,"), "expected sidecar JPEG URI: {req0}");
    assert!(req0.contains("Didactum offline study notes"));

    // Mark endpoint text-only, clear both RAM cache and sidecar, and verify the turn skips
    // Vision/ImageIO regeneration and still sends stored extracted text.
    let png_dir = blobs_root.join(&png_storage).parent().unwrap().to_path_buf();
    let _ = std::fs::remove_file(png_dir.join(".didactum-vision-uris.json"));
    state.vision_cache.lock().unwrap().clear();
    recorded_reqs.lock().unwrap().clear();
    tutor::mark_text_only_endpoint(&mock_url, "sidecar-test-model");

    dispatch_command(
        &state,
        "send_chat_message",
        json!({ "conversationId": conv_id, "content": "Summarize", "attachmentIds": [png_id, pdf_id] }),
    )
    .await
    .unwrap();
    timeout(Duration::from_secs(10), async {
        loop {
            match events_rx.recv().await.unwrap() {
                AppEvent::TutorEvent(TutorStreamEvent::Done { .. }, _) => break,
                AppEvent::TutorEvent(TutorStreamEvent::Error { message, .. }, _) => {
                    panic!("unexpected tutor error: {message}")
                }
                _ => {}
            }
        }
    })
    .await
    .expect("timed out waiting for text-only turn");

    let req1 = serde_json::to_string(&recorded_reqs.lock().unwrap()[0]).unwrap();
    assert!(!req1.contains("image_url"));
    assert!(req1.contains("Didactum offline study notes"));
    #[cfg(target_os = "macos")]
    assert!(req1.contains("Photosynthesis"));
    tutor::clear_text_only_endpoints();
    state.shutdown().await;
}

#[tokio::test]
async fn recently_deleted_restores_lessons_chats_and_blobs_until_30_day_purge() {
    use db::{CreateExplainerInput, NewFlashcard, RETENTION_SECS};
    use didactum_desktop_lib::dock::{self, Dock};
    use protocol::types::FlashcardRating;

    let dir = TestDir::new("recently_deleted");
    let state = Arc::new(
        AppState::init(AppStateConfig {
            data_dir: dir.path().to_path_buf(),
            extra_app_origins: Vec::new(),
            external_server_url: Some("http://127.0.0.1:9".to_string()),
            external_server_api_key: None,
            local_engine_binary_override: None,
        })
        .await
        .expect("init AppState"),
    );

    let html = "<!doctype html><html><body><h1>Wave Interference</h1></body></html>";
    let detail = state
        .persist_new_lesson(
            &state.db(),
            &state.blobs(),
            CreateExplainerInput {
                title: "Wave Interference".to_string(),
                subject: Some("Physics".to_string()),
                html_body: html.to_string(),
                ..Default::default()
            },
            "lesson page",
        )
        .expect("create lesson");
    let eid = detail.summary.id.clone();

    let cards: Vec<NewFlashcard> = (0..12)
        .map(|i| NewFlashcard {
            front: format!("Q{i}"),
            back: format!("A{i}"),
            hint: None,
        })
        .collect();
    let created_cards = state.db().add_flashcards(&eid, cards).expect("add 12 cards");
    let rated = state
        .db()
        .rate_flashcard(&created_cards[0].id, FlashcardRating::Good)
        .expect("rate card");
    state
        .db()
        .record_quiz_attempt(&eid, 4, 5, vec!["phase".to_string()])
        .expect("attempt 1");
    state
        .db()
        .record_quiz_attempt(&eid, 5, 5, Vec::new())
        .expect("attempt 2");

    // Conversation with attachment.
    let conv = dispatch_command(
        &state,
        "create_conversation",
        json!({ "title": "Physics Chat", "activeExplainerId": eid }),
    )
    .await
    .expect("create_conversation");
    let conv_id = conv["id"].as_str().unwrap().to_string();
    let att_bytes = b"lecture-notes-bytes";
    let att = dispatch_command(
        &state,
        "upload_attachment",
        json!({
            "conversationId": conv_id,
            "filename": "notes.txt",
            "mimeType": "text/plain",
            "dataBase64": base64::engine::general_purpose::STANDARD.encode(att_bytes),
        }),
    )
    .await
    .expect("upload_attachment");
    let att_blob_id = att["storagePath"]
        .as_str()
        .unwrap()
        .strip_prefix("attachments/")
        .unwrap()
        .split_once('/')
        .unwrap()
        .0
        .to_string();

    // Soft-delete both via Tauri commands.
    let del_exp = dispatch_command(&state, "delete_explainer", json!({ "explainerId": eid }))
        .await
        .expect("delete_explainer");
    assert_eq!(del_exp["ok"], true);
    let del_conv = dispatch_command(&state, "delete_conversation", json!({ "id": conv_id }))
        .await
        .expect("delete_conversation");
    assert_eq!(del_conv["ok"], true);

    assert!(state.blobs().read_explainer_file(&eid, 1, "index.html").is_err());
    assert!(state.blobs().read_attachment(&att_blob_id, "notes.txt").is_err());
    assert!(dispatch_command(&state, "get_explainer", json!({ "idOrSlug": eid })).await.is_err());
    assert!(dispatch_command(&state, "list_conversations", json!({}))
        .await
        .unwrap()
        .as_array()
        .unwrap()
        .is_empty());

    let trash = dispatch_command(&state, "list_recently_deleted", json!({}))
        .await
        .expect("list_recently_deleted");
    assert_eq!(trash.as_array().unwrap().len(), 2);

    // Background tick right now (under 30 days) must leave both items untouched.
    let dock = Dock::new(Box::new(|_| {}));
    let _ = dock.tick(&state);
    assert_eq!(
        dispatch_command(&state, "list_recently_deleted", json!({}))
            .await
            .unwrap()
            .as_array()
            .unwrap()
            .len(),
        2
    );

    // Restore both via commands: all 12 cards keep due_at, 2 attempts remain, blobs byte-identical.
    let restored_exp = dispatch_command(&state, "restore_explainer", json!({ "explainerId": eid }))
        .await
        .expect("restore_explainer");
    let cards_after = restored_exp["flashcards"].as_array().unwrap();
    assert_eq!(cards_after.len(), 12);
    let restored_rated = cards_after
        .iter()
        .find(|c| c["id"].as_str() == Some(created_cards[0].id.as_str()))
        .expect("rated card restored");
    assert_eq!(restored_rated["dueAt"].as_i64(), Some(rated.due_at));
    assert_eq!(restored_exp["recentQuizzes"].as_array().unwrap().len(), 2);
    assert_eq!(
        state
            .blobs()
            .read_explainer_file(&eid, 1, "index.html")
            .unwrap()
            .bytes,
        html.as_bytes()
    );

    let restored_conv = dispatch_command(&state, "restore_conversation", json!({ "id": conv_id }))
        .await
        .expect("restore_conversation");
    assert_eq!(restored_conv["id"], conv_id);
    assert_eq!(
        state.blobs().read_attachment(&att_blob_id, "notes.txt").unwrap().bytes,
        att_bytes
    );

    // Delete again and verify 30-day purge boundary removes DB rows + trashed blobs.
    dispatch_command(&state, "delete_explainer", json!({ "explainerId": eid }))
        .await
        .unwrap();
    dispatch_command(&state, "delete_conversation", json!({ "id": conv_id }))
        .await
        .unwrap();

    // The two deletes can fall in different seconds.
    let deleted: Vec<i64> = state
        .db()
        .list_recently_deleted()
        .unwrap()
        .iter()
        .map(|i| i.deleted_at)
        .collect();
    let first_deleted_at = *deleted.iter().min().unwrap();
    let deleted_at = *deleted.iter().max().unwrap();

    let under = state
        .purge_expired_deleted_at(first_deleted_at + RETENTION_SECS - 1)
        .expect("under 30d");
    assert!(under.explainer_ids.is_empty());
    assert!(under.conversation_ids.is_empty());

    let expired = state
        .purge_expired_deleted_at(deleted_at + RETENTION_SECS)
        .expect("at 30d");
    assert_eq!(expired.explainer_ids, vec![eid.clone()]);
    assert_eq!(expired.conversation_ids, vec![conv_id.clone()]);
    assert_eq!(expired.attachment_ids, vec![att_blob_id.clone()]);
    assert!(state.db().list_recently_deleted().unwrap().is_empty());
    let blobs_root = state.blobs().root().to_path_buf();
    assert!(!blobs_root.join("trash/explainers").join(&eid).exists());
    assert!(!blobs_root.join("trash/attachments").join(&att_blob_id).exists());
    let _ = dock::badge_label(0);

    state.shutdown().await;
}
