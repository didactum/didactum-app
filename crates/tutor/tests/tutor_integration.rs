use std::sync::{Arc, Mutex};
use std::time::Duration;

use protocol::types::{
    Difficulty, ExplainerDetail, ExplainerKind, ExplainerSummary, SearchHit, SearchQuery,
    StudyStats, Subject, Topic, TutorStreamEvent,
};
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tutor::{
    AttachmentKind, BoxFuture, CancelToken, CreateExplainerRequest, CreateFlashcardsRequest,
    CreateQuizRequest, ExplainerReadResult, ExplainerWriteResult, FlashcardsWriteResult,
    InklingClient, InklingClientConfig, LibraryOutline, LinkConceptsRequest, LinkConceptsResult,
    LogMasteryRequest, LogMasteryResult, OrganizeLibraryRequest, OrganizeLibraryResult,
    PatchExplainerRequest, ProcessedAttachment, TurnRequest, TutorEngine, TutorError, TutorHost,
};

#[derive(Default)]
struct HostState {
    created_explainers: Vec<CreateExplainerRequest>,
    created_quizzes: Vec<CreateQuizRequest>,
    created_flashcards: Vec<CreateFlashcardsRequest>,
    linked: Vec<LinkConceptsRequest>,
    mastery_logs: Vec<LogMasteryRequest>,
}

#[derive(Clone, Default)]
struct MockHost {
    state: Arc<Mutex<HostState>>,
}

