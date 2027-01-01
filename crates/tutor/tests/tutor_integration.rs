use std::sync::{Arc, Mutex};
use std::time::Duration;

use protocol::types::{
    ArtifactOriginChat, ConversationMatch, ConversationWindow, ChatMessage, Difficulty, ExplainerDetail, ExplainerKind, ExplainerSummary, SearchHit, SearchQuery,
    StudyStats, Subject, Topic, TutorStreamEvent,
};
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tutor::{
    AttachmentKind, BoxFuture, BuildControl, BuildInput, BuildNote, BuildPhase, BuildQueue,
    BuildReceipt, BuildRequest, CancelToken, CreateExplainerRequest, CreateFlashcardsRequest,
    LessonBuilderAgent, SaveGate,
    CreateQuizRequest, ExplainerReadResult, DIDACTUM_STATIC_SYSTEM_PROMPT, ExplainerWriteResult, FlashcardsWriteResult,
    InklingClient, InklingClientConfig, LibraryOutline, LinkConceptsRequest, LinkConceptsResult, RecentFormat,
    LogMasteryRequest, LogMasteryResult, OrganizeLibraryRequest, OrganizeLibraryResult,
    PatchExplainerRequest, ProcessedAttachment, RecoveryCause, SaveStageSessionRequest,
    StreamTimeouts, TurnOutput, TurnRequest, TutorEngine, TutorError, TutorHost,
};

#[derive(Default)]
struct HostState {
    created_explainers: Vec<CreateExplainerRequest>,
    patched_explainers: Vec<PatchExplainerRequest>,
    created_quizzes: Vec<CreateQuizRequest>,
    created_flashcards: Vec<CreateFlashcardsRequest>,
    organize_requests: Vec<OrganizeLibraryRequest>,
    linked: Vec<LinkConceptsRequest>,
    mastery_logs: Vec<LogMasteryRequest>,
    saved_stages: Vec<SaveStageSessionRequest>,
    arc: Option<tutor::Arc>,
}

#[derive(Clone, Default)]
struct MockHost {
    state: Arc<Mutex<HostState>>,
    queue: Option<Arc<FakeQueue>>,
    origin_chat: Option<ArtifactOriginChat>,
}

#[derive(Default)]
struct FakeQueue {
    queued: Mutex<Vec<BuildRequest>>,
}

impl BuildQueue for FakeQueue {
    fn enqueue(&self, request: BuildRequest) -> BoxFuture<'_, Result<BuildReceipt, String>> {
        self.queued.lock().unwrap().push(request);
        Box::pin(async { Ok(BuildReceipt::Queued { id: "bld_1".to_string() }) })
    }

    fn cancel(&self, _id: &str) -> BoxFuture<'_, Result<String, String>> {
        Box::pin(async { Err("no such build".to_string()) })
    }

    fn open_and_untold(&self) -> BoxFuture<'_, Vec<BuildNote>> {
        Box::pin(async { Vec::new() })
    }
}

impl TutorHost for MockHost {
    fn read_conversation<'a>(
        &'a self,
        conversation_id: &'a str,
        around_message_id: Option<&'a str>,
        _window: usize,
    ) -> BoxFuture<'a, Result<ConversationWindow, TutorError>> {
        Box::pin(async move {
            Ok(ConversationWindow {
                conversation_id: conversation_id.to_string(),
                title: format!("around {}", around_message_id.unwrap_or("latest")),
                total_messages: 0,
                messages: Vec::new(),
            })
        })
    }

    fn search_conversations<'a>(
        &'a self,
        query: Option<&'a str>,
        _explainer_id: Option<&'a str>,
        _limit: usize,
    ) -> BoxFuture<'a, Result<Vec<ConversationMatch>, TutorError>> {
        Box::pin(async move {
            Ok(vec![ConversationMatch {
                conversation_id: "chat_found".to_string(),
                title: query.unwrap_or_default().to_string(),
                updated_at: 0,
                message_id: None,
                snippet: String::new(),
                linked_explainers: Vec::new(),
            }])
        })
    }

    fn builds(&self) -> Option<&dyn BuildQueue> {
        self.queue.as_deref().map(|q| q as &dyn BuildQueue)
    }

    fn load_arc(&self) -> BoxFuture<'_, Option<tutor::Arc>> {
        let arc = self.state.lock().unwrap().arc.clone();
        Box::pin(async move { arc })
    }

    fn save_arc(&self, arc: &tutor::Arc) -> BoxFuture<'_, ()> {
        self.state.lock().unwrap().arc = Some(arc.clone());
        Box::pin(async {})
    }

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
                recent_explainers: vec![
                    ExplainerSummary {
                        id: "exp_keep".to_string(),
                        slug: "standing-waves".to_string(),
                        title: "Standing Waves".to_string(),
                        kind: ExplainerKind::Explainer,
                        difficulty: Difficulty::Intermediate,
                        summary: "Core standing waves lesson".to_string(),
                        subject_id: Some("subj_phys".to_string()),
                        subject_name: Some("Physics".to_string()),
                        subject_color: Some("#F7D16C".to_string()),
                        topic_id: Some("top_waves".to_string()),
                        topic_name: Some("Waves".to_string()),
                        tags: vec!["waves".to_string()],
                        pinned: false,
                        mastery_score: 0.5,
                        current_version: 1,
                        due_cards: 0,
                        created_at: 0,
                        updated_at: 0,
                        last_studied_at: None,
                    },
                    ExplainerSummary {
                        id: "exp_dup_1".to_string(),
                        slug: "standing-waves-copy".to_string(),
                        title: "Standing Waves (Copy)".to_string(),
                        kind: ExplainerKind::Explainer,
                        difficulty: Difficulty::Intermediate,
                        summary: "Duplicate draft".to_string(),
                        subject_id: Some("subj_phys".to_string()),
                        subject_name: Some("Physics".to_string()),
                        subject_color: Some("#F7D16C".to_string()),
                        topic_id: Some("top_waves".to_string()),
                        topic_name: Some("Waves".to_string()),
                        tags: Vec::new(),
                        pinned: false,
                        mastery_score: 0.0,
                        current_version: 1,
                        due_cards: 0,
                        created_at: 0,
                        updated_at: 0,
                        last_studied_at: None,
                    },
                ],
                stats: Some(StudyStats {
                    total_explainers: 1,
                    total_subjects: 1,
                    total_flashcards: 4,
                    due_flashcards: 2,
                    average_mastery: 0.5,
                    total_quizzes_taken: 1,
                }),
                syllabus: None,
                active_misconceptions: Vec::new(),
                recent_formats: Vec::new(),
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
                rerouted: None,
                rendered: None,
            };
            guard.created_explainers.push(req);
            Ok(res)
        })
    }

    fn patch_explainer(
        &self,
        req: PatchExplainerRequest,
    ) -> BoxFuture<'_, Result<ExplainerWriteResult, TutorError>> {
        let state = self.state.clone();
        Box::pin(async move {
            let explainer_id = req.explainer_id.clone();
            let title = req.title.clone().unwrap_or_else(|| "Patched".to_string());
            state.lock().unwrap().patched_explainers.push(req);
            Ok(ExplainerWriteResult {
                explainer_id,
                slug: "patched".to_string(),
                title,
                version: 2,
                subject_name: None,
                topic_name: None,
                rerouted: None,
                rendered: None,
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
                rerouted: None,
                rendered: None,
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
        let state = self.state.clone();
        Box::pin(async move {
            state.lock().unwrap().organize_requests.push(req.clone());
            Ok(match req.action {
                tutor::tools::OrganizeLibraryAction::DeleteItem => {
                    OrganizeLibraryResult::DeleteItem {
                        deleted_id: req.explainer_id.unwrap_or_else(|| "exp_dup_1".to_string()),
                        deleted_title: "Standing Waves (Copy)".to_string(),
                    }
                }
                _ => OrganizeLibraryResult::UpdateItem {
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
                },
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
        let state = self.state.clone();
        let origin_chat = self.origin_chat.clone();
        Box::pin(async move {
            let (title, slug, html) = {
                let guard = state.lock().unwrap();
                if let Some(idx) = id
                    .strip_prefix("stage_exp_")
                    .and_then(|n| n.parse::<usize>().ok())
                    .and_then(|n| n.checked_sub(1))
                    .and_then(|i| guard.saved_stages.get(i))
                {
                    (
                        idx.title.clone(),
                        format!("live-stage-{}", id.strip_prefix("stage_exp_").unwrap_or("1")),
                        idx.html.clone(),
                    )
                } else {
                    (
                        "Sample".to_string(),
                        "sample".to_string(),
                        "<!doctype html><html><body>hi</body></html>".to_string(),
                    )
                }
            };
            Ok(ExplainerReadResult {
                detail: ExplainerDetail {
                    summary: ExplainerSummary {
                        id: id.clone(),
                        slug,
                        title,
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
                    origin_chat,
                },
                html,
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
                misconceptions_recorded: req.misconceptions.len(),
                misconceptions_resolved: req.resolved_misconceptions.len(),
            };
            guard.mastery_logs.push(req);
            Ok(res)
        })
    }

    fn save_stage_session(
        &self,
        req: SaveStageSessionRequest,
    ) -> BoxFuture<'_, Result<Option<ExplainerWriteResult>, TutorError>> {
        let state = self.state.clone();
        Box::pin(async move {
            let mut guard = state.lock().unwrap();
            let version = (guard.saved_stages.len() as i64) + 1;
            let res = ExplainerWriteResult {
                explainer_id: format!("stage_exp_{version}"),
                slug: format!("live-stage-{version}"),
                title: req.title.clone(),
                version,
                subject_name: None,
                topic_name: None,
                rerouted: None,
                rendered: None,
            };
            guard.saved_stages.push(req);
            Ok(Some(res))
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
async fn mock_local_engine_sse_end_to_end_multimodal_tool_burst_compact_results_and_self_repair() {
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
                                    "name":"make",
                                    "arguments":"{\"kind\":\"lesson\",\"title\":\"Standing Waves\",\"html\":\"<div>broken"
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
                "kind": "lesson",
                "title": "Standing Wave Harmonics",
                "summary": "Explore nodes, antinodes, and resonant modes interactively.",
                "subject": "Physics",
                "topic": "Waves",
                "tags": ["waves", "harmonics"],
                "html": large_html_for_server,
            })
            .to_string();

            let flashcards_args = json!({
                "kind": "flashcards",
                "title": "Harmonics Recall Cards",
                "subject": "Physics",
                "topic": "Waves",
                "cards": [{
                    "front": "How many nodes exist in the fundamental standing wave (excluding endpoints)?",
                    "back": "0 (nodes exist only at the fixed ends)."
                }]
            })
            .to_string();

            let resp_head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n";
            sock.write_all(resp_head.as_bytes()).await.unwrap();
            sock.write_all(b": keepalive\n\n").await.unwrap();
            sock.write_all(
                sse_data(&json!({"choices":[{"delta":{"reasoning_content":"Fixing JSON and creating flashcards."},"finish_reason":null}]})).as_bytes(),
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
                                    "function":{"name":"make","arguments":explainer_args}
                                },
                                {
                                    "index":1,
                                    "id":"call_cards_3",
                                    "type":"function",
                                    "function":{"name":"make","arguments":flashcards_args}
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
            trail: Vec::new(),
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
        Some("Inspecting uploaded wave diagram. \nFixing JSON and creating flashcards.")
    );
    assert_eq!(output.tool_calls.len(), 3);
    assert!(!output.tool_calls[0].ok);
    assert!(output.tool_calls[1].ok);
    assert!(output.tool_calls[2].ok);
    assert_eq!(output.updated_explainer_ids, vec!["exp_1", "deck_1"]);

    // 2. Verify host received sanitized explainer HTML + companion flashcards deck.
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

        assert_eq!(state.created_flashcards.len(), 1);
        assert!(state.created_flashcards[0].deck_html.as_deref().unwrap_or("").contains("<didactum-flashcards"));
    }

    // 3. Verify requests sent to mock local engine (headers, multimodal image_url, deterministic tools, compact tool results).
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
            json!(protocol::constants::local_engine_defaults::DEFAULT_MAX_TOKENS)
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
            TutorStreamEvent::Drafting { .. } => "drafting",
            TutorStreamEvent::StageOps { .. } => "stage_ops",
            TutorStreamEvent::ExplainerUpdated { .. } => "explainer_updated",
            TutorStreamEvent::LibraryChanged { .. } => "library_changed",
            TutorStreamEvent::Heartbeat { .. } => "heartbeat",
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
            "drafting",
            "tool_started",
            "tool_finished_err",
            "thinking",
            "drafting",
            "drafting",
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
            trail: Vec::new(),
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

#[tokio::test]
async fn external_turn_executes_multiple_didactum_tool_organize_library_calls_with_live_outline_ids()
{
    let host = MockHost::default();
    let (tx, mut rx) = mpsc::unbounded_channel();
    let captured_system = Arc::new(Mutex::new(String::new()));
    let sys_sink = Arc::clone(&captured_system);
    let captured_user = Arc::new(Mutex::new(String::new()));
    let user_sink = Arc::clone(&captured_user);

    let output = tutor::run_external_turn_with_callbacks(
        TurnRequest {
            conversation_id: "conv_ext_tools".to_string(),
            history: Vec::new(),
            user_text: "Delete the duplicate Standing Waves draft and rename the main one."
                .to_string(),
            attachments: Vec::new(),
            active_explainer: None,
            trail: Vec::new(),
            cancel: CancelToken::new(),
        },
        &host,
        &tx,
        move |system_prompt, user_prompt, mut emit| {
            let sys_sink = Arc::clone(&sys_sink);
            let user_sink = Arc::clone(&user_sink);
            async move {
                *sys_sink.lock().unwrap() = system_prompt;
                *user_sink.lock().unwrap() = user_prompt;
                for chunk in [
                    "Cleaned up your library! ",
                    "<didactum_",
                    r#"tool>{"name":"organize_library","arguments":{"action":"delete_item","explainer_id":"exp_dup_1"}}</didactum_"#,
                    "tool>",
                    r#"<didactum_tool>{"name":"organize_library","arguments":{"action":"update_item","explainer_id":"exp_keep","title":"Standing Waves Masterclass"}}</didactum_tool>"#,
                    r#"<didactum_tool>{"name":"make","arguments":{"kind":"lesson","update":"exp_keep","title":"Standing Waves Masterclass","html":"<!doctype html><html><body><h1>Masterclass</h1><canvas></canvas></body></html>"}}</didactum_tool>"#,
                    "Everything is tidy now.",
                ] {
                    emit(tutor::ExternalDelta::Text(chunk.to_string()));
                }
                Ok(tutor::ExternalTurnResult::default())
            }
        },
    )
    .await
    .expect("external turn succeeds");

    // 1. Tier-0 system prompt stays strictly static while Tier-2 user prompt carries live outline IDs.
    let sys = captured_system.lock().unwrap().clone();
    let usr = captured_user.lock().unwrap().clone();
    assert!(sys.contains("<didactum_tool>"), "missing didactum_tool protocol note");
    assert!(!sys.contains("subject_id=subj_phys"), "mutable library outline must not sit in Tier-0 system");
    assert!(usr.contains("subject_id=subj_phys"), "missing subject_id in Tier-2 outline:\n{usr}");
    assert!(usr.contains("topic_id=top_waves"), "missing topic_id in Tier-2 outline:\n{usr}");
    assert!(usr.contains("explainer_id=exp_keep"), "missing explainer_id in Tier-2 outline:\n{usr}");
    assert!(usr.contains("explainer_id=exp_dup_1"), "missing duplicate explainer_id:\n{usr}");

    // 2. Visible chat text has zero leaked JSON or XML tags.
    assert_eq!(output.content, "Cleaned up your library! Everything is tidy now.");
    assert!(!output.content.contains("didactum_tool") && !output.content.contains("delete_item"));
    assert_eq!(output.tool_calls.len(), 3);
    assert!(output.tool_calls.iter().all(|r| r.ok), "{:?}", output.tool_calls);
    assert_eq!(output.updated_explainer_ids, vec!["exp_keep"]);

    // 3. Host received delete_item, update_item, and patched explainer.
    {
        let st = host.state.lock().unwrap();
        assert_eq!(st.organize_requests.len(), 2);
        assert_eq!(st.organize_requests[0].action, tutor::tools::OrganizeLibraryAction::DeleteItem);
        assert_eq!(st.organize_requests[0].explainer_id.as_deref(), Some("exp_dup_1"));
        assert_eq!(st.organize_requests[1].action, tutor::tools::OrganizeLibraryAction::UpdateItem);
        assert_eq!(st.organize_requests[1].explainer_id.as_deref(), Some("exp_keep"));
        assert_eq!(st.organize_requests[1].title.as_deref(), Some("Standing Waves Masterclass"));
        assert_eq!(st.patched_explainers.len(), 1);
        assert_eq!(st.patched_explainers[0].explainer_id, "exp_keep");
    }

    // 4. Streamed events emitted ToolStarted, ToolFinished, ExplainerUpdated, LibraryChanged, and clean TextDelta.
    let mut streamed_text = String::new();
    let mut library_changed_count = 0usize;
    let mut explainer_updated_count = 0usize;
    while let Ok(ev) = rx.try_recv() {
        match ev {
            TutorStreamEvent::TextDelta { delta, .. } => streamed_text.push_str(&delta),
            TutorStreamEvent::LibraryChanged { .. } => library_changed_count += 1,
            TutorStreamEvent::ExplainerUpdated { .. } => explainer_updated_count += 1,
            _ => {}
        }
    }
    assert_eq!(streamed_text, "Cleaned up your library! Everything is tidy now.");
    assert_eq!(library_changed_count, 3);
    assert_eq!(explainer_updated_count, 1);

    // 5. Unclosed <didactum_tool> block on max-tokens cutoff emits a friendly note instead of silently dropping.
    let mut filter = tutor::engine::ExternalActionFilter::new();
    let mut emitted = String::new();
    filter.push("Working on it.<didactum_tool>{\"name\":\"organize_library\",\"arg", |s| {
        emitted.push_str(&s)
    });
    let (visible, actions) = filter.finish(|s| emitted.push_str(&s));
    assert!(actions.is_empty());
    assert!(visible.starts_with("Working on it."));
    assert!(visible.contains("cut off before finishing"), "{visible}");
    assert!(!visible.contains("organize_library"), "truncated JSON must never leak: {visible}");
    assert_eq!(emitted, visible);
}

#[tokio::test]
async fn inkling_run_turn_recovers_from_http_400_image_rejection_by_retrying_text_only() {
    let error_bodies = [
        r#"{"error":{"message":"image_url does not contain a decodable image.","type":"invalid_request_error","param":"image_url","code":null}}"#,
        r#"{"error":{"message":"Image, video and audio input are not supported while this model runs on a cluster. The cluster serves its text model only."}}"#,
    ];

    for (case_idx, err_body) in error_bodies.iter().enumerate() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let captured = Arc::new(Mutex::new(Vec::<CapturedRequest>::new()));
        let req_sink = Arc::clone(&captured);
        let err_payload = (*err_body).to_string();

        let server_task = tokio::spawn(async move {
            // Attempt 1: reject image payload with HTTP 400.
            {
                let (mut sock, _) = listener.accept().await.unwrap();
                let req = read_http_request(&mut sock).await;
                req_sink.lock().unwrap().push(req);
                let resp = format!(
                    "HTTP/1.1 400 Bad Request\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    err_payload.len(),
                    err_payload
                );
                sock.write_all(resp.as_bytes()).await.unwrap();
                let _ = sock.shutdown().await;
            }
            // Attempt 2: text-only retry succeeds.
            {
                let (mut sock, _) = listener.accept().await.unwrap();
                let req = read_http_request(&mut sock).await;
                req_sink.lock().unwrap().push(req);
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n{}data: [DONE]\n\n",
                    sse_data(&json!({"choices":[{"delta":{"content":"Using your OCR text, Ohm's law is V = IR."},"finish_reason":"stop"}]}))
                );
                sock.write_all(resp.as_bytes()).await.unwrap();
                let _ = sock.shutdown().await;
            }
        });

        let client = InklingClient::new(InklingClientConfig::new(
            format!("http://{addr}"),
            "key",
            "qwen4-cluster",
        ));
        let engine = TutorEngine::new(client);
        let host = MockHost::default();
        let (tx, mut rx) = mpsc::unbounded_channel();

        let attachment = ProcessedAttachment {
            filename: "whiteboard.jpg".to_string(),
            mime_type: "image/jpeg".to_string(),
            kind: AttachmentKind::Image,
            sha256: "11".repeat(32),
            byte_size: 256,
            extracted_text: Some("Tier-0 ANE OCR: Ohm's law V = IR".to_string()),
            page_count: None,
            image_data_uris: vec![
                "".to_string(),
                "not-a-data-uri".to_string(),
                "data:image/jpeg;base64,".to_string(),
                "data:image/jpeg;base64,/9j/4AAQSkZJRg==".to_string(),
            ],
            normalized_bytes: None,
        };

        let out = engine
            .run_turn(
                TurnRequest {
                    conversation_id: format!("conv_vision_400_{case_idx}"),
                    history: Vec::new(),
                    user_text: "Summarize the whiteboard photo.".to_string(),
                    attachments: vec![attachment],
                    active_explainer: None,
            trail: Vec::new(),
                    cancel: CancelToken::new(),
                },
                &host,
                &tx,
            )
            .await
            .expect("HTTP 400 image rejection should auto-recover text-only");

        server_task.await.unwrap();
        assert_eq!(out.content, "Using your OCR text, Ohm's law is V = IR.");

        while let Ok(ev) = rx.try_recv() {
            assert!(
                !matches!(ev, TutorStreamEvent::Error { .. }),
                "recovered HTTP 400 must not emit TutorStreamEvent::Error"
            );
        }

        let reqs = captured.lock().unwrap();
        assert_eq!(reqs.len(), 2, "expected 1 failed multimodal attempt + 1 text-only retry");

        // Attempt 1 serialized ONLY the 1 valid image URI (empty/malformed URIs were dropped).
        let parts_first = reqs[0].json_body["messages"][1]["content"]
            .as_array()
            .expect("first attempt is multimodal");
        assert_eq!(parts_first.len(), 2);
        assert_eq!(parts_first[1]["type"], "image_url");

        // Attempt 2 stripped all image_url parts while preserving verbatim Tier-0 ANE OCR text.
        let retry_content = reqs[1].json_body["messages"][1]["content"]
            .as_str()
            .expect("retry collapses to pure text content");
        assert!(retry_content.contains("Tier-0 ANE OCR: Ohm's law V = IR"));
        assert!(!reqs[1].raw_body.contains("image_url"));
    }
}

#[tokio::test]
async fn stalled_non_200_error_body_respects_cancel_token_immediately() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let server_task = tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        let _req = read_http_request(&mut sock).await;
        // Advertise a 4096-byte 502 error body, send 16 bytes, then stall.
        let partial = "HTTP/1.1 502 Bad Gateway\r\nContent-Type: text/plain\r\nContent-Length: 4096\r\n\r\nupstream stalled";
        let _ = sock.write_all(partial.as_bytes()).await;
        let mut discard = [0u8; 64];
        let _ = tokio::time::timeout(Duration::from_secs(6), sock.read(&mut discard)).await;
    });

    let client = InklingClient::new(InklingClientConfig::new(
        format!("http://{addr}"),
        "key",
        "inkling-local",
    ));
    let cancel = CancelToken::new();
    let trigger = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(50)).await;
        trigger.cancel();
    });

    let start = std::time::Instant::now();
    let res = client
        .stream_chat_completion(
            &[tutor::ChatCompletionMessage::user_text("hi")],
            &[],
            &cancel,
            |_| {},
        )
        .await;

    assert!(matches!(res, Err(TutorError::Cancelled)), "got {res:?}");
    assert!(
        start.elapsed() < Duration::from_secs(1),
        "stalled 5xx error body must cancel immediately, took {:?}",
        start.elapsed()
    );
    let _ = server_task.await;
}

/// Loopback SSE stub: the Nth request gets the Nth body (the last one repeats), then EOF.
async fn spawn_sse_script(bodies: Vec<String>) -> (String, Arc<Mutex<Vec<Value>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&seen);
    tokio::spawn(async move {
        for idx in 0..=usize::MAX {
            let (mut sock, _) = listener.accept().await.unwrap();
            let req = read_http_request(&mut sock).await;
            sink.lock().unwrap().push(req.json_body);
            let head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n";
            let body = &bodies[idx.min(bodies.len() - 1)];
            let _ = sock.write_all(format!("{head}{body}").as_bytes()).await;
            let _ = sock.shutdown().await;
        }
    });
    (url, seen)
}