impl TutorHost for MockHost {
    fn list_library_outline(&self) -> BoxFuture<'_, Result<LibraryOutline, TutorError>> {
        Box::pin(async {
            Ok(LibraryOutline {
                subjects: vec![Subject {
                    id: "subj_phys".to_string(),
                    slug: "physics".to_string(),
                    name: "Physics".to_string(),
                    color: "#F7D16C".to_string(),
                    icon: "atom".to_string(),
                    sort_order: 0,
                    explainer_count: 1,
                    topics: vec![Topic {
                        id: "top_waves".to_string(),
                        subject_id: "subj_phys".to_string(),
                        slug: "waves".to_string(),
                        name: "Waves".to_string(),
                        sort_order: 0,
                        explainer_count: 1,
                        mastery_pct: 0.5,
                    }],
                }],
                recent_explainers: Vec::new(),
                stats: Some(StudyStats {
                    total_explainers: 1,
                    total_subjects: 1,
                    total_flashcards: 4,
                    due_flashcards: 2,
                    average_mastery: 0.5,
                    total_quizzes_taken: 1,
                }),
                syllabus: None,
            })
        })
    }

    fn create_explainer(
        &self,
        req: CreateExplainerRequest,
    ) -> BoxFuture<'_, Result<ExplainerWriteResult, TutorError>> {
        let state = self.state.clone();
        Box::pin(async move {
            let mut guard = state.lock().unwrap();
            let id = format!("exp_{}", guard.created_explainers.len() + 1);
            let res = ExplainerWriteResult {
                explainer_id: id,
                slug: req.slug.clone(),
                title: req.title.clone(),
                version: 1,
                subject_name: req.subject_name.clone(),
                topic_name: req.topic_name.clone(),
            };
            guard.created_explainers.push(req);
            Ok(res)
        })
    }

    fn patch_explainer(
        &self,
        req: PatchExplainerRequest,
    ) -> BoxFuture<'_, Result<ExplainerWriteResult, TutorError>> {
        Box::pin(async move {
            Ok(ExplainerWriteResult {
                explainer_id: req.explainer_id,
                slug: "patched".to_string(),
                title: req.title.unwrap_or_else(|| "Patched".to_string()),
                version: 2,
                subject_name: None,
                topic_name: None,
            })
        })
    }

    fn create_quiz(
        &self,
        req: CreateQuizRequest,
    ) -> BoxFuture<'_, Result<ExplainerWriteResult, TutorError>> {
        let state = self.state.clone();
        Box::pin(async move {
            let mut guard = state.lock().unwrap();
            let id = format!("quiz_{}", guard.created_quizzes.len() + 1);
            let res = ExplainerWriteResult {
                explainer_id: id,
                slug: req.slug.clone(),
                title: req.title.clone(),
                version: 1,
                subject_name: req.subject_name.clone(),
                topic_name: req.topic_name.clone(),
            };
            guard.created_quizzes.push(req);
            Ok(res)
        })
    }

    fn create_flashcards(
        &self,
        req: CreateFlashcardsRequest,
    ) -> BoxFuture<'_, Result<FlashcardsWriteResult, TutorError>> {
        let state = self.state.clone();
        Box::pin(async move {
            let mut guard = state.lock().unwrap();
            let card_ids = (0..req.cards.len()).map(|i| format!("fc_{i}")).collect();
            let deck_created = req.deck_html.is_some();
            let explainer_id = req
                .explainer_id
                .clone()
                .unwrap_or_else(|| "deck_1".to_string());
            let slug = req.slug.clone();
            guard.created_flashcards.push(req);
            Ok(FlashcardsWriteResult {
                explainer_id,
                slug,
                version: if deck_created { Some(1) } else { None },
                card_ids,
                deck_created,
            })
        })
    }

    fn organize_library(
        &self,
        req: OrganizeLibraryRequest,
    ) -> BoxFuture<'_, Result<OrganizeLibraryResult, TutorError>> {
        Box::pin(async move {
            Ok(OrganizeLibraryResult::UpdateItem {
                explainer_id: req.explainer_id.unwrap_or_else(|| "exp_1".to_string()),
                title: req.title.unwrap_or_else(|| "Sample".to_string()),
                kind: req.kind.unwrap_or(ExplainerKind::Explainer),
                difficulty: req.difficulty.unwrap_or(Difficulty::Intermediate),
                subject_id: Some("subj_phys".to_string()),
                subject_name: req.subject_name,
                topic_id: Some("top_waves".to_string()),
                topic_name: req.topic_name,
                tags: req.tags.unwrap_or_default(),
                pinned: req.pinned.unwrap_or(false),
            })
        })
    }

    fn link_concepts(
        &self,
        req: LinkConceptsRequest,
    ) -> BoxFuture<'_, Result<LinkConceptsResult, TutorError>> {
        let state = self.state.clone();
        Box::pin(async move {
            let mut guard = state.lock().unwrap();
            let res = LinkConceptsResult {
                source_id: req.source_id.clone(),
                target_id: req.target_id.clone(),
                relation: req.relation,
            };
            guard.linked.push(req);
            Ok(res)
        })
    }

    fn search_library(
        &self,
        _query: SearchQuery,
    ) -> BoxFuture<'_, Result<Vec<SearchHit>, TutorError>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    fn get_explainer(
        &self,
        explainer_id: &str,
    ) -> BoxFuture<'_, Result<ExplainerReadResult, TutorError>> {
        let id = explainer_id.to_string();
        Box::pin(async move {
            Ok(ExplainerReadResult {
                detail: ExplainerDetail {
                    summary: ExplainerSummary {
                        id: id.clone(),
                        slug: "sample".to_string(),
                        title: "Sample".to_string(),
                        kind: ExplainerKind::Explainer,
                        difficulty: Difficulty::Intermediate,
                        summary: "Sample".to_string(),
                        subject_id: None,
                        subject_name: None,
                        subject_color: None,
                        topic_id: None,
                        topic_name: None,
                        tags: Vec::new(),
                        pinned: false,
                        mastery_score: 0.5,
                        current_version: 1,
                        due_cards: 0,
                        created_at: 0,
                        updated_at: 0,
                        last_studied_at: None,
                    },
                    state: json!({}),
                    state_revision: 0,
                    store: json!({}),
                    versions: Vec::new(),
                    links: Vec::new(),
                    flashcards: Vec::new(),
                    recent_quizzes: Vec::new(),
                },
                html: "<!doctype html><html><body>hi</body></html>".to_string(),
            })
        })
    }

    fn log_mastery(
        &self,
        req: LogMasteryRequest,
    ) -> BoxFuture<'_, Result<LogMasteryResult, TutorError>> {
        let state = self.state.clone();
        Box::pin(async move {
            let mut guard = state.lock().unwrap();
            let res = LogMasteryResult {
                explainer_id: req.explainer_id.clone(),
                mastery_score: req.mastery_score,
            };
            guard.mastery_logs.push(req);
            Ok(res)
        })
    }
}