fn sse_reply(delta: Value, finish: &str) -> String {
    let chunk = json!({"choices":[{"delta": delta, "finish_reason": finish}]});
    format!("{}data: [DONE]\n\n", sse_data(&chunk))
}

async fn run_against(
    engine: TutorEngine,
    history: Vec<ChatMessage>,
) -> (Result<TurnOutput, TutorError>, Vec<TutorStreamEvent>) {
    let (tx, mut rx) = mpsc::unbounded_channel();
    let req = TurnRequest {
        conversation_id: "conv".to_string(),
        history,
        user_text: "Explain resonance".to_string(),
        attachments: Vec::new(),
        active_explainer: None,
            trail: Vec::new(),
        cancel: CancelToken::new(),
    };
    let host = MockHost::default();
    let res = tokio::time::timeout(Duration::from_secs(5), engine.run_turn(req, &host, &tx))
        .await
        .expect("turn must not hang");
    let events = std::iter::from_fn(|| rx.try_recv().ok()).collect();
    (res, events)
}

fn engine_at(url: &str) -> TutorEngine {
    TutorEngine::new(InklingClient::new(InklingClientConfig::new(url, "", "m")))
}

fn saw_done(events: &[TutorStreamEvent]) -> bool {
    events.iter().any(|e| matches!(e, TutorStreamEvent::Done { .. }))
}

#[tokio::test]
async fn a_stream_that_errors_or_ends_early_is_never_saved_as_a_complete_reply() {
    let partial = sse_data(&json!({"choices":[{"delta":{"content":"Half an ans"}}]}));
    let error = sse_data(&json!({"error":{"message":"metal: out of memory","type":"server_error"}}));
    let cases = [
        (format!("{partial}{error}data: [DONE]\n\n"), "metal: out of memory"),
        (partial.clone(), "stream ended early"),
        (String::new(), "stream ended early"),
    ];
    for (body, expected) in cases {
        let (url, _) = spawn_sse_script(vec![body]).await;
        let (res, events) = run_against(engine_at(&url), Vec::new()).await;
        let err = res.expect_err(expected);
        assert!(err.to_string().contains(expected), "{err}");
        assert!(!saw_done(&events));
    }
}

#[tokio::test]
async fn a_stalled_stream_times_out_even_behind_keepalives() {
    let ms = Duration::from_millis;
    // (frame repeated every 40 ms after the headers, expected reason)
    let output = sse_data(&json!({"choices":[{"delta":{"content":"Hi"}}]}));
    let keepalive = sse_data(&json!({"choices":[{"delta":{"role":"assistant","content":""}}]}));
    let cases = [
        (String::new(), None, "sent nothing"),
        (output, None, "went silent"),
        (String::new(), Some(keepalive), "no progress"),
    ];
    for (first, repeat, expected) in cases {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let _ = read_http_request(&mut sock).await;
            let head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\n";
            let _ = sock.write_all(format!("{head}{first}").as_bytes()).await;
            loop {
                tokio::time::sleep(ms(40)).await;
                if let Some(frame) = &repeat {
                    let _ = sock.write_all(frame.as_bytes()).await;
                }
            }
        });
        let mut cfg = InklingClientConfig::new(url, "", "m");
        cfg.timeouts = StreamTimeouts { first_byte: ms(300), idle: ms(200), stall: ms(600) };
        let (res, events) = run_against(TutorEngine::new(InklingClient::new(cfg)), Vec::new()).await;
        server.abort();
        match res {
            Err(TutorError::Timeout(reason)) => assert!(reason.contains(expected), "{reason}"),
            other => panic!("expected a timeout ({expected}), got {other:?}"),
        }
        assert!(!saw_done(&events));
    }
}

#[tokio::test]
async fn a_think_only_reply_is_retried_without_thinking_and_never_ends_blank() {
    let think_only = sse_reply(json!({"content":"<think>hmm</think>"}), "stop");
    let answer = sse_reply(json!({"content":"Resonance is..."}), "stop");
    let deep_engine = |url: &str| {
        let cfg = InklingClientConfig::new(url, "", "m").with_thinking(true);
        TutorEngine::new(InklingClient::new(cfg)).with_max_turns(1)
    };

    let (url, seen) = spawn_sse_script(vec![think_only.clone(), answer]).await;
    let (res, _) = run_against(deep_engine(&url), Vec::new()).await;
    assert_eq!(res.unwrap().content, "Resonance is...");
    let thinking: Vec<Value> = seen
        .lock()
        .unwrap()
        .iter()
        .map(|b| b["chat_template_kwargs"]["enable_thinking"].clone())
        .collect();
    assert_eq!(thinking, [json!(true), json!(false)]);

    let (url, seen) = spawn_sse_script(vec![think_only]).await;
    let (res, events) = run_against(deep_engine(&url), Vec::new()).await;
    assert!(res.is_err(), "{res:?}");
    assert!(!saw_done(&events));
    assert_eq!(seen.lock().unwrap().len(), 2, "exactly one retry");

    // External CLI providers: a run that produced nothing is an error too.
    let (tx, _rx) = mpsc::unbounded_channel();
    let req = TurnRequest {
        conversation_id: "conv".to_string(),
        history: Vec::new(),
        user_text: "hi".to_string(),
        attachments: Vec::new(),
        active_explainer: None,
            trail: Vec::new(),
        cancel: CancelToken::new(),
    };
    let host = MockHost::default();
    let res = tutor::run_external_turn_with_callbacks(req, &host, &tx, |_, _, _| async {
        Ok(tutor::ExternalTurnResult::default())
    })
    .await;
    assert!(matches!(res, Err(TutorError::EmptyReply)), "{res:?}");
}

#[tokio::test]
async fn running_out_of_tool_turns_keeps_the_text_and_the_tool_records() {
    let call = json!({"content":"Checking your library.","tool_calls":[{"index":0,"id":"c1",
        "type":"function","function":{"name":"search_library","arguments":"{\"query\":\"waves\"}"}}]});
    let (url, _) = spawn_sse_script(vec![sse_reply(call, "tool_calls")]).await;
    let (res, events) = run_against(engine_at(&url).with_max_turns(2), Vec::new()).await;
    let out = res.expect("work so far is kept");
    assert!(out.content.starts_with("Checking your library."), "{}", out.content);
    assert!(out.content.contains("limit of steps"), "{}", out.content);
    assert_eq!(out.tool_calls.len(), 2);
    assert!(saw_done(&events));
}

#[tokio::test]
async fn a_long_lopsided_history_is_trimmed_to_budget_and_strictly_alternates() {
    // 200 messages, ~400k chars, with doubled user turns and an unanswered one at the end.
    let history: Vec<ChatMessage> = (0..200)
        .map(|i| ChatMessage {
            id: format!("m{i}"),
            conversation_id: "conv".to_string(),
            role: if i % 4 == 2 { "assistant" } else { "user" }.to_string(),
            content: format!("message-{i} {}", "x".repeat(2000)),
            reasoning: None,
            tool_calls: Vec::new(),
            attachments: Vec::new(),
            created_at: i,
        })
        .collect();
    let (url, seen) = spawn_sse_script(vec![sse_reply(json!({"content":"ok"}), "stop")]).await;
    run_against(engine_at(&url), history).await.0.unwrap();

    let body = seen.lock().unwrap()[0].clone();
    let messages = body["messages"].as_array().unwrap();
    let turns = &messages[1..];
    for (i, m) in turns.iter().enumerate() {
        assert_eq!(m["role"], if i % 2 == 0 { "user" } else { "assistant" }, "turn {i}");
    }
    assert_eq!(turns.last().unwrap()["role"], "user");
    let sent: String = turns.iter().map(|m| m["content"].as_str().unwrap()).collect();
    assert!(sent.len() < 66_000, "history over budget: {}", sent.len());
    assert!(sent.len() > 40_000, "trimmed too hard: {}", sent.len());
    assert!(sent.contains("message-199 ") && !sent.contains("message-0 "));
    let last_user = turns.last().unwrap()["content"].as_str().unwrap();
    assert!(last_user.contains("Explain resonance"), "current user turn must include user text");
    assert!(last_user.contains("[LEARNER PROFILE]"), "current user turn carries Tier-2 ephemeral tail");

    // One reply bigger than the whole budget keeps its end, on a character boundary.
    let huge = ChatMessage {
        id: "big".to_string(),
        conversation_id: "conv".to_string(),
        role: "assistant".to_string(),
        content: format!("{}THE-END", "é".repeat(70_000)),
        reasoning: None,
        tool_calls: Vec::new(),
        attachments: Vec::new(),
        created_at: 0,
    };
    run_against(engine_at(&url), vec![huge]).await.0.unwrap();
    let body = seen.lock().unwrap()[1].clone();
    assert_eq!(body["messages"][1]["role"], "user");
    let kept = body["messages"][2]["content"].as_str().unwrap();
    assert!(kept.chars().count() == 64_000 && kept.ends_with("THE-END"));
}

/// Issue #64: a keyless client must not invent a bearer. A local engine that has a key refuses a
/// made-up one with 401; one without a key must see no Authorization header at all.
#[tokio::test]
async fn keyless_client_sends_no_authorization_header() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server_task = tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        let req = read_http_request(&mut sock).await;
        let headers = req.headers.to_ascii_lowercase();
        let resp = if headers.contains("authorization:") {
            let body = r#"{"error":{"message":"Invalid API key","type":"authentication_error"}}"#;
            format!("HTTP/1.1 401 Unauthorized\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len())
        } else {
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n\
             data: {\"choices\":[{\"delta\":{\"content\":\"Hello\"},\"finish_reason\":\"stop\"}]}\n\n\
             data: [DONE]\n\n"
                .to_string()
        };
        sock.write_all(resp.as_bytes()).await.unwrap();
        let _ = sock.shutdown().await;
        headers
    });

    let client = InklingClient::new(InklingClientConfig::new(
        format!("http://{addr}"),
        "",
        "qwen4-local",
    ));
    let engine = TutorEngine::new(client);
    let host = MockHost::default();
    let (tx, _rx) = mpsc::unbounded_channel();
    let output = engine
        .run_turn(
            TurnRequest {
                conversation_id: "conv_keyless".to_string(),
                history: Vec::new(),
                user_text: "Hi".to_string(),
                attachments: Vec::new(),
                active_explainer: None,
            trail: Vec::new(),
                cancel: CancelToken::new(),
            },
            &host,
            &tx,
        )
        .await
        .expect("a keyless local engine answers a keyless client");

    let headers = server_task.await.unwrap();
    assert!(!headers.contains("authorization:"), "{headers}");
    assert!(output.content.contains("Hello"));
}

/// Loopback stub: the Nth request gets the Nth raw response; `None` wedges without a byte.
async fn spawn_raw_script(responses: Vec<Option<String>>) -> (String, Arc<Mutex<Vec<Value>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&seen);
    tokio::spawn(async move {
        let mut wedged = Vec::new();
        for response in responses {
            let (mut sock, _) = listener.accept().await.unwrap();
            let req = read_http_request(&mut sock).await;
            sink.lock().unwrap().push(req.json_body);
            match response {
                Some(response) => {
                    let _ = sock.write_all(response.as_bytes()).await;
                    let _ = sock.shutdown().await;
                }
                None => wedged.push(sock),
            }
        }
        std::future::pending::<()>().await;
    });
    (url, seen)
}

fn http_error(status: u16) -> Option<String> {
    Some(format!("HTTP/1.1 {status} X\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"))
}

fn http_sse(body: String) -> Option<String> {
    Some(format!("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n{body}"))
}

/// A turn with a tool round done, whose second request fails with `failure`, then works.
async fn mid_turn_failure(failure: Option<String>) -> (Result<TurnOutput, TutorError>, Vec<RecoveryCause>, usize) {
    let call = json!({"tool_calls":[{"index":0,"id":"c1","type":"function",
        "function":{"name":"search_library","arguments":"{\"query\":\"waves\"}"}}]});
    let (url, seen) = spawn_raw_script(vec![
        http_sse(sse_reply(call, "tool_calls")),
        failure,
        http_sse(sse_reply(json!({"content":"Resonance is..."}), "stop")),
    ])
    .await;
    let causes = Arc::new(Mutex::new(Vec::new()));
    let (sink, back) = (Arc::clone(&causes), url.clone());
    let mut cfg = InklingClientConfig::new(url, "", "m");
    cfg.timeouts.first_byte = Duration::from_millis(200);
    let engine = TutorEngine::new(InklingClient::new(cfg)).with_endpoint_recovery(Box::new(move |cause| {
        sink.lock().unwrap().push(cause);
        let url = back.clone();
        Box::pin(async move { Some((url, String::new())) })
    }));
    let (res, _) = run_against(engine, Vec::new()).await;
    let causes = causes.lock().unwrap().clone();
    let requests = seen.lock().unwrap().len();
    (res, causes, requests)
}

#[tokio::test]
async fn a_request_that_fails_before_any_output_is_recovered_mid_turn() {
    use RecoveryCause::{OutOfMemory, Unready};
    let cases = [
        ("500", http_error(500), Unready),
        ("502", http_error(502), Unready),
        ("504", http_error(504), Unready),
        ("507", http_error(507), OutOfMemory),
        ("dropped before headers", Some(String::new()), Unready),
        ("dropped before output", http_sse(String::new()), Unready),
        ("wedged", None, Unready),
    ];
    for (name, failure, cause) in cases {
        let (res, causes, requests) = mid_turn_failure(failure).await;
        let out = res.unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(out.content, "Resonance is...", "{name}");
        assert_eq!(out.tool_calls.len(), 1, "{name}: the finished tool is not run again");
        assert_eq!((causes, requests), (vec![cause], 3), "{name}");
    }

    // A refusal that would only repeat is not sent again.
    let (res, causes, requests) = mid_turn_failure(http_error(401)).await;
    assert!(res.is_err());
    assert_eq!((causes, requests), (Vec::new(), 2));

    // A wedged server cannot hold a learner for longer than this.
    let bounds = StreamTimeouts::default();
    assert!(bounds.first_byte <= Duration::from_secs(15));
    assert!(bounds.idle <= Duration::from_secs(30));
    assert!(bounds.stall <= Duration::from_secs(90));
}

#[tokio::test]
async fn a_reply_the_learner_has_started_reading_is_never_sent_twice() {
    let partial = sse_data(&json!({"choices":[{"delta":{"content":"Half an ans"}}]}));
    let (url, seen) = spawn_raw_script(vec![http_sse(partial), http_sse(String::new())]).await;
    let back = url.clone();
    let engine = engine_at(&url).with_endpoint_recovery(Box::new(move |_| {
        let url = back.clone();
        Box::pin(async move { Some((url, String::new())) })
    }));
    let (res, _) = run_against(engine, Vec::new()).await;
    assert!(res.is_err(), "{res:?}");
    assert_eq!(seen.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn live_stage_streams_ops_before_close_and_persists_self_contained_html() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let release = Arc::new(tokio::sync::Notify::new());
    let release_srv = Arc::clone(&release);

    let server = tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        let _req = read_http_request(&mut sock).await;
        sock.write_all(
            b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n",
        )
        .await
        .unwrap();
        let part1 = "<st";
        let part2 = "age>\nscene \"Pendulum\"\nput pivot \"Pivot\" as:anchor\nput bob \"Bob\" below:pivot feel:heavy\nbeat wait:bob\n";
        for chunk in [part1, part2] {
            let ev = sse_data(&json!({"choices":[{"delta":{"content": chunk}}]}));
            sock.write_all(ev.as_bytes()).await.unwrap();
            sock.flush().await.unwrap();
        }
        // Hold the SSE stream open BEFORE `</stage>` so the test proves ops stream live.
        release_srv.notified().await;
        let part3 = "</stage>\nDrag the bob to make a guess.";
        let ev3 = sse_data(&json!({"choices":[{"delta":{"content": part3}}]}));
        let done = sse_data(&json!({"choices":[{"delta":{},"finish_reason":"stop"}]}));
        sock.write_all(ev3.as_bytes()).await.unwrap();
        sock.write_all(done.as_bytes()).await.unwrap();
        sock.write_all(b"data: [DONE]\n\n").await.unwrap();
        sock.flush().await.unwrap();
    });

    let engine = engine_at(&format!("http://{addr}"));
    let host = MockHost::default();
    let (tx, mut rx) = mpsc::unbounded_channel();
    let host_for_task = host.clone();
    let turn_task = tokio::spawn(async move {
        engine
            .run_turn(
                TurnRequest {
                    conversation_id: "conv_stage_live".to_string(),
                    history: Vec::new(),
                    user_text: "Show me a pendulum".to_string(),
                    attachments: Vec::new(),
                    active_explainer: None,
            trail: Vec::new(),
                    cancel: CancelToken::new(),
                },
                &host_for_task,
                &tx,
            )
            .await
    });

    // Receive live StageOps WITH bet_gate BEFORE releasing `</stage>`.
    let mut pre_close_ops = Vec::new();
    let mut saw_bet_gate = false;
    let mut pre_close_text = String::new();
    tokio::time::timeout(Duration::from_secs(3), async {
        while !saw_bet_gate {
            match rx.recv().await.expect("event before close") {
                TutorStreamEvent::StageOps { delta, bet_gate, .. } => {
                    pre_close_ops.push(delta);
                    if bet_gate {
                        saw_bet_gate = true;
                    }
                }
                TutorStreamEvent::TextDelta { delta, .. } => pre_close_text.push_str(&delta),
                _ => {}
            }
        }
    })
    .await
    .expect("StageOps must stream BEFORE </stage> closes");

    assert!(!pre_close_ops.is_empty());
    assert!(saw_bet_gate, "beat wait:bob must raise bet_gate");
    assert!(pre_close_text.is_empty(), "zero <stage> text may leak into chat: {pre_close_text:?}");

    release.notify_one();
    let out = turn_task.await.unwrap().expect("turn completes");
    server.await.unwrap();

    let mut streamed_text = pre_close_text;
    let mut saw_explainer_updated = false;
    let mut saw_library_changed = false;
    while let Ok(ev) = rx.try_recv() {
        match ev {
            TutorStreamEvent::TextDelta { delta, .. } => streamed_text.push_str(&delta),
            TutorStreamEvent::ExplainerUpdated { .. } => saw_explainer_updated = true,
            TutorStreamEvent::LibraryChanged { .. } => saw_library_changed = true,
            _ => {}
        }
    }

    assert_eq!(out.content.trim(), "Drag the bob to make a guess.");
    assert_eq!(streamed_text.trim(), "Drag the bob to make a guess.");
    assert!(!out.content.contains("<stage") && !out.content.contains("put pivot"));
    assert!(saw_explainer_updated && saw_library_changed);

    let saved = host.state.lock().unwrap();
    assert_eq!(saved.saved_stages.len(), 1);
    let page = &saved.saved_stages[0];
    assert_eq!(page.title, "Pendulum");
    assert!(!page.html.contains("http://") && !page.html.contains("https://"));
    assert!(page.html.contains("text/x-didactum-stage"));
    assert!(page.html.contains("application/json"));
    assert!(stage::page::extract_stage_source(&page.html)
        .expect("stage source")
        .contains("put bob \"Bob\" below:pivot feel:heavy"));
}