struct CapturedRequest {
    request_line: String,
    headers: String,
    raw_body: String,
    json_body: Value,
}

async fn read_http_request(stream: &mut tokio::net::TcpStream) -> CapturedRequest {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    let header_end = loop {
        let n = stream.read(&mut tmp).await.expect("read request");
        assert!(n > 0, "unexpected EOF reading headers");
        buf.extend_from_slice(&tmp[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos + 4;
        }
    };

    let header_str = String::from_utf8_lossy(&buf[..header_end]).to_string();
    let content_length = header_str
        .lines()
        .find_map(|line| {
            let (k, v) = line.split_once(':')?;
            if k.trim().eq_ignore_ascii_case("content-length") {
                v.trim().parse::<usize>().ok()
            } else {
                None
            }
        })
        .unwrap_or(0);

    while buf.len() < header_end + content_length {
        let n = stream.read(&mut tmp).await.expect("read body");
        assert!(n > 0, "unexpected EOF reading body");
        buf.extend_from_slice(&tmp[..n]);
    }

    let raw_body =
        String::from_utf8(buf[header_end..header_end + content_length].to_vec()).expect("utf8");
    let json_body: Value = serde_json::from_str(&raw_body).expect("valid JSON request body");
    let request_line = header_str.lines().next().unwrap_or("").to_string();

    CapturedRequest {
        request_line,
        headers: header_str,
        raw_body,
        json_body,
    }
}

fn sse_data(val: &Value) -> String {
    format!("data: {}\n\n", serde_json::to_string(val).unwrap())
}

#[tokio::test]
async fn mock_omlx_sse_end_to_end_multimodal_tool_burst_compact_results_and_self_repair() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    // Build a >16 KB interactive HTML payload with an external CDN script to verify sanitization
    // AND verify the 16 KB HTML is never echoed back in the compact tool result!
    let big_padding = "<p>Standing wave harmonic node analysis.</p>\n".repeat(400);
    let large_html = format!(
        "<!doctype html><html><head><script src=\"https://cdn.example.com/evil.js\"></script></head>\
         <body><h1>Harmonics</h1><canvas id=\"c\"></canvas>{big_padding}<script>console.log('ok');</script></body></html>"
    );
    assert!(large_html.len() > 16 * 1024);

    let captured_requests = Arc::new(Mutex::new(Vec::<CapturedRequest>::new()));
    let req_sink = captured_requests.clone();
    let large_html_for_server = large_html.clone();

    let server_task = tokio::spawn(async move {
        // Turn 1: keepalives + empty prefill delta + reasoning_content + malformed JSON tool burst.
        {
            let (mut sock, _) = listener.accept().await.unwrap();
            let req = read_http_request(&mut sock).await;
            req_sink.lock().unwrap().push(req);

            let resp_head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n";
            sock.write_all(resp_head.as_bytes()).await.unwrap();
            sock.write_all(b": keepalive\n\n").await.unwrap();
            sock.write_all(
                sse_data(&json!({"choices":[{"delta":{},"finish_reason":null}]})).as_bytes(),
            )
            .await
            .unwrap();
            sock.write_all(
                sse_data(&json!({"choices":[{"delta":{"reasoning_content":"Inspecting uploaded wave diagram. "},"finish_reason":null}]})).as_bytes(),
            )
            .await
            .unwrap();
            sock.write_all(
                sse_data(&json!({"choices":[{"delta":{"content":"Let me build your harmonic explainer. "},"finish_reason":null}]})).as_bytes(),
            )
            .await
            .unwrap();
            // Terminal single-chunk burst with intentionally malformed JSON.
            sock.write_all(
                sse_data(&json!({
                    "choices":[{
                        "delta":{
                            "tool_calls":[{
                                "index":0,
                                "id":"call_bad_1",
                                "type":"function",
                                "function":{
                                    "name":"create_explainer",
                                    "arguments":"{\"title\":\"Standing Waves\",\"html\":\"<div>broken"
                                }
                            }]
                        },
                        "finish_reason":"tool_calls"
                    }]
                }))
                .as_bytes(),
            )
            .await
            .unwrap();
            sock.write_all(b"data: [DONE]\n\n").await.unwrap();
            let _ = sock.shutdown().await;
        }

        // Turn 2: self-repaired terminal single-chunk burst with >16 KB HTML + create_quiz.
        {
            let (mut sock, _) = listener.accept().await.unwrap();
            let req = read_http_request(&mut sock).await;
            req_sink.lock().unwrap().push(req);

            let explainer_args = json!({
                "title": "Standing Wave Harmonics",
                "summary": "Explore nodes, antinodes, and resonant modes interactively.",
                "subject": "Physics",
                "topic": "Waves",
                "tags": ["waves", "harmonics"],
                "html": large_html_for_server,
            })
            .to_string();

            let quiz_args = json!({
                "title": "Harmonics Mastery Check",
                "subject": "Physics",
                "topic": "Waves",
                "questions": [{
                    "prompt": "How many nodes exist in the fundamental standing wave (excluding endpoints)?",
                    "choices": ["0", "1", "2"],
                    "correct_index": 0,
                    "explanation": "The fundamental mode has nodes only at the fixed ends."
                }]
            })
            .to_string();

            let resp_head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n";
            sock.write_all(resp_head.as_bytes()).await.unwrap();
            sock.write_all(b": keepalive\n\n").await.unwrap();
            sock.write_all(
                sse_data(&json!({"choices":[{"delta":{"reasoning_content":"Fixing JSON and creating quiz."},"finish_reason":null}]})).as_bytes(),
            )
            .await
            .unwrap();
            sock.write_all(
                sse_data(&json!({
                    "choices":[{
                        "delta":{
                            "tool_calls":[
                                {
                                    "index":0,
                                    "id":"call_fix_2",
                                    "type":"function",
                                    "function":{"name":"create_explainer","arguments":explainer_args}
                                },
                                {
                                    "index":1,
                                    "id":"call_quiz_3",
                                    "type":"function",
                                    "function":{"name":"create_quiz","arguments":quiz_args}
                                }
                            ]
                        },
                        "finish_reason":"tool_calls"
                    }]
                }))
                .as_bytes(),
            )
            .await
            .unwrap();
            sock.write_all(b"data: [DONE]\n\n").await.unwrap();
            let _ = sock.shutdown().await;
        }

        // Turn 3: final assistant response after compact tool results.
        {
            let (mut sock, _) = listener.accept().await.unwrap();
            let req = read_http_request(&mut sock).await;
            req_sink.lock().unwrap().push(req);

            let resp_head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n";
            sock.write_all(resp_head.as_bytes()).await.unwrap();
            sock.write_all(
                sse_data(&json!({"choices":[{"delta":{"content":"Your interactive explainer and quiz are ready in Physics / Waves!"},"finish_reason":"stop"}]})).as_bytes(),
            )
            .await
            .unwrap();
            sock.write_all(b"data: [DONE]\n\n").await.unwrap();
            let _ = sock.shutdown().await;
        }
    });

    let client = InklingClient::new(InklingClientConfig::new(
        format!("http://{addr}"),
        "test-secret-key",
        "inkling-local",
    ));
    let engine = TutorEngine::new(client);
    let host = MockHost::default();
    let (tx, mut rx) = mpsc::unbounded_channel();

    let image_attachment = ProcessedAttachment {
        filename: "board.jpg".to_string(),
        mime_type: "image/jpeg".to_string(),
        kind: AttachmentKind::Image,
        sha256: "00".repeat(32),
        byte_size: 128,
        extracted_text: None,
        page_count: None,
        image_data_uris: vec!["data:image/jpeg;base64,/9j/4AAQSkZJRg==".to_string()],
        normalized_bytes: None,
    };

    let output = engine
        .run_turn(
            TurnRequest {
                conversation_id: "conv_1".to_string(),
                history: Vec::new(),
                user_text: "Explain standing wave harmonics from this photo.".to_string(),
                attachments: vec![image_attachment],
                active_explainer: None,
                cancel: CancelToken::new(),
            },
            &host,
            &tx,
        )
        .await
        .expect("autonomous tutor turn succeeds");

    server_task.await.unwrap();

    // 1. Verify TurnOutput
    assert_eq!(output.turns_used, 3);
    assert!(output
        .content
        .contains("Your interactive explainer and quiz are ready"));
    assert_eq!(
        output.reasoning.as_deref(),
        Some("Inspecting uploaded wave diagram. \nFixing JSON and creating quiz.")
    );
    assert_eq!(output.tool_calls.len(), 3);
    assert!(!output.tool_calls[0].ok);
    assert!(output.tool_calls[1].ok);
    assert!(output.tool_calls[2].ok);
    assert_eq!(output.updated_explainer_ids, vec!["exp_1", "quiz_1"]);

    // 2. Verify host received sanitized explainer HTML + compiled <didactum-quiz> HTML.
    {
        let state = host.state.lock().unwrap();
        assert_eq!(state.created_explainers.len(), 1);
        assert!(
            !state.created_explainers[0]
                .html
                .contains("cdn.example.com"),
            "external script must be stripped before saving"
        );
        assert!(state.created_explainers[0].html.contains("<canvas id=\"c\">"));

        assert_eq!(state.created_quizzes.len(), 1);
        assert!(state.created_quizzes[0].html.contains("<didactum-quiz"));
    }

    // 3. Verify requests sent to mock oMLX (headers, multimodal image_url, deterministic tools, compact tool results).
    {
        let reqs = captured_requests.lock().unwrap();
        assert_eq!(reqs.len(), 3);

        // Request 1 checks:
        assert_eq!(reqs[0].request_line, "POST /v1/chat/completions HTTP/1.1");
        assert!(reqs[0]
            .headers
            .to_ascii_lowercase()
            .contains("authorization: bearer test-secret-key"));
        assert_eq!(reqs[0].json_body["stream"], Value::Bool(true));
        assert_eq!(
            reqs[0].json_body["max_tokens"],
            json!(protocol::constants::omlx_defaults::DEFAULT_MAX_TOKENS)
        );

        // Multimodal image_url data URI in user message:
        let user_msg = &reqs[0].json_body["messages"][1];
        assert_eq!(user_msg["role"], "user");
        let parts = user_msg["content"].as_array().expect("multimodal content parts");
        assert_eq!(parts[0]["type"], "text");
        assert_eq!(parts[1]["type"], "image_url");
        assert_eq!(
            parts[1]["image_url"]["url"],
            "data:image/jpeg;base64,/9j/4AAQSkZJRg=="
        );

        // Deterministic tool schema serialization identical across all 3 turns:
        let tools_t1 = serde_json::to_string(&reqs[0].json_body["tools"]).unwrap();
        let tools_t2 = serde_json::to_string(&reqs[1].json_body["tools"]).unwrap();
        let tools_t3 = serde_json::to_string(&reqs[2].json_body["tools"]).unwrap();
        assert_eq!(tools_t1, tools_t2);
        assert_eq!(tools_t2, tools_t3);
        assert!(reqs[0].raw_body.contains("\"tools\":["));

        // Request 2 carries malformed JSON repair guidance back to Inkling:
        let repair_tool_msg = reqs[1].json_body["messages"]
            .as_array()
            .unwrap()
            .last()
            .unwrap();
        assert_eq!(repair_tool_msg["role"], "tool");
        assert_eq!(repair_tool_msg["tool_call_id"], "call_bad_1");
        let repair_content = repair_tool_msg["content"].as_str().unwrap();
        assert!(repair_content.contains("\"ok\":false"));
        assert!(repair_content.contains("Malformed JSON"));

        // Request 3 carries COMPACT tool results — never echoing the 16 KB HTML!
        let msgs_t3 = reqs[2].json_body["messages"].as_array().unwrap();
        let tool_msgs_t3: Vec<&Value> = msgs_t3
            .iter()
            .filter(|m| m["role"] == "tool" && m["tool_call_id"] == "call_fix_2")
            .collect();
        assert_eq!(tool_msgs_t3.len(), 1);
        let compact_content = tool_msgs_t3[0]["content"].as_str().unwrap();
        assert!(
            compact_content.len() < 512,
            "tool result must stay compact (got {} bytes): {compact_content}",
            compact_content.len()
        );
        assert!(!compact_content.contains("Standing wave harmonic node analysis"));
        assert!(compact_content.contains("exp_1"));
    }

    // 4. Verify TutorStreamEvent sequence.
    let mut event_tags = Vec::new();
    while let Ok(ev) = rx.try_recv() {
        let tag = match ev {
            TutorStreamEvent::ThinkingDelta { .. } => "thinking",
            TutorStreamEvent::TextDelta { .. } => "text",
            TutorStreamEvent::ToolStarted { .. } => "tool_started",
            TutorStreamEvent::ToolFinished { record, .. } => {
                if record.ok {
                    "tool_finished_ok"
                } else {
                    "tool_finished_err"
                }
            }
            TutorStreamEvent::ExplainerUpdated { .. } => "explainer_updated",
            TutorStreamEvent::LibraryChanged { .. } => "library_changed",
            TutorStreamEvent::Done { .. } => "done",
            TutorStreamEvent::Error { .. } => "error",
        };
        event_tags.push(tag);
    }

    assert_eq!(
        event_tags,
        vec![
            "thinking",
            "text",
            "tool_started",
            "tool_finished_err",
            "thinking",
            "tool_started",
            "tool_finished_ok",
            "explainer_updated",
            "library_changed",
            "tool_started",
            "tool_finished_ok",
            "explainer_updated",
            "library_changed",
            "text",
            "done",
        ]
    );
}