#[tokio::test]
async fn mid_stage_cancel_preserves_already_emitted_ops_without_leaking_tags() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let server = tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        let _req = read_http_request(&mut sock).await;
        sock.write_all(
            b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n",
        )
        .await
        .unwrap();
        let chunk = "<stage>\nscene \"Wave\"\nput crest \"Crest\"\nput trough \"Trough\" right-of:crest\n";
        let ev = sse_data(&json!({"choices":[{"delta":{"content": chunk}}]}));
        sock.write_all(ev.as_bytes()).await.unwrap();
        sock.flush().await.unwrap();
        let mut discard = [0u8; 32];
        let _ = tokio::time::timeout(Duration::from_secs(5), sock.read(&mut discard)).await;
    });

    let engine = engine_at(&format!("http://{addr}"));
    let host = MockHost::default();
    let cancel = CancelToken::new();
    let cancel_trigger = cancel.clone();
    let (tx, mut rx) = mpsc::unbounded_channel();
    let host_for_task = host.clone();

    let turn_task = tokio::spawn(async move {
        engine
            .run_turn(
                TurnRequest {
                    conversation_id: "conv_stage_cancel".to_string(),
                    history: Vec::new(),
                    user_text: "Draw a wave".to_string(),
                    attachments: Vec::new(),
                    active_explainer: None,
            trail: Vec::new(),
                    cancel,
                },
                &host_for_task,
                &tx,
            )
            .await
    });

    let mut emitted_ops = Vec::new();
    let mut leaked_text = String::new();
    tokio::time::timeout(Duration::from_secs(3), async {
        while emitted_ops.is_empty() {
            match rx.recv().await.expect("stage event before cancel") {
                TutorStreamEvent::StageOps { delta, .. } => emitted_ops.push(delta),
                TutorStreamEvent::TextDelta { delta, .. } => leaked_text.push_str(&delta),
                _ => {}
            }
        }
    })
    .await
    .expect("receive ops before cancel");

    cancel_trigger.cancel();
    let res = turn_task.await.unwrap();
    assert!(matches!(res, Err(TutorError::Cancelled)), "{res:?}");
    let _ = server.await;

    while let Ok(ev) = rx.try_recv() {
        match ev {
            TutorStreamEvent::StageOps { delta, .. } => emitted_ops.push(delta),
            TutorStreamEvent::TextDelta { delta, .. } => leaked_text.push_str(&delta),
            _ => {}
        }
    }
    assert!(leaked_text.is_empty(), "cancelled <stage> must never leak chat text: {leaked_text:?}");
    let ops_json = serde_json::to_string(&emitted_ops).unwrap();
    assert!(ops_json.contains("crest") && ops_json.contains("trough"), "{ops_json}");

    let saved = host.state.lock().unwrap();
    assert_eq!(saved.saved_stages.len(), 1);
    assert!(saved.saved_stages[0].html.contains("crest"));
    assert!(saved.saved_stages[0].html.contains("trough"));
}

#[tokio::test]
async fn duplicate_consecutive_stage_blocks_deduplicate_and_unclosed_stage_does_not_leak() {
    let host = MockHost::default();
    let (tx, mut rx) = mpsc::unbounded_channel();
    let out = tutor::run_external_turn_with_callbacks(
        TurnRequest {
            conversation_id: "conv_stage_dedup".to_string(),
            history: Vec::new(),
            user_text: "Show harmonics".to_string(),
            attachments: Vec::new(),
            active_explainer: None,
            trail: Vec::new(),
            cancel: CancelToken::new(),
        },
        &host,
        &tx,
        |_sys, _user, mut emit| async move {
            for chunk in [
                "<stage>\nscene \"Harmonics\"\nput f1 \"Fundamental\"\n</stage>\n",
                "<stage>\nscene \"Harmonics\"\nput f1 \"Fundamental\"\n</stage>\n",
                "Watch the base note.",
            ] {
                emit(tutor::ExternalDelta::Text(chunk.to_string()));
            }
            Ok(tutor::ExternalTurnResult::default())
        },
    )
    .await
    .expect("dedup turn succeeds");

    let mut stage_events = Vec::new();
    let mut text = String::new();
    while let Ok(ev) = rx.try_recv() {
        match ev {
            TutorStreamEvent::StageOps { delta, .. } => stage_events.push(delta),
            TutorStreamEvent::TextDelta { delta, .. } => text.push_str(&delta),
            _ => {}
        }
    }
    let f1_count = stage_events
        .iter()
        .flat_map(|d| d["ops"].as_array().into_iter().flatten())
        .filter(|op| op["op"] == "put" && op["id"] == "f1")
        .count();
    assert_eq!(f1_count, 1, "duplicate consecutive <stage> block must emit once: {stage_events:?}");
    assert_eq!(out.content.trim(), "Watch the base note.");
    assert_eq!(text.trim(), "Watch the base note.");

    // Unclosed `<stage>` at EOF never leaks raw tags into chat.
    let mut filter = tutor::engine::ExternalActionFilter::with_stage_id("unclosed");
    let mut leaked = String::new();
    let mut ops = Vec::new();
    filter.push_with_stage(
        "Intro <stage>\nscene \"Cut\"\nput a \"A\"\n",
        |v| leaked.push_str(&v),
        |d, _| ops.push(d.clone()),
    );
    let (visible, _) = filter.finish(|tail| leaked.push_str(&tail));
    assert_eq!(visible, "Intro ");
    assert_eq!(leaked, "Intro ");
    assert!(!ops.is_empty());
}

#[tokio::test]
async fn stage_only_reply_counts_as_non_empty_saves_once_and_skips_retry() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let requests = Arc::new(AtomicUsize::new(0));
    let req_counter = Arc::clone(&requests);

    let server = tokio::spawn(async move {
        // Serve at most 2 connections so a broken retry loop would be detected rather than hang.
        for _ in 0..2 {
            let Ok(Ok((mut sock, _))) =
                tokio::time::timeout(Duration::from_millis(400), listener.accept()).await
            else {
                break;
            };
            req_counter.fetch_add(1, Ordering::SeqCst);
            let _req = read_http_request(&mut sock).await;
            let body = concat!(
                "<stage>\n",
                "scene \"Only Board\"\n",
                "put a \"Alpha\"\n",
                "</stage>"
            );
            let payload = format!(
                "{}{}data: [DONE]\n\n",
                sse_data(&json!({"choices":[{"delta":{"content": body}}]})),
                sse_data(&json!({"choices":[{"delta":{},"finish_reason":"stop"}]})),
            );
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
                payload.len()
            );
            sock.write_all(resp.as_bytes()).await.unwrap();
            sock.flush().await.unwrap();
        }
    });

    let engine = engine_at(&format!("http://{addr}"));
    let host = MockHost::default();
    let (tx, mut rx) = mpsc::unbounded_channel();
    let out = engine
        .run_turn(
            TurnRequest {
                conversation_id: "conv_stage_only".to_string(),
                history: Vec::new(),
                user_text: "Show alpha".to_string(),
                attachments: Vec::new(),
                active_explainer: None,
            trail: Vec::new(),
                cancel: CancelToken::new(),
            },
            &host,
            &tx,
        )
        .await
        .expect("stage-only reply must succeed without EmptyReply");
    server.await.unwrap();

    assert_eq!(requests.load(Ordering::SeqCst), 1, "stage-only reply must not trigger thinking-off retry");
    assert_eq!(out.turns_used, 1);
    assert_eq!(out.updated_explainer_ids, vec!["stage_exp_1"]);

    let mut stage_ids = Vec::new();
    let mut saw_done = false;
    let mut saw_error = false;
    while let Ok(ev) = rx.try_recv() {
        match ev {
            TutorStreamEvent::StageOps { delta, .. } => {
                if let Some(sid) = delta.get("stageId").and_then(|v| v.as_str()) {
                    stage_ids.push(sid.to_string());
                }
            }
            TutorStreamEvent::Done { .. } => saw_done = true,
            TutorStreamEvent::Error { .. } => saw_error = true,
            _ => {}
        }
    }
    assert!(saw_done && !saw_error);
    assert!(!stage_ids.is_empty());
    assert!(
        stage_ids.iter().all(|id| id == "stage-conv_stage_only-t1"),
        "stage ops must emit once under turn 1 only: {stage_ids:?}"
    );
    {
        let saved = host.state.lock().unwrap();
        assert_eq!(saved.saved_stages.len(), 1, "stage-only reply must save exactly once");
    }

    // External turn path must also treat a `<stage>`-only reply as non-empty.
    let ext_host = MockHost::default();
    let (etx, _erx) = mpsc::unbounded_channel();
    let ext_out = tutor::run_external_turn_with_callbacks(
        TurnRequest {
            conversation_id: "conv_stage_only_ext".to_string(),
            history: Vec::new(),
            user_text: "Show beta".to_string(),
            attachments: Vec::new(),
            active_explainer: None,
            trail: Vec::new(),
            cancel: CancelToken::new(),
        },
        &ext_host,
        &etx,
        |_sys, _user, mut emit| async move {
            emit(tutor::ExternalDelta::Text(
                "<stage>\nscene \"Ext Only\"\nput b \"Beta\"\n</stage>".to_string(),
            ));
            Ok(tutor::ExternalTurnResult::default())
        },
    )
    .await
    .expect("external stage-only reply must succeed without EmptyReply");
    assert_eq!(ext_out.updated_explainer_ids, vec!["stage_exp_1"]);
    assert_eq!(ext_host.state.lock().unwrap().saved_stages.len(), 1);
}

#[tokio::test]
#[allow(clippy::approx_constant)]
async fn stage_edit_loads_prior_source_and_patches_existing_lesson() {
    let host = MockHost::default();
    let (tx1, _rx1) = mpsc::unbounded_channel();

    // Turn 1: create initial board with `sun` and `earth`.
    let out1 = tutor::run_external_turn_with_callbacks(
        TurnRequest {
            conversation_id: "conv_stage_edit".to_string(),
            history: Vec::new(),
            user_text: "Draw sun and earth".to_string(),
            attachments: Vec::new(),
            active_explainer: None,
            trail: Vec::new(),
            cancel: CancelToken::new(),
        },
        &host,
        &tx1,
        |_sys, _user, mut emit| async move {
            emit(tutor::ExternalDelta::Text(
                "<stage>\nscene \"Orbit\"\nput sun \"Sun\"\nput earth \"Earth\" right-of sun\nput orbit \"Orbit\" as:handle min:0 max:6.28 start:1.57\n</stage>\nInitial board."
                    .to_string(),
            ));
            Ok(tutor::ExternalTurnResult::default())
        },
    )
    .await
    .expect("initial turn succeeds");
    assert_eq!(out1.updated_explainer_ids, vec!["stage_exp_1"]);

    // Turn 2: `<stage edit:stage_exp_1>` sends ONLY the changed line (active_explainer NOT set,
    // exercising the fallback loader in `persist_stage_capture`).
    let (tx2, _rx2) = mpsc::unbounded_channel();
    let _out2 = tutor::run_external_turn_with_callbacks(
        TurnRequest {
            conversation_id: "conv_stage_edit".to_string(),
            history: Vec::new(),
            user_text: "Rename earth".to_string(),
            attachments: Vec::new(),
            active_explainer: None,
            trail: Vec::new(),
            cancel: CancelToken::new(),
        },
        &host,
        &tx2,
        |_sys, _user, mut emit| async move {
            emit(tutor::ExternalDelta::Text(
                "<stage edit:stage_exp_1>\nput earth \"Blue Marble\" right-of sun\n</stage>\nRenamed."
                    .to_string(),
            ));
            Ok(tutor::ExternalTurnResult::default())
        },
    )
    .await
    .expect("edit turn succeeds");

    // Turn 3: `<stage edit:stage_exp_1>` WITH `active_explainer` preloaded (live edit seeding).
    let active = ExplainerSummary {
        id: "stage_exp_1".to_string(),
        slug: "live-stage-1".to_string(),
        title: "Orbit".to_string(),
        kind: ExplainerKind::Lesson,
        difficulty: Difficulty::Intermediate,
        summary: String::new(),
        subject_id: None,
        subject_name: None,
        subject_color: None,
        topic_id: None,
        topic_name: None,
        tags: Vec::new(),
        pinned: false,
        mastery_score: 0.0,
        current_version: 1,
        due_cards: 0,
        created_at: 0,
        updated_at: 0,
        last_studied_at: None,
    };
    let (tx3, mut rx3) = mpsc::unbounded_channel();
    let _out3 = tutor::run_external_turn_with_callbacks(
        TurnRequest {
            conversation_id: "conv_stage_edit".to_string(),
            history: Vec::new(),
            user_text: "Add moon".to_string(),
            attachments: Vec::new(),
            active_explainer: Some(active),
            trail: Vec::new(),
            cancel: CancelToken::new(),
        },
        &host,
        &tx3,
        |_sys, _user, mut emit| async move {
            emit(tutor::ExternalDelta::Text(
                "<stage edit:stage_exp_1>\nset orbit feel:snap x:0\nput moon \"Moon\" below earth\n</stage>\nAdded moon."
                    .to_string(),
            ));
            Ok(tutor::ExternalTurnResult::default())
        },
    )
    .await
    .expect("preloaded edit turn succeeds");

    // Live deltas on turn 3 MUST reflect active seeding (kills Mutant #7 `never seed`):
    // 1. Only stream the patched ops (not re-streaming `Sun`).
    // 2. Delta `seq` continues after the seeded prior deltas (`seq > 1`).
    // 3. `set orbit feel:snap x:0` merges onto the seeded handle preserving `max: 6.28` and label `"Orbit"`.
    let mut live_ops = Vec::new();
    while let Ok(ev) = rx3.try_recv() {
        if let TutorStreamEvent::StageOps { delta, .. } = ev {
            live_ops.push(delta);
        }
    }
    assert!(!live_ops.is_empty());
    let live_str = serde_json::to_string(&live_ops).unwrap();
    assert!(live_str.contains("Moon") && !live_str.contains("\"Sun\""), "{live_str}");
    assert!(
        live_ops.iter().all(|d| d["seq"].as_u64().unwrap_or(0) > 1),
        "active seeded edit must continue seq > 1: {live_str}"
    );
    let has_seeded_handle = live_ops.iter().any(|d| {
        d["ops"].as_array().is_some_and(|ops| {
            ops.iter().any(|op| {
                op["op"] == "handle"
                    && op["id"] == "orbit"
                    && (op["max"].as_f64().unwrap_or(0.0) - 6.28).abs() < 1e-6
                    && op["label"] == "Orbit"
            })
        })
    });
    assert!(
        has_seeded_handle,
        "active seeded edit must preserve handle max:6.28 and label from prior stage: {live_str}"
    );

    let saved = host.state.lock().unwrap();
    assert_eq!(saved.saved_stages.len(), 3);
    // Turn 2 saved stage must retain `Orbit` and `Sun` alongside updated `Blue Marble`.
    let v2 = &saved.saved_stages[1];
    assert_eq!(v2.edit_target.as_deref(), Some("stage_exp_1"));
    assert_eq!(v2.title, "Orbit");
    let v2_src = stage::page::extract_stage_source(&v2.html).expect("v2 stage source");
    assert!(v2_src.contains("put sun \"Sun\""), "edit must not wipe prior sun: {v2_src}");
    assert!(v2_src.contains("Blue Marble"), "edit must include updated label: {v2_src}");

    // Turn 3 saved stage must retain `Orbit`, `Sun`, `Earth` alongside newly added `Moon`.
    let v3 = &saved.saved_stages[2];
    assert_eq!(v3.title, "Orbit");
    let v3_src = stage::page::extract_stage_source(&v3.html).expect("v3 stage source");
    assert!(v3_src.contains("put sun \"Sun\""));
    assert!(v3_src.contains("put earth \"Earth\""));
    assert!(v3_src.contains("put moon \"Moon\""));
}

#[tokio::test]
async fn stage_edit_targeting_non_stage_kit_lesson_creates_new_lesson_without_overwriting() {
    // Defect E: `<stage edit:kit_photo>` where `kit_photo` has no stage source must NOT overwrite
    // or rename the Study Kit lesson — `edit_target` is cleared so a new lesson is created.
    let host = MockHost::default();
    let (tx, _rx) = mpsc::unbounded_channel();
    let _out = tutor::run_external_turn_with_callbacks(
        TurnRequest {
            conversation_id: "conv_kit_guard".to_string(),
            history: Vec::new(),
            user_text: "Add a diagram".to_string(),
            attachments: Vec::new(),
            active_explainer: None,
            trail: Vec::new(),
            cancel: CancelToken::new(),
        },
        &host,
        &tx,
        |_sys, _user, mut emit| async move {
            emit(tutor::ExternalDelta::Text(
                "<stage edit:kit_photo>\nput leaf \"Leaf\"\n</stage>\nHere is a board."
                    .to_string(),
            ));
            Ok(tutor::ExternalTurnResult::default())
        },
    )
    .await
    .expect("turn succeeds");

    let saved = host.state.lock().unwrap();
    assert_eq!(saved.saved_stages.len(), 1);
    assert_eq!(
        saved.saved_stages[0].edit_target, None,
        "targeting a non-stage lesson must clear edit_target instead of overwriting the kit"
    );
}

#[test]
fn external_action_filter_stage_route_is_non_nestable() {
    // Kills Mutant #10 (`EXTERNAL_ROUTES` Stage route mutated to `nestable: true`).
    let mut filter = tutor::engine::ExternalActionFilter::with_stage_id("non-nest");
    let mut visible = String::new();
    let input = "<stage>\nwrite a \"literal <stage > tag inside\"\n</stage>\nAfter stage.";
    for ch in input.chars() {
        let mut buf = [0u8; 4];
        filter.push(ch.encode_utf8(&mut buf), |t| visible.push_str(&t));
    }
    filter.finish(|t| visible.push_str(&t));
    assert_eq!(visible.trim(), "After stage.");
}

#[tokio::test]
async fn native_stage_only_reply_with_trailing_whitespace_saves_empty_content() {
    // Defect J: whitespace-only assistant text on a stage-only reply is saved as `""`.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        let mut req_buf = vec![0u8; 8192];
        let _ = sock.read(&mut req_buf).await;
        let payload = "<stage>\nscene \"Clean\"\nput a \"Alpha\"\n</stage>\n\n   ";
        let sse = format!(
            "data: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
            json!({ "choices": [{ "delta": { "content": payload } }] }),
            json!({ "choices": [{ "delta": {}, "finish_reason": "stop" }] }),
        );
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{sse}",
            sse.len()
        );
        sock.write_all(resp.as_bytes()).await.unwrap();
        sock.flush().await.unwrap();
    });

    let engine = engine_at(&format!("http://{addr}"));
    let host = MockHost::default();
    let (tx, _rx) = mpsc::unbounded_channel();
    let out = engine
        .run_turn(
            TurnRequest {
                conversation_id: "conv_ws_stage".to_string(),
                history: Vec::new(),
                user_text: "Show alpha".to_string(),
                attachments: Vec::new(),
                active_explainer: None,
            trail: Vec::new(),
                cancel: CancelToken::new(),
            },
            &host,
            &tx,
        )
        .await
        .expect("stage-only whitespace reply succeeds");
    server.await.unwrap();
    assert_eq!(out.content, "", "whitespace-only stage reply must save empty content");
}

fn tool_reply(name: &str, args: Value, content: &str) -> String {
    let call = json!({"index":0,"id":"c1","type":"function","function":{"name":name,"arguments":args.to_string()}});
    sse_reply(json!({"content": content, "tool_calls":[call]}), "tool_calls")
}

async fn turn_on_queue_host(bodies: Vec<String>) -> (TurnOutput, MockHost, Vec<Value>) {
    let (url, seen) = spawn_sse_script(bodies).await;
    let host = MockHost { queue: Some(Arc::default()), ..MockHost::default() };
    let (tx, _rx) = mpsc::unbounded_channel();
    let req = TurnRequest {
        conversation_id: "conv".to_string(),
        history: Vec::new(),
        user_text: "Teach me what dividing undoes".to_string(),
        attachments: Vec::new(),
        active_explainer: None,
        trail: Vec::new(),
        cancel: CancelToken::new(),
    };
    let output = engine_at(&url).run_turn(req, &host, &tx).await.unwrap();
    let requests = seen.lock().unwrap().clone();
    (output, host, requests)
}