#[tokio::test]
async fn cancellation_aborts_stalled_sse_stream_immediately() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let server_task = tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        let _req = read_http_request(&mut sock).await;
        let resp_head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\n: keepalive\n\n";
        let _ = sock.write_all(resp_head.as_bytes()).await;
        // Hold open until client drops connection.
        let mut discard = [0u8; 64];
        let _ = tokio::time::timeout(Duration::from_secs(5), sock.read(&mut discard)).await;
    });

    let client = InklingClient::new(InklingClientConfig::new(
        format!("http://{addr}"),
        "key",
        "inkling-local",
    ));
    let engine = TutorEngine::new(client);
    let host = MockHost::default();
    let (tx, mut rx) = mpsc::unbounded_channel();
    let cancel = CancelToken::new();
    let cancel_trigger = cancel.clone();

    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(60)).await;
        cancel_trigger.cancel();
    });

    let start = std::time::Instant::now();
    let res = engine
        .run_turn(
            TurnRequest {
                conversation_id: "conv_cancel".to_string(),
                history: Vec::new(),
                user_text: "Teach me Fourier series".to_string(),
                attachments: Vec::new(),
                active_explainer: None,
                cancel,
            },
            &host,
            &tx,
        )
        .await;

    assert!(matches!(res, Err(TutorError::Cancelled)));
    assert!(
        start.elapsed() < Duration::from_secs(2),
        "cancellation should interrupt stream promptly"
    );

    let mut saw_error = false;
    while let Ok(ev) = rx.try_recv() {
        if matches!(ev, TutorStreamEvent::Error { .. }) {
            saw_error = true;
        }
    }
    assert!(saw_error, "cancelled turn emits Error event");
    let _ = server_task.await;
}