#[tokio::test]
async fn the_lesson_builds_on_the_turn_that_plans_it_and_a_retried_board_stays_one_board() {
    let board = "<stage>\nscene \"Spot\"\nput li \"Lithium\"\nbeat wait:bet\n</stage>\nPlace your bet.";
    let plan = json!({"goal":"Sunspots","steps":[
        {"purpose":"explore","kind":"board","title":"Bet first"},
        {"purpose":"explain","kind":"notebook","title":"Why brighter"}]});
    let replies = vec![
        tool_reply("plan", plan, board),
        sse_reply(json!({"content":"Have a go."}), "stop"),
        sse_reply(json!({"content": board}), "stop"),
    ];
    let (url, _) = spawn_sse_script(replies).await;
    let host = MockHost { queue: Some(Arc::default()), ..MockHost::default() };
    let engine = engine_at(&url);
    let (tx, _rx) = mpsc::unbounded_channel();
    let ask = |text: &str| TurnRequest {
        conversation_id: "conv".to_string(),
        history: Vec::new(),
        user_text: text.to_string(),
        attachments: Vec::new(),
        active_explainer: None,
        trail: Vec::new(),
        cancel: CancelToken::new(),
    };

    // The model planned and never asked for a build: step 2 is queued anyway, with its card.
    let first = engine.run_turn(ask("Teach me the solar cycle"), &host, &tx).await.unwrap();
    let queued: Vec<_> = host.queue.as_ref().unwrap().queued.lock().unwrap().iter().map(|b| b.step).collect();
    assert_eq!(queued, [Some(2)]);
    assert!(first.tool_calls.iter().any(|c| c.build.as_deref() == Some("bld_1")));
    {
        let state = host.state.lock().unwrap();
        let arc = state.arc.as_ref().unwrap();
        assert_eq!(arc.steps[0].done, None, "building ahead must not answer the board");
        assert_eq!(arc.steps[1].build_id.as_deref(), Some("bld_1"));
    }

    engine.run_turn(ask("That did not work, try again"), &host, &tx).await.unwrap();
    let state = host.state.lock().unwrap();
    assert_eq!(state.saved_stages.len(), 2);
    assert_eq!(state.saved_stages[1].edit_target.as_deref(), Some("stage_exp_1"));
}

#[tokio::test]
async fn a_retried_first_board_never_takes_the_place_of_a_later_one() {
    let plan = json!({ "goal": "Sunspots", "steps": [
        { "purpose": "explore", "kind": "board", "title": "Bet first" },
        { "purpose": "explain", "kind": "lesson", "title": "Why brighter" },
        { "purpose": "check", "kind": "board", "title": "Bet again" }
    ] });
    let mut arc = tutor::Arc::from_plan(&plan, None).unwrap();
    arc.mark_made_with_passive(0, "b1", false);
    arc.mark_made_with_passive(1, "les-2", true);
    let host = MockHost::default();
    host.state.lock().unwrap().arc = Some(arc);
    let board = "<stage>\nscene \"Spot\"\nput li \"Lithium\"\nbeat wait:bet\n</stage>\nPlace your bet.";
    let (url, _) = spawn_sse_script(vec![sse_reply(json!({ "content": board }), "stop")]).await;
    let (tx, _rx) = mpsc::unbounded_channel();
    let req = TurnRequest {
        conversation_id: "conv".to_string(),
        history: Vec::new(),
        user_text: "That board did not work, try again".to_string(),
        attachments: Vec::new(),
        active_explainer: None,
        trail: Vec::new(),
        cancel: CancelToken::new(),
    };

    engine_at(&url).run_turn(req, &host, &tx).await.unwrap();

    let state = host.state.lock().unwrap();
    assert_eq!(state.saved_stages[0].edit_target.as_deref(), Some("b1"));
    let steps = &state.arc.as_ref().unwrap().steps;
    assert_eq!(steps[0].artifact_id.as_deref(), Some("b1"));
    assert_eq!(steps[2].artifact_id, None, "the retry of step 1 must leave step 3 to be drawn");
}

#[tokio::test]
async fn queued_make_ends_the_turn() {
    let brief = json!({"kind":"notebook","title":"What dividing undoes","brief":"undo 3 x 4"});
    let (output, host, requests) =
        turn_on_queue_host(vec![tool_reply("make", brief.clone(), "Multiply 5 by 0. What could undo it?")]).await;
    assert_eq!(requests.len(), 1);
    assert_eq!(output.content, "Multiply 5 by 0. What could undo it?");
    assert_eq!(output.tool_calls[0].build.as_deref(), Some("bld_1"));
    assert_eq!(host.queue.unwrap().queued.lock().unwrap()[0].brief, "undo 3 x 4");
    let offered = requests[0]["tools"].to_string();
    assert!(offered.contains("cancel_build") && offered.contains("\"brief\""));

    // Without words of its own the model is asked once; the card then stands in for them.
    let silent = sse_reply(json!({}), "stop");
    let (output, _, requests) = turn_on_queue_host(vec![tool_reply("make", brief, ""), silent]).await;
    assert_eq!(requests.len(), 2);
    assert_eq!(output.content, "");
}

/// The board stays up only if no `make` runs in the turn: the lesson being built owns the Stage.
#[tokio::test]
async fn a_make_takes_down_any_board_drawn_in_the_same_turn() {
    let board = "<stage>\nscene \"Leaf\"\nput sun \"Sun\"\nbeat wait:guess\n</stage>\nWhere does the mass come from?";
    let brief = json!({"kind":"lesson","title":"Photosynthesis","brief":"where a tree's mass comes from"});
    let find = json!({"query":"photosynthesis"});
    let words = || sse_reply(json!({"content":"Where does the mass come from?"}), "stop");
    let cases = [
        ("board beside the make", vec![tool_reply("make", brief.clone(), board)], 0),
        ("board a round before the make", vec![
            tool_reply("search_library", find, board),
            tool_reply("make", brief.clone(), "Building it."),
        ], 1),
        ("board a round after the make", vec![
            tool_reply("make", brief, ""),
            sse_reply(json!({"content": board}), "stop"),
            words(),
        ], 0),
    ];
    for (label, bodies, saved) in cases {
        let (url, _) = spawn_sse_script(bodies).await;
        let host = MockHost { queue: Some(Arc::default()), ..MockHost::default() };
        let (tx, mut rx) = mpsc::unbounded_channel();
        let req = TurnRequest {
            conversation_id: "conv".to_string(),
            history: Vec::new(),
            user_text: "Build me a lesson on photosynthesis".to_string(),
            attachments: Vec::new(),
            active_explainer: None,
            trail: Vec::new(),
            cancel: CancelToken::new(),
        };
        let output = engine_at(&url).run_turn(req, &host, &tx).await.unwrap();
        // What the Stage shows once every event is in, as the window folds them.
        let mut on_stage: Vec<String> = Vec::new();
        while let Ok(event) = rx.try_recv() {
            if let TutorStreamEvent::StageOps { delta, .. } = event {
                let id = delta["stageId"].as_str().unwrap().to_string();
                if delta["dropped"] == json!(true) {
                    on_stage.retain(|s| *s != id);
                } else {
                    on_stage.push(id);
                }
            }
        }
        assert!(on_stage.is_empty(), "{label}: {on_stage:?} still on the Stage");
        assert_eq!(host.state.lock().unwrap().saved_stages.len(), saved, "{label}");
        assert_eq!(host.queue.as_ref().unwrap().queued.lock().unwrap().len(), 1, "{label}");
        assert!(!output.content.is_empty(), "{label}: the words around the board stay");
    }
}

#[tokio::test]
async fn make_with_a_body_still_saves_in_the_turn() {
    let full = json!({"kind":"flashcards","title":"Inverses","cards":[{"front":"3 x 4","back":"12"}]});
    let done = sse_reply(json!({"content":"Try the first card."}), "stop");
    let (output, host, _) = turn_on_queue_host(vec![tool_reply("make", full, ""), done]).await;
    assert!(host.queue.as_ref().unwrap().queued.lock().unwrap().is_empty());
    assert_eq!(host.state.lock().unwrap().created_flashcards.len(), 1);
    assert_eq!(output.tool_calls[0].build, None);
}

#[derive(Default)]
struct FakeControl {
    note_at_save: Mutex<Option<String>>,
    refusals: Mutex<u32>,
    phases: Mutex<Vec<BuildPhase>>,
}

impl BuildControl for FakeControl {
    fn take_steer(&self) -> Vec<String> {
        Vec::new()
    }

    fn begin_save(&self, accept_steer: bool) -> SaveGate {
        match self.note_at_save.lock().unwrap().take().filter(|_| accept_steer) {
            Some(note) => SaveGate::Steer(vec![note]),
            None => SaveGate::Go,
        }
    }

    fn save_refused(&self, _error: &str) -> bool {
        *self.refusals.lock().unwrap() += 1;
        true
    }

    fn progress(&self, phase: BuildPhase, _outline: &[String], _items: u32) {
        self.phases.lock().unwrap().push(phase);
    }
}

async fn build_flashcards(
    bodies: Vec<String>,
    control: &FakeControl,
) -> (tutor::BuildOutcome, MockHost, Vec<Value>) {
    let request = BuildRequest {
        kind: "flashcards".to_string(),
        title: "Inverses".to_string(),
        brief: "undo multiplying".to_string(),
        ..BuildRequest::default()
    };
    build(request, Vec::new(), bodies, control).await
}

async fn build(
    request: BuildRequest,
    recent_formats: Vec<RecentFormat>,
    bodies: Vec<String>,
    control: &FakeControl,
) -> (tutor::BuildOutcome, MockHost, Vec<Value>) {
    let (url, seen) = spawn_sse_script(bodies).await;
    let host = MockHost::default();
    let outline = LibraryOutline { recent_formats, ..host.list_library_outline().await.unwrap() };
    let input = BuildInput {
        request,
        recent: Vec::new(),
        attachments: Vec::new(),
        base: None,
        source: None,
        outline,
        profile: None,
        related: Vec::new(),
    };
    let client = InklingClient::new(InklingClientConfig::new(&url, "", "m"));
    let outcome = LessonBuilderAgent::new(client)
        .run(&input, &host, control, &CancelToken::new())
        .await
        .unwrap();
    let requests = seen.lock().unwrap().clone();
    (outcome, host, requests)
}

fn page(html: &str) -> String {
    tool_reply("make", json!({"kind":"lesson","title":"Pendulums","html":html}), "")
}

/// What the builder was told apart from its fixed system text.
fn told(request: &Value) -> String {
    request["messages"][1]["content"].as_str().expect("one user message").to_string()
}

fn lesson_brief(blend: &[&str]) -> BuildRequest {
    BuildRequest {
        kind: "lesson".to_string(),
        title: "Pendulums".to_string(),
        brief: "why the period ignores the mass".to_string(),
        subject: Some("Physics".to_string()),
        blend: blend.iter().map(|id| id.to_string()).collect(),
        ..BuildRequest::default()
    }
}

const BARE: &str = "<h1>Pendulums</h1><p>Mass cancels.</p><ul><li>So does size.</li></ul>";
const PLOT: &str = "<didactum-plot data-fn=\"sin(x)\"></didactum-plot>";
const SOLVE: &str = "<didactum-solve data-answer=\"2\">Period?</didactum-solve>";

#[tokio::test]
async fn a_bare_lesson_is_sent_back_with_the_blend_it_was_asked_for() {
    let control = FakeControl::default();
    let mut request = lesson_brief(&["plot", "solve"]);
    request.archetype = Some("guided-proof".to_string());
    let last = RecentFormat::read("Springs", ExplainerKind::Lesson, "<didactum-lab></didactum-lab>");
    let full = format!("<h1>Pendulums</h1>{PLOT}{SOLVE}");
    let (_, host, requests) =
        build(request, vec![last], vec![page(BARE), page(&full)], &control).await;

    // The syntax for this blend, and for nothing else.
    let told = told(&requests[0]);
    assert!(told.contains("archetype: guided-proof (") && told.contains("blend: plot + solve"), "{told}");
    assert!(told.contains("[RECENT FORMATS]\nlesson simulation: lab\n"), "{told}");
    for part in tutor::capabilities::CAPABILITIES.iter().filter(|c| c.supported_in_lesson) {
        let wanted = ["plot", "solve"].contains(&part.id);
        assert_eq!(told.contains(part.lesson_snippet), wanted, "{}", part.id);
    }
    let refusal = requests[1]["messages"].to_string();
    assert!(refusal.contains("text only. fix: carry the idea with plot, solve"), "{refusal}");
    assert_eq!(*control.refusals.lock().unwrap(), 1);
    assert_eq!(host.state.lock().unwrap().created_explainers.len(), 1);
}

#[tokio::test]
async fn richness_is_asked_for_and_never_costs_the_lesson() {
    // One element where two were asked for: sent back once, then saved.
    let thin = format!("<h1>Pendulums</h1>{SOLVE}");
    let control = FakeControl::default();
    let (_, host, requests) =
        build(lesson_brief(&["kinetic", "solve"]), Vec::new(), vec![page(&thin), page(&thin)], &control).await;
    assert!(requests[1]["messages"].to_string().contains("fix: add kinetic"));
    assert_eq!(host.state.lock().unwrap().created_explainers.len(), 1);

    // A model that only ever writes text still leaves the learner with a lesson.
    let control = FakeControl::default();
    let (_, host, requests) =
        build(lesson_brief(&[]), Vec::new(), vec![page(BARE), page(BARE), page(BARE)], &control).await;
    assert_eq!((requests.len(), *control.refusals.lock().unwrap()), (3, 2));
    assert_eq!(host.state.lock().unwrap().created_explainers.len(), 1);
}

#[tokio::test]
async fn three_lessons_in_a_row_are_briefed_three_ways() {
    let mut recent: Vec<RecentFormat> = Vec::new();
    let mut blends = Vec::new();
    for _ in 0..3 {
        let used: Vec<Vec<String>> = recent.iter().map(|f| f.modalities.clone()).collect();
        let (archetype, blend) =
            tutor::capabilities::suggest_fresh_blends(&used, Some("Physics")).remove(0);
        let html: String = blend
            .iter()
            .filter_map(|id| tutor::capabilities::capability(id))
            .map(|c| c.lesson_snippet)
            .collect();
        let control = FakeControl::default();
        let (_, host, requests) =
            build(lesson_brief(&[]), recent.clone(), vec![page(&html)], &control).await;
        let told = told(&requests[0]);
        assert!(told.contains(&format!("archetype: {archetype} (")), "{told}");
        assert!(told.contains(&format!("blend: {}", blend.join(" + "))), "{told}");
        let saved = host.state.lock().unwrap().created_explainers[0].html.clone();
        let made = RecentFormat::read("Pendulums", ExplainerKind::Lesson, &saved);
        blends.push(made.modalities.clone());
        recent.insert(0, made);
    }
    assert!(blends[0] != blends[1] && blends[1] != blends[2] && blends[0] != blends[2], "{blends:?}");
}

#[tokio::test]
async fn make_takes_an_archetype_and_a_blend_or_neither() {
    let plain = json!({"kind":"lesson","title":"Pendulums","brief":"the period"});
    let mut shaped = plain.clone();
    shaped["archetype"] = json!("contrast-lab");
    shaped["blend"] = json!(["lab", "didactum-perspectives", "hologram"]);
    let mut queued = Vec::new();
    for brief in [shaped, plain] {
        let (_, host, _) = turn_on_queue_host(vec![tool_reply("make", brief, "Watch the string.")]).await;
        queued.push(host.queue.unwrap().queued.lock().unwrap()[0].clone());
    }
    assert_eq!(queued[0].archetype.as_deref(), Some("contrast-lab"));
    assert_eq!(queued[0].blend, ["lab", "perspectives"]);
    assert_eq!((queued[1].archetype.as_deref(), queued[1].blend.len()), (None, 0));
    // A build stored before these fields existed still loads.
    let stored: BuildRequest = serde_json::from_value(json!({"kind":"lesson","title":"Old"})).unwrap();
    assert_eq!((stored.archetype, stored.blend.len()), (None, 0));
}

#[test]
fn make_offers_exactly_what_the_registry_can_render() {
    let make = tutor::foreground_tool_definitions()
        .into_iter()
        .find(|d| d.function.name == "make")
        .unwrap();
    let schema = make.function.parameters;
    let listed = |v: &Value| -> Vec<String> { serde_json::from_value(v["enum"].clone()).unwrap() };
    let elements: Vec<&str> = tutor::capabilities::CAPABILITIES
        .iter()
        .filter(|c| c.supported_in_lesson)
        .map(|c| c.id)
        .collect();
    assert_eq!(listed(&schema["properties"]["blend"]["items"]), elements);
    let shapes: Vec<&str> = tutor::capabilities::ARCHETYPES.iter().map(|(id, _)| *id).collect();
    assert_eq!(listed(&schema["properties"]["archetype"]), shapes);
    assert!(!schema["required"].to_string().contains("blend"));
}

fn cards(front: &str) -> Value {
    json!({"kind":"quiz","title":"Retargeted","cards":[{"front":front,"back":"12"}]})
}

#[tokio::test]
async fn builder_repairs_a_refused_body() {
    let empty = json!({"kind":"flashcards","title":"Inverses","cards":[]});
    let control = FakeControl::default();
    let (outcome, host, requests) = build_flashcards(
        vec![tool_reply("make", empty, ""), tool_reply("make", cards("3 x 4"), "")],
        &control,
    )
    .await;
    assert_eq!(outcome.explainer_id, "deck_1");
    assert_eq!(*control.refusals.lock().unwrap(), 1);
    assert!(requests[1]["messages"].to_string().contains("\\\"ok\\\":false"));
    // The tutor's kind and title hold whatever the builder wrote.
    let state = host.state.lock().unwrap();
    assert!(state.created_quizzes.is_empty());
    assert_eq!(state.created_flashcards[0].title.as_deref(), Some("Inverses"));
}

#[tokio::test]
async fn builder_agent_researches_and_steers_mid_flight() {
    let control = FakeControl::default();
    *control.note_at_save.lock().unwrap() = Some("use pizza slices".to_string());
    let (_, host, requests) = build_flashcards(
        vec![
            tool_reply("search_library", json!({"query":"division"}), ""),
            tool_reply("get_explainer", json!({"explainer_id":"exp_keep"}), ""),
            tool_reply("make", cards("3 x 4"), ""),
            tool_reply("make", cards("12 slices for 4 people"), ""),
        ],
        &control,
    )
    .await;
    assert_eq!(requests.len(), 4);
    assert!(!requests[2].to_string().contains("pizza"));
    assert!(requests[3].to_string().contains("[STEER FROM TUTOR]: use pizza slices"));
    // Only the draft that took the change in was saved.
    let state = host.state.lock().unwrap();
    assert_eq!(state.created_flashcards.len(), 1);
    assert_eq!(state.created_flashcards[0].cards[0].front, "12 slices for 4 people");
    let phases = control.phases.lock().unwrap();
    // `Checking` belongs to whoever grants the save, in `begin_save`.
    for phase in [BuildPhase::Researching, BuildPhase::Drafting] {
        assert!(phases.contains(&phase), "never reported {phase:?}");
    }
}

#[tokio::test]
async fn an_open_lesson_from_another_chat_is_a_pointer_the_tutor_follows_with_tools() {
    let (url, seen) = spawn_sse_script(vec![
        tool_reply("search_conversations", json!({"query":"tides"}), ""),
        tool_reply(
            "read_conversation",
            json!({"conversation_id":"chat_then","around_message_id":"msg_then"}),
            "",
        ),
        sse_reply(json!({"content":"Because the moon pulls."}), "stop"),
    ])
    .await;
    let cid = "0b6f2a54-9c1e-4d7b-8a3f-2e5c7d9b1a60";
    let mid = "7d1c4e88-3b2a-4f96-a5d0-6c9e8f217b34";
    let host = MockHost {
        origin_chat: Some(ArtifactOriginChat {
            conversation_id: cid.to_string(),
            conversation_title: "Why tides?".to_string(),
            message_id: Some(mid.to_string()),
        }),
        ..MockHost::default()
    };
    let open = host.get_explainer("exp_keep").await.unwrap().detail.summary;
    let (tx, _rx) = mpsc::unbounded_channel();
    let mut req = TurnRequest {
        conversation_id: "conv_now".to_string(),
        history: Vec::new(),
        user_text: "Why did we explain it that way?".to_string(),
        attachments: Vec::new(),
        active_explainer: Some(open),
        trail: Vec::new(),
        cancel: CancelToken::new(),
    };
    engine_at(&url).run_turn(req.clone(), &host, &tx).await.unwrap();

    let requests = seen.lock().unwrap().clone();
    assert_eq!(requests[0]["messages"][0]["content"], json!(DIDACTUM_STATIC_SYSTEM_PROMPT));
    let pointer = |request: &Value| {
        let message = request["messages"].as_array().unwrap().last().unwrap();
        let sent = message["content"].as_str().expect("text turn");
        let lines = sent.lines().skip_while(|l| !l.starts_with("- Open on Stage:"));
        lines.take(2).collect::<Vec<_>>().join("\n")
    };
    let away = pointer(&requests[0]);
    assert!(away.contains(&format!("origin_chat={cid} origin_msg={mid} (different from current chat")));
    let ids_and_title = open_ids_len(&away, &["exp_keep", "Sample", cid, mid]);
    assert!(away.len() - ids_and_title <= 180, "pointer words grew: {away}");
    assert!(requests[1].to_string().contains("chat_found"));
    assert!(requests[2].to_string().contains("around msg_then"));

    // In the chat that made it there is nothing to point away to.
    req.conversation_id = cid.to_string();
    engine_at(&url).run_turn(req, &host, &tx).await.unwrap();
    let home = pointer(seen.lock().unwrap().last().unwrap());
    assert!(home.contains("origin_chat=") && !home.contains("different from"));
}

fn open_ids_len(pointer: &str, parts: &[&str]) -> usize {
    parts.iter().filter(|p| pointer.contains(**p)).map(|p| p.len()).sum()
}
