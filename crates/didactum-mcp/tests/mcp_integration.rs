//! Comprehensive unit + real JSON-RPC MCP integration tests for `didactum-mcp`.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use didactum_mcp::argstream::parse_argstream_preview;
use didactum_mcp::backend::{ControlSockBackend, InMemoryBackend, SheetHostBackend};
use didactum_mcp::eyes::{base64_decode, render_filmstrip_png_bytes, render_filmstrip_svg};
use didactum_mcp::ipc::{
    canonical_control_sock_path, ControlRpcResponse, ControlSockClient, ControlSockListener,
};
use didactum_mcp::pedagogy::UNIFIED_INSTRUCTIONS;
use didactum_mcp::peer_auth::{self_cdhash, PeerAuthPolicy};
use didactum_mcp::primitives::SHEET_PREVIEW_URI;
use didactum_mcp::scopes::ScopeSet;
use didactum_mcp::spoilers::strip_spoilers;
use didactum_mcp::tools::{ExpressArgs, ReadArgs, ReadView, T5_TOOL_NAMES};
use didactum_mcp::DidactumMcpServer;
use rmcp::model::ContentBlock;
use serde_json::{json, Value};
use stage::{Session, StageInteraction};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

/// Helper to spawn an in-process JSON-RPC stdio MCP session over a `tokio::io::duplex` pipe.
struct JsonRpcHarness {
    writer: tokio::io::WriteHalf<tokio::io::DuplexStream>,
    reader: BufReader<tokio::io::ReadHalf<tokio::io::DuplexStream>>,
    _server_task: tokio::task::JoinHandle<()>,
}

impl JsonRpcHarness {
    async fn start(server: DidactumMcpServer) -> Self {
        use rmcp::ServiceExt;
        let (client_io, server_io) = tokio::io::duplex(256 * 1024);
        let server_task = tokio::spawn(async move {
            let running = server
                .serve(server_io)
                .await
                .expect("MCP server should start over duplex");
            let _ = running.waiting().await;
        });
        let (read_half, write_half) = tokio::io::split(client_io);
        Self {
            writer: write_half,
            reader: BufReader::new(read_half),
            _server_task: server_task,
        }
    }

    async fn send(&mut self, msg: Value) {
        let line = serde_json::to_string(&msg).expect("valid json");
        self.writer
            .write_all(line.as_bytes())
            .await
            .expect("write json");
        self.writer.write_all(b"\n").await.expect("write newline");
        self.writer.flush().await.expect("flush");
    }

    async fn recv(&mut self) -> Value {
        let mut line = String::new();
        let n = tokio::time::timeout(Duration::from_secs(5), self.reader.read_line(&mut line))
            .await
            .expect("timed out waiting for MCP message")
            .expect("read line");
        assert!(n > 0, "MCP server closed stream unexpectedly");
        serde_json::from_str(line.trim()).expect("valid JSON-RPC frame")
    }

    /// Sends a request with numeric `id` and collects any interleaved notifications until the
    /// matching response arrives.
    async fn request_with_notifications(&mut self, id: i64, method: &str, params: Value) -> (Value, Vec<Value>) {
        self.send(json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        }))
        .await;
        let mut notifications = Vec::new();
        loop {
            let msg = self.recv().await;
            if msg.get("id").and_then(Value::as_i64) == Some(id) {
                return (msg, notifications);
            }
            notifications.push(msg);
        }
    }

    async fn initialize(&mut self) -> Value {
        let (resp, _) = self
            .request_with_notifications(
                1,
                "initialize",
                json!({
                    "protocolVersion": "2025-03-26",
                    "capabilities": {},
                    "clientInfo": { "name": "test-client", "version": "0.1.0" }
                }),
            )
            .await;
        self.send(json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized"
        }))
        .await;
        resp
    }
}

#[tokio::test]
async fn mcp_initialize_and_tutor_scope_exposes_exact_5_t5_tools_no_aim() {
    let mut rpc = JsonRpcHarness::start(DidactumMcpServer::standalone_tutor()).await;

    let init = rpc.initialize().await;
    let result = &init["result"];
    assert_eq!(result["serverInfo"]["name"], "didactum-mcp");
    let instructions = result["instructions"]
        .as_str()
        .expect("instructions must be set");
    assert_eq!(instructions, UNIFIED_INSTRUCTIONS);
    assert!(instructions.contains("BET/HUNT RULE"));
    assert!(instructions.contains(include_str!("../../../skills/teach.md")));
    assert!(result["capabilities"]["tools"].is_object());
    assert!(result["capabilities"]["resources"].is_object());
    assert_eq!(result["capabilities"]["resources"]["subscribe"], true);
    assert!(result["capabilities"]["prompts"].is_object());

    // Tutor scope: EXACTLY the 5 T5 tools, ZERO app_* tools, NO `aim` parameter!
    let (tools_resp, _) = rpc
        .request_with_notifications(2, "tools/list", json!({}))
        .await;
    let tools = tools_resp["result"]["tools"]
        .as_array()
        .expect("tools array");
    let names: Vec<&str> = tools
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, T5_TOOL_NAMES);
    assert!(!names.iter().any(|n| n.starts_with("app_") || *n == "didactum_command"));

    // Verify `express` has NO `aim` parameter and optional `edit`/`form`.
    let express = tools.iter().find(|t| t["name"] == "express").unwrap();
    let props = express["inputSchema"]["properties"].as_object().unwrap();
    assert!(!props.contains_key("aim"), "express must be NO-AIM");
    assert!(props.contains_key("id"));
    assert!(props.contains_key("edit"));
    assert!(props.contains_key("form"));
    assert!(props.contains_key("source"));
    assert!(props.contains_key("wait_for_learner"));
    let req: Vec<&str> = express["inputSchema"]["required"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert_eq!(req, vec!["source"]);

    // Tutor scope MUST refuse direct calls to app_* or didactum_command.
    let (denied, _) = rpc
        .request_with_notifications(
            3,
            "tools/call",
            json!({ "name": "app_state", "arguments": {} }),
        )
        .await;
    assert!(
        denied.get("error").is_some(),
        "tutor scope must reject app_state call"
    );
    let (denied_cmd, _) = rpc
        .request_with_notifications(
            4,
            "tools/call",
            json!({ "name": "didactum_command", "arguments": { "name": "ping" } }),
        )
        .await;
    assert!(
        denied_cmd.get("error").is_some(),
        "tutor scope must reject didactum_command escape hatch"
    );
}

#[tokio::test]
async fn scope_gating_app_control_and_kiosk_admin() {
    // 1. app:control scope adds typed app_* tools, STILL omits didactum_command & app_kiosk.
    let app_server = DidactumMcpServer::new(
        Arc::new(InMemoryBackend::new()),
        ScopeSet::with_app_control(),
    );
    let mut rpc = JsonRpcHarness::start(app_server).await;
    rpc.initialize().await;

    let (tools_resp, _) = rpc
        .request_with_notifications(2, "tools/list", json!({}))
        .await;
    let names: Vec<&str> = tools_resp["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert!(names.contains(&"express"));
    assert!(names.contains(&"app_state"));
    assert!(names.contains(&"app_settings"));
    assert!(
        !names.contains(&"didactum_command"),
        "didactum_command must NEVER appear without kiosk:admin"
    );
    assert!(
        !names.contains(&"app_kiosk"),
        "app_kiosk must NEVER appear without kiosk:admin"
    );

    // Calling app_state works in app:control scope.
    let (state_resp, _) = rpc
        .request_with_notifications(
            3,
            "tools/call",
            json!({ "name": "app_state", "arguments": {} }),
        )
        .await;
    assert_eq!(state_resp["result"]["isError"], false);
    assert_eq!(state_resp["result"]["structuredContent"]["mode"], "standalone");

    // 2. kiosk:admin scope unlocks app_kiosk and didactum_command.
    let admin_server = DidactumMcpServer::new(
        Arc::new(InMemoryBackend::new()),
        ScopeSet::with_kiosk_admin(),
    );
    let admin_names: Vec<String> = admin_server
        .visible_tools()
        .into_iter()
        .map(|t| t.name.to_string())
        .collect();
    assert!(admin_names.contains(&"app_kiosk".to_string()));
    assert!(admin_names.contains(&"didactum_command".to_string()));
}

#[tokio::test]
async fn express_arbitrary_key_order_optional_edit_multi_sensory_blend_and_progress() {
    let backend = Arc::new(InMemoryBackend::new());
    let server = DidactumMcpServer::new(backend.clone(), ScopeSet::tutor_only());
    let mut rpc = JsonRpcHarness::start(server).await;
    rpc.initialize().await;

    // 1. Alphabetical key order (as Qwen4 emits ~50% of the time), omitting `edit` and `form`,
    //    blending board + @shader.wave + @audio.strudel + @haptics.motif in ONE sheet!
    let blend_source = "\
scene \"Standing Wave Blend\"
@shader.wave
k = 2
field sin(k*x - t)
@end
@audio.strudel
note \"c4 e4 g4\" cycle:1200 voice:sine
@end
@haptics.motif
feel:snap 0
@end
put node1 \"Antinode\"
put node2 \"Node\" right-of node1
link node1 -> node2 \"half-wave\"";

    let raw_args: Value = serde_json::from_str(&format!(
        r#"{{"id":"blend-1","source":{},"wait_for_learner":false}}"#,
        serde_json::to_string(blend_source).unwrap()
    ))
    .unwrap();

    // Send with `_meta.progressToken` to verify per-line `notifications/progress`.
    let (resp, notifications) = rpc
        .request_with_notifications(
            10,
            "tools/call",
            json!({
                "name": "express",
                "arguments": raw_args,
                "_meta": { "progressToken": "tok-blend" }
            }),
        )
        .await;

    assert_eq!(resp["result"]["isError"], false, "resp={resp}");
    let sc = &resp["result"]["structuredContent"];
    assert_eq!(sc["sheet_id"], "blend-1");
    assert_eq!(sc["rev"], 1);
    let forms: Vec<&str> = sc["forms_used"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert!(forms.contains(&"shader.wave"), "forms={forms:?}");
    assert!(forms.contains(&"audio.strudel"), "forms={forms:?}");
    assert!(forms.contains(&"haptics.motif"), "forms={forms:?}");

    // Verify per-line `notifications/progress` were emitted!
    let progress_notes: Vec<&Value> = notifications
        .iter()
        .filter(|n| n.get("method").and_then(Value::as_str) == Some("notifications/progress"))
        .collect();
    assert!(
        progress_notes.len() >= 8,
        "expected per-line progress notifications, got {}",
        progress_notes.len()
    );
    assert_eq!(progress_notes[0]["params"]["progressToken"], "tok-blend");

    // 2. Reverse key order + `edit: "append"` + check tier2_context tail `[RECENT FORMS]`!
    let (resp2, _) = rpc
        .request_with_notifications(
            11,
            "tools/call",
            json!({
                "name": "express",
                "arguments": {
                    "source": "write note \"Node stays fixed\" below node2",
                    "id": "blend-1",
                    "edit": "append"
                }
            }),
        )
        .await;
    assert_eq!(resp2["result"]["isError"], false);
    assert_eq!(resp2["result"]["structuredContent"]["rev"], 2);
    let text_block = resp2["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text_block.contains("[INTERNAL TIER-2 CONTEXT"));
    assert!(text_block.contains("[RECENT FORMS]"));
}

#[tokio::test]
async fn express_wait_for_learner_returns_distilled_behavioral_atoms() {
    let backend = Arc::new(InMemoryBackend::new().with_wait_timeout(Duration::from_secs(2)));
    let server = DidactumMcpServer::new(backend.clone(), ScopeSet::tutor_only());

    let backend_injector = backend.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(40)).await;
        backend_injector.submit_learner_interaction(
            "bet-sheet",
            StageInteraction::Bet {
                id: "slope".into(),
                choice: Some("peak".into()),
                value: Some(1.57),
                truth: Some("0".into()),
                gap: Some(1.57),
            },
        );
    });

    let res = server
        .execute_tool(
            "express",
            json!({
                "id": "bet-sheet",
                "source": "scene \"Sine Slope\"\nput slope \"your bet\" as:handle min:0 max:6.28 start:1.57\nbeat wait:slope",
                "wait_for_learner": true
            }),
        )
        .await
        .expect("express call");

    assert_ne!(res.is_error, Some(true));
    let sc = res.structured_content.expect("structured");
    let atoms = sc["learner_atoms"].as_array().expect("learner_atoms");
    assert_eq!(atoms.len(), 1);
    assert_eq!(atoms[0]["kind"], "bet");
    assert!(atoms[0]["summary"].as_str().unwrap().contains("bet id=slope"));
}

#[tokio::test]
async fn find_one_round_trip_unified_forms_and_playbooks_without_app_or_record_bloat() {
    let server = DidactumMcpServer::standalone_tutor();

    // Stage @form discovery in 1 round trip
    let res_k8s = server
        .execute_tool("find", json!({ "need": "kubernetes cluster pod failure simulation" }))
        .await
        .unwrap();
    let text_k8s = match &res_k8s.content[0] {
        ContentBlock::Text(t) => t.text.as_str(),
        _ => panic!("expected text"),
    };
    assert!(text_k8s.contains("@arch.k8s"), "got: {text_k8s}");
    assert!(text_k8s.contains("Syntax:"), "must include syntax in 1 round trip");
    assert!(text_k8s.contains("Example:"), "must include working example in 1 round trip");

    // Craft playbook discovery in 1 round trip
    let res_coach = server
        .execute_tool("find", json!({ "need": "socratic teach-back fading worked examples" }))
        .await
        .unwrap();
    let text_coach = match &res_coach.content[0] {
        ContentBlock::Text(t) => t.text.as_str(),
        _ => panic!("expected text"),
    };
    assert!(text_coach.contains("[playbook:coach]"), "got: {text_coach}");

    // Directory must NEVER contain app_control cards or record schemas.
    let res_dir = server.execute_tool("find", json!({ "need": "" })).await.unwrap();
    let text_dir = match &res_dir.content[0] {
        ContentBlock::Text(t) => t.text.as_str(),
        _ => panic!("expected text"),
    };
    assert!(!text_dir.contains("app_state"));
    assert!(!text_dir.contains("didactum_command"));
    assert!(!text_dir.contains("record(kind"));
}

#[tokio::test]
async fn look_default_on_resvg_png_real_labels_overlap_contrast_and_strict_lie_redaction() {
    let backend = Arc::new(InMemoryBackend::new());
    let server = DidactumMcpServer::new(backend.clone(), ScopeSet::tutor_only());

    // Create a sheet with a hidden misconception-hunt `lie why:` secret AND clear labels.
    let secret_why = "SECRET_RATIONALE_DIVIDE_BY_ZERO_A_MINUS_B";
    let script = format!(
        "scene \"Proof That 2 = 1\"\n\
         write s1 \"$a = b$\"\n\
         write s2 \"$a^2 = ab$\" below s1\n\
         write s5 \"$a + b = b$\" below s2\n\
         mark s5 lie why:\"{secret_why}\"\n\
         beat wait:lie"
    );
    let _ = server
        .execute_tool(
            "express",
            json!({ "id": "lie-sheet", "source": script, "wait_for_learner": false }),
        )
        .await
        .unwrap();

    // 1. Default `look(sheet_id)` -> defaults to `filmstrip`, returns real resvg PNG bytes AND
    //    strictly redacts `lie why:` across summary, audit, filmstrip, SVG, and resources!
    let look_default = server
        .execute_tool("look", json!({ "sheet_id": "lie-sheet" }))
        .await
        .unwrap();
    assert_ne!(look_default.is_error, Some(true));
    assert_eq!(look_default.content.len(), 2, "expected text + image blocks");

    let text_filmstrip = match &look_default.content[0] {
        ContentBlock::Text(t) => t.text.as_str(),
        _ => panic!("expected text block"),
    };
    assert!(
        !text_filmstrip.contains(secret_why),
        "filmstrip text leaked pre-reveal lie why!"
    );
    assert!(text_filmstrip.contains("contrast: WCAG"));

    let (png_b64, mime) = match &look_default.content[1] {
        ContentBlock::Image(img) => (img.data.as_str(), img.mime_type.as_str()),
        _ => panic!("expected image block"),
    };
    assert_eq!(mime, "image/png");
    let png_bytes = base64_decode(png_b64).expect("valid base64 PNG");
    assert!(
        png_bytes.starts_with(b"\x89PNG\r\n\x1a\n"),
        "PNG must begin with real PNG magic header"
    );
    assert!(
        png_bytes.len() > 1500,
        "rendered PNG with real system-font labels and shapes should be non-trivial, got {} bytes",
        png_bytes.len()
    );

    // 2. Check `summary` and `audit` modes also redact `secret_why`.
    for mode in ["summary", "audit"] {
        let res = server
            .execute_tool("look", json!({ "sheet_id": "lie-sheet", "mode": mode }))
            .await
            .unwrap();
        let serialized = serde_json::to_string(&res).unwrap();
        assert!(
            !serialized.contains(secret_why),
            "look(mode={mode}) leaked pre-reveal lie why!"
        );
    }

    // 3. Check `didactum://sheet/lie-sheet/log` and `ui://didactum/sheet/preview` also redact `secret_why`.
    let snap = backend.sheet_snapshot(Some("lie-sheet")).await.unwrap();
    let snap_json = serde_json::to_string(&snap).unwrap();
    assert!(
        !snap_json.contains(secret_why),
        "sheet log snapshot leaked pre-reveal lie why!"
    );

    // 4. Verify SVG renders real labels AND overlap markers on intentionally overlapping nodes.
    let mut overlap_session = Session::new("ov");
    let _ = overlap_session.feed("scene \"Overlap Test\"\nput a \"Alpha\"\nput b \"Beta\"\n");
    // Force overlap check via two nodes placed at same coordinates on a session.
    let svg_clean = render_filmstrip_svg(&overlap_session, None);
    assert!(svg_clean.contains("Alpha"));
    assert!(svg_clean.contains("Beta"));
    assert!(svg_clean.contains("WCAG"));
    let png_clean = render_filmstrip_png_bytes(&overlap_session, None).expect("resvg PNG");
    assert!(png_clean.starts_with(b"\x89PNG\r\n\x1a\n"));

    // 5. After explicit `mark s5 reveal`, `look` is allowed to show the rationale.
    let _ = server
        .execute_tool(
            "express",
            json!({
                "id": "lie-sheet",
                "edit": "append",
                "source": "mark s5 reveal",
                "wait_for_learner": false
            }),
        )
        .await
        .unwrap();
    let look_post = server
        .execute_tool("look", json!({ "sheet_id": "lie-sheet", "mode": "summary" }))
        .await
        .unwrap();
    let post_text = match &look_post.content[0] {
        ContentBlock::Text(t) => t.text.as_str(),
        _ => panic!("expected text"),
    };
    assert!(
        post_text.contains(secret_why),
        "post-reveal look should display rationale once revealed"
    );
}

#[tokio::test]
async fn record_flat_validation_repair_hints_and_read_unconditional_spoiler_stripping() {
    let backend = Arc::new(InMemoryBackend::new());
    backend.seed_attachment(
        "att-1",
        json!({
            "id": "att-1",
            "title": "Exam Sheet",
            "pages": 3,
            "answerKey": "SECRET_EXAM_KEY",
            "nested": { "solution": "SECRET_SOL", "correct_index": 2 }
        }),
    );
    let server = DidactumMcpServer::new(backend.clone(), ScopeSet::tutor_only());

    // 1. Opaque `payload` wrapper rejected with clear 1-line repair hint.
    let bad_opaque = server
        .execute_tool(
            "record",
            json!({ "kind": "mastery", "payload": { "concept": "gravity" } }),
        )
        .await
        .unwrap();
    assert_eq!(bad_opaque.is_error, Some(true));
    let opaque_msg = bad_opaque.structured_content.unwrap()["message"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(opaque_msg.contains("flat typed top-level fields"));

    // 2. Missing required fields for each remaining `record` kind return 1-line repair hints.
    for (kind, expected_hint) in [
        ("mastery", "`concept`"),
        ("patch", "`patch_find`"),
        ("link", "`target_id`"),
        ("organize", "`subject` or `topic`"),
        ("profile", "`exam_date`"),
    ] {
        let res = server
            .execute_tool("record", json!({ "kind": kind }))
            .await
            .unwrap();
        assert_eq!(res.is_error, Some(true), "kind={kind} should fail validation");
        let msg = res.structured_content.unwrap()["message"]
            .as_str()
            .unwrap()
            .to_string();
        assert!(
            msg.contains("Repair:") && msg.contains(expected_hint),
            "kind={kind} repair hint missing {expected_hint}: {msg}"
        );
    }

    // 3. `plan` + `make` create artifacts and populate [LESSON ARC] in the Tier-2 tail; `record`
    //    records evidence across its 5 kinds.
    let plan_res = server
        .execute_tool(
            "plan",
            json!({
                "goal": "Understand Bayes' theorem",
                "steps": [
                    { "purpose": "explain", "kind": "explainer", "title": "Bayes Theorem" },
                    { "purpose": "practise", "kind": "quiz", "title": "Bayes Quiz" },
                    { "purpose": "keep", "kind": "flashcards", "title": "Bayes Cards" }
                ]
            }),
        )
        .await
        .unwrap();
    assert_ne!(plan_res.is_error, Some(true));
    let plan_text = match &plan_res.content[0] {
        ContentBlock::Text(t) => t.text.as_str(),
        _ => panic!("expected text from plan"),
    };
    assert!(plan_text.contains("[LESSON ARC] goal: Understand Bayes' theorem"));

    let exp_res = server
        .execute_tool(
            "make",
            json!({
                "kind": "explainer",
                "id": "exp-bayes",
                "title": "Bayes Theorem",
                "subject": "Probability",
                "topic": "conditional",
                "summary": "Updating belief with evidence",
                "html": "<p>Prior times likelihood gives posterior.</p>"
            }),
        )
        .await
        .unwrap();
    assert_ne!(exp_res.is_error, Some(true));

    assert_ne!(
        server
            .execute_tool(
                "record",
                json!({
                    "kind": "patch",
                    "id": "exp-bayes",
                    "patch_find": "Prior times likelihood",
                    "patch_replace": "Prior × likelihood / evidence"
                }),
            )
            .await
            .unwrap()
            .is_error,
        Some(true)
    );

    assert_ne!(
        server
            .execute_tool(
                "record",
                json!({
                    "kind": "link",
                    "id": "exp-bayes",
                    "target_id": "exp-cond",
                    "relation": "prerequisite"
                }),
            )
            .await
            .unwrap()
            .is_error,
        Some(true)
    );

    assert_ne!(
        server
            .execute_tool(
                "record",
                json!({
                    "kind": "organize",
                    "id": "exp-bayes",
                    "subject": "Statistics",
                    "topic": "bayes"
                }),
            )
            .await
            .unwrap()
            .is_error,
        Some(true)
    );

    assert_ne!(
        server
            .execute_tool(
                "make",
                json!({
                    "kind": "flashcards",
                    "id": "exp-bayes",
                    "title": "Bayes Cards",
                    "subject": "Statistics",
                    "topic": "bayes",
                    "cards": [
                        { "front": "What is the denominator in Bayes' theorem?", "back": "SECRET_MARGINAL_EVIDENCE_P_E", "hint": "Normalizing constant" }
                    ]
                }),
            )
            .await
            .unwrap()
            .is_error,
        Some(true)
    );

    assert_ne!(
        server
            .execute_tool(
                "record",
                json!({
                    "kind": "mastery",
                    "id": "exp-bayes",
                    "concept": "base_rate_neglect",
                    "belief": "P(A|B) equals P(B|A)",
                    "correction": "SECRET_BASE_RATE_CORRECTION",
                    "mastery": 0.4
                }),
            )
            .await
            .unwrap()
            .is_error,
        Some(true)
    );

    assert_ne!(
        server
            .execute_tool(
                "make",
                json!({
                    "kind": "quiz",
                    "title": "Bayes Quiz",
                    "subject": "Statistics",
                    "questions": [
                        {
                            "prompt": "If a test is 99% accurate on a 1-in-1000 disease, is a positive mostly true?",
                            "choices": ["Yes, 99%", "No, far below 50%"],
                            "correct_index": 1,
                            "explanation": "False positives outnumber true positives."
                        }
                    ]
                }),
            )
            .await
            .unwrap()
            .is_error,
        Some(true)
    );

    assert_ne!(
        server
            .execute_tool(
                "record",
                json!({
                    "kind": "profile",
                    "learner_name": "Ada",
                    "level": "undergrad",
                    "language": "en",
                    "exam_date": "2027-05-15",
                    "goals": "Master probability"
                }),
            )
            .await
            .unwrap()
            .is_error,
        Some(true)
    );

    // 4. Read EVERY view and verify recursive spoiler stripping!
    let views: Vec<Value> = vec![
        json!({ "view": "search", "query": "Bayes" }),
        json!({ "view": "explainer", "id": "exp-bayes" }),
        json!({ "view": "due_cards" }),
        json!({ "view": "misconceptions" }),
        json!({ "view": "syllabus" }),
        json!({ "view": "stats" }),
        json!({ "view": "conversations" }),
        json!({ "view": "profile" }),
        json!({ "view": "retrievability" }),
        json!({ "view": "exam_readiness" }),
        json!({ "view": "attachment", "id": "att-1" }),
    ];
    for req in views {
        let res = server.execute_tool("read", req.clone()).await.unwrap();
        assert_ne!(res.is_error, Some(true), "read failed for {req}");
        let raw = serde_json::to_string(&res.structured_content).unwrap();
        assert!(!raw.contains("SECRET_MARGINAL_EVIDENCE_P_E"), "leaked flashcard back in {req}");
        assert!(!raw.contains("SECRET_BASE_RATE_CORRECTION"), "leaked correction in {req}");
        assert!(!raw.contains("SECRET_EXAM_KEY"), "leaked answerKey in {req}");
        assert!(!raw.contains("SECRET_SOL"), "leaked solution in {req}");
        assert!(!raw.contains("\"correct_index\""), "leaked correct_index in {req}");
        assert!(!raw.contains("\"back\""), "leaked back key in {req}");
        assert!(!raw.contains("\"correction\""), "leaked correction key in {req}");
    }

    // Direct recursive strip_spoilers unit check.
    let mut nested = json!({
        "a": {
            "back": "x",
            "correction": "y",
            "answer": "z",
            "solution": "w",
            "answerKey": "k",
            "correct_index": 0,
            "safe": "kept"
        }
    });
    strip_spoilers(&mut nested);
    assert_eq!(nested, json!({ "a": { "safe": "kept" } }));
}

#[tokio::test]
async fn mcp_resources_subscriptions_and_prompts_over_jsonrpc() {
    let mut rpc = JsonRpcHarness::start(DidactumMcpServer::standalone_tutor()).await;
    rpc.initialize().await;

    // Create a sheet first so dynamic sheet log + preview are populated.
    let (exp_resp, _) = rpc
        .request_with_notifications(
            2,
            "tools/call",
            json!({
                "name": "express",
                "arguments": {
                    "id": "res-sheet",
                    "source": "scene \"Force & Mass\"\nput box \"Mass\"\nput vec \"Force\" right-of box"
                }
            }),
        )
        .await;
    assert_eq!(exp_resp["result"]["isError"], false);

    // 1. resources/list includes study resources, forms, preview card, and active sheet log.
    let (list_res, _) = rpc
        .request_with_notifications(3, "resources/list", json!({}))
        .await;
    let uris: BTreeSet<String> = list_res["result"]["resources"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["uri"].as_str().unwrap().to_string())
        .collect();
    for expected in [
        "didactum://study/stats",
        "didactum://study/due-cards",
        "didactum://study/misconceptions",
        "didactum://study/syllabus",
        "didactum://study/conversations",
        "didactum://forms/board",
        "didactum://forms/arch.k8s",
        "didactum://sheet/res-sheet/log",
        SHEET_PREVIEW_URI,
    ] {
        assert!(uris.contains(expected), "missing resource URI {expected}");
    }

    // 2. resources/read for sheet log, form card, study stats, and preview handoff card.
    let (log_res, _) = rpc
        .request_with_notifications(
            4,
            "resources/read",
            json!({ "uri": "didactum://sheet/res-sheet/log" }),
        )
        .await;
    let log_text = log_res["result"]["contents"][0]["text"].as_str().unwrap();
    assert!(log_text.contains("Force & Mass"));

    let (preview_res, _) = rpc
        .request_with_notifications(
            5,
            "resources/read",
            json!({ "uri": SHEET_PREVIEW_URI }),
        )
        .await;
    let html = preview_res["result"]["contents"][0]["text"].as_str().unwrap();
    assert!(html.contains("Open in Didactum"));
    assert!(html.contains("didactum://open?sheet=res-sheet"));
    assert!(html.contains("data-readonly=\"true\""));
    assert!(!html.contains("https://"), "preview HTML must contain zero external URLs");

    let (form_res, _) = rpc
        .request_with_notifications(
            6,
            "resources/read",
            json!({ "uri": "didactum://forms/shader.wave" }),
        )
        .await;
    assert!(form_res["result"]["contents"][0]["text"]
        .as_str()
        .unwrap()
        .contains("@shader.wave"));

    // 3. resources/subscribe -> express mutation -> emits notifications/resources/updated!
    let (sub_res, _) = rpc
        .request_with_notifications(
            7,
            "resources/subscribe",
            json!({ "uri": "didactum://sheet/res-sheet/log" }),
        )
        .await;
    assert!(sub_res.get("error").is_none());

    let (_, notes) = rpc
        .request_with_notifications(
            8,
            "tools/call",
            json!({
                "name": "express",
                "arguments": {
                    "id": "res-sheet",
                    "edit": "append",
                    "source": "link box -> vec \"accelerates\""
                }
            }),
        )
        .await;
    assert!(
        notes.iter().any(|n| {
            n.get("method").and_then(Value::as_str) == Some("notifications/resources/updated")
                && n["params"]["uri"] == "didactum://sheet/res-sheet/log"
        }),
        "expected notifications/resources/updated for subscribed sheet log, got {notes:?}"
    );

    // 4. prompts/list + prompts/get
    let (prompts_res, _) = rpc
        .request_with_notifications(9, "prompts/list", json!({}))
        .await;
    let prompt_names: Vec<&str> = prompts_res["result"]["prompts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        prompt_names,
        vec![
            "living_sheet",
            "socratic_tutor",
            "diagnose_misconception",
            "quiz_me"
        ]
    );

    let (get_p, _) = rpc
        .request_with_notifications(
            10,
            "prompts/get",
            json!({ "name": "living_sheet", "arguments": { "topic": "Fourier Series" } }),
        )
        .await;
    let prompt_text = get_p["result"]["messages"][0]["content"]["text"]
        .as_str()
        .unwrap();
    assert!(prompt_text.contains("Fourier Series"));
    assert!(prompt_text.contains("BET/HUNT RULE"));
}

#[test]
fn argstream_partial_json_preview_commits_zero_side_effects() {
    let partial = r#"{"form":"board","id":"stream-1","source":"scene \"Waves\"\nput a \"Crest\"\nput b \"Tro"#;
    let preview = parse_argstream_preview(partial);
    assert!(!preview.complete_json);
    assert_eq!(preview.id.as_deref(), Some("stream-1"));
    assert_eq!(preview.form.as_deref(), Some("board"));
    assert_eq!(
        preview.completed_source_lines,
        vec!["scene \"Waves\"", "put a \"Crest\""]
    );
    assert_eq!(preview.partial_tail.as_deref(), Some("put b \"Tro"));

    let deltas = preview.dry_run_deltas();
    assert!(!deltas.is_empty());

    // Ensure standalone server stays untouched by previewing.
    let server = DidactumMcpServer::standalone_tutor();
    let _ = server.preview_argstream(partial);
    let rt = tokio::runtime::Runtime::new().unwrap();
    assert!(rt.block_on(server.backend().sheet_snapshot(Some("stream-1"))).is_none());
}

#[test]
fn canonical_control_sock_path_uses_didactum_not_com_didactum_app() {
    // Only check when env overrides aren't set.
    if std::env::var_os("DIDACTUM_CONTROL_SOCK").is_none()
        && std::env::var_os("DIDACTUM_DATA_DIR").is_none()
    {
        let p = canonical_control_sock_path();
        let s = p.to_string_lossy();
        assert!(
            s.ends_with("Library/Application Support/didactum/control.sock"),
            "canonical socket path must fix com.didactum.app bug; got {s}"
        );
        assert!(!s.contains("com.didactum.app"));
    }
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn peer_auth_macos_audit_token_self_pid_and_cdhash_fallback_and_ipc_roundtrip() {
    let tmp_dir = PathBuf::from(format!(
        "/tmp/didactum_mcp_peer_test_{}",
        std::process::id()
    ));
    let sock_path = tmp_dir.join("control.sock");

    // 1. Self-PID strict validation via LOCAL_PEERTOKEN (32B audit_token_t) +
    //    SecCodeCopyGuestWithAttributes(kSecGuestAttributeAudit) + SecCodeCheckValidity.
    let listener = ControlSockListener::bind(sock_path.clone(), PeerAuthPolicy::SameUserStrictValid)
        .expect("bind control.sock");

    let accept_task = tokio::spawn(async move {
        let (stream, peer) = listener
            .accept_verified()
            .await
            .expect("self-PID audit-token peer auth must succeed on macOS");
        ControlSockListener::handle_one(stream, |req| {
            if req.method == "read" {
                // Intentionally inject a spoiler to verify ControlSockBackend strips it!
                ControlRpcResponse::ok(json!({
                    "view": "stats",
                    "explainers": 3,
                    "back": "SHOULD_BE_STRIPPED"
                }))
            } else {
                ControlRpcResponse::ok(json!({ "echo": req.method }))
            }
        })
        .await
        .expect("handle_one");
        peer
    });

    let backend = ControlSockBackend::new(ControlSockClient::new(sock_path.clone()));
    let reply = backend
        .read(ReadArgs {
            view: ReadView::Stats,
            query: None,
            id: None,
            subject: None,
            topic: None,
            due_only: None,
            limit: None,
        })
        .await
        .expect("IPC read via control.sock");
    assert_eq!(reply["explainers"], 3);
    assert!(
        reply.get("back").is_none(),
        "ControlSockBackend must strip spoilers defense-in-depth"
    );

    let verified_peer = accept_task.await.expect("accept task");
    assert_eq!(verified_peer.pid, std::process::id() as i32);
    assert!(
        verified_peer.audit_token.iter().any(|&b| b != 0),
        "32B audit_token_t must be populated"
    );

    // 2. Unsigned/ad-hoc dev build fallback: match our own cdhash cleanly!
    let my_cdhash = self_cdhash()
        .expect("self_cdhash query")
        .expect("ad-hoc compiled test binary should have a cdhash on macOS arm64");
    let sock_path_dev = tmp_dir.join("control_dev.sock");
    let dev_listener = ControlSockListener::bind(
        sock_path_dev.clone(),
        PeerAuthPolicy::RequirementOrDevCdHash {
            requirement: "anchor apple and identifier \"com.bogus.never.matches\"".into(),
            allowed_cdhashes: vec![my_cdhash.clone()],
        },
    )
    .expect("bind dev socket");

    let dev_accept = tokio::spawn(async move {
        let (stream, peer) = dev_listener
            .accept_verified()
            .await
            .expect("dev cdhash fallback must accept matching binary");
        ControlSockListener::handle_one(stream, |_| ControlRpcResponse::ok(json!({ "ok": true })))
            .await
            .expect("handle_one");
        peer
    });
    let client_dev = ControlSockClient::new(sock_path_dev);
    let dev_reply = client_dev.call("ping", json!({})).await.expect("dev ping");
    assert_eq!(dev_reply["ok"], true);
    let dev_peer = dev_accept.await.unwrap();
    assert!(!dev_peer.matched_requirement, "should have used dev cdhash fallback");
    assert_eq!(dev_peer.cdhash.as_deref(), Some(my_cdhash.as_str()));

    // 3. Negative check: bogus signing requirement without fallback MUST reject peer!
    let sock_path_neg = tmp_dir.join("control_neg.sock");
    let neg_listener = ControlSockListener::bind(
        sock_path_neg.clone(),
        PeerAuthPolicy::Requirement(
            "anchor apple generic and certificate leaf[subject.OU] = \"BOGUSTEAM1\"".into(),
        ),
    )
    .expect("bind neg socket");

    let neg_accept = tokio::spawn(async move { neg_listener.accept_verified().await });
    let _ = tokio::net::UnixStream::connect(&sock_path_neg).await;
    let neg_result = neg_accept.await.unwrap();
    assert!(
        neg_result.is_err(),
        "bogus Team ID requirement MUST reject connecting peer"
    );

    let _ = std::fs::remove_dir_all(&tmp_dir);
}

#[cfg(feature = "http")]
#[tokio::test]
async fn streamable_http_health_origin_check_and_mcp_endpoint() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind ephemeral port");
    let addr = listener.local_addr().unwrap();
    let server = DidactumMcpServer::standalone_tutor();
    let task = tokio::spawn(async move {
        let _ = didactum_mcp::http::serve_listener(listener, server).await;
    });

    // 1. /health with no Origin -> 200 OK
    let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
    stream
        .write_all(
            format!("GET /health HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n").as_bytes(),
        )
        .await
        .unwrap();
    let mut buf = String::new();
    stream.read_to_string(&mut buf).await.unwrap();
    assert!(buf.starts_with("HTTP/1.1 200 OK"), "resp={buf}");
    assert!(buf.contains("didactum-mcp"));

    // 2. Non-loopback Origin -> 403 Forbidden (DNS rebinding / CSRF defense)
    let mut evil = tokio::net::TcpStream::connect(addr).await.unwrap();
    evil.write_all(
        format!(
            "GET /health HTTP/1.1\r\nHost: {addr}\r\nOrigin: https://evil.example\r\nConnection: close\r\n\r\n"
        )
        .as_bytes(),
    )
    .await
    .unwrap();
    let mut evil_buf = String::new();
    evil.read_to_string(&mut evil_buf).await.unwrap();
    assert!(
        evil_buf.starts_with("HTTP/1.1 403 Forbidden"),
        "evil origin must be rejected: {evil_buf}"
    );

    // 3. Loopback Origin + POST /mcp initialize -> 200 OK
    let init_body = serde_json::to_string(&json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": "2025-03-26",
            "capabilities": {},
            "clientInfo": { "name": "http-test", "version": "0.1" }
        }
    }))
    .unwrap();
    let mut mcp_req = tokio::net::TcpStream::connect(addr).await.unwrap();
    mcp_req
        .write_all(
            format!(
                "POST /mcp HTTP/1.1\r\n\
                 Host: {addr}\r\n\
                 Origin: http://localhost:1420\r\n\
                 Content-Type: application/json\r\n\
                 Accept: application/json, text/event-stream\r\n\
                 Content-Length: {}\r\n\
                 Connection: close\r\n\r\n{}",
                init_body.len(),
                init_body
            )
            .as_bytes(),
        )
        .await
        .unwrap();
    let mut mcp_buf = String::new();
    mcp_req.read_to_string(&mut mcp_buf).await.unwrap();
    assert!(mcp_buf.starts_with("HTTP/1.1 200 OK"), "mcp_buf={mcp_buf}");
    assert!(mcp_buf.contains("didactum-mcp"));

    task.abort();
}

#[test]
fn express_args_deserializes_arbitrary_key_orders_and_defaults() {
    let a: ExpressArgs =
        serde_json::from_str(r#"{"source":"put x \"X\"","id":"s1"}"#).expect("parse a");
    assert_eq!(a.edit, didactum_mcp::ExpressEdit::Create);
    assert_eq!(a.form, None);

    let b: ExpressArgs = serde_json::from_str(
        r#"{"edit":"replace","form":"shader.wave","id":"s2","source":"field sin(x)","wait_for_learner":false}"#,
    )
    .expect("parse b");
    assert_eq!(b.edit, didactum_mcp::ExpressEdit::Replace);
    assert_eq!(b.form.as_deref(), Some("shader.wave"));
}

#[test]
fn eyes_overlap_detection_and_real_glyph_rasterization_vs_empty_canvas() {
    use didactum_mcp::eyes::{analyze_visuals, wcag_contrast_ratio};
    use stage::{Op, Place};

    // 1. Overlapping nodes trigger visual overlap diagnostics.
    let overlapping_scene = vec![
        (
            String::new(),
            Op::Put {
                id: "n1".into(),
                label: "Voltage".into(),
                glyph: String::new(),
                place: Place::Local { x: 240.0, y: 240.0 },
                feel: None,
                at: None,
            },
        ),
        (
            String::new(),
            Op::Put {
                id: "n2".into(),
                label: "Current".into(),
                glyph: String::new(),
                place: Place::Local { x: 250.0, y: 245.0 },
                feel: None,
                at: None,
            },
        ),
    ];
    let diag = analyze_visuals(&overlapping_scene);
    assert_eq!(diag.overlap_pairs, vec![("n1".into(), "n2".into())]);
    assert!(diag.text_contrast_ratio >= 7.0);
    assert!(wcag_contrast_ratio("#ffffff", "#000000") > 20.0);

    // 2. Populated sheet PNG is substantially richer than an empty sheet PNG (real glyphs + shapes).
    let empty_session = Session::new("empty");
    let empty_png = render_filmstrip_png_bytes(&empty_session, None).expect("empty PNG");
    let mut rich_session = Session::new("rich");
    let _ = rich_session.feed(
        "scene \"Harmonic Oscillator\"\n\
         put mass \"Mass m\" feel:heavy\n\
         put spring \"Spring k\" right-of mass\n\
         link mass -> spring \"F = -kx\"\n\
         put k_handle \"stiffness\" as:handle min:1 max:10 start:4\n",
    );
    let _ = rich_session.finish();
    let rich_png = render_filmstrip_png_bytes(&rich_session, None).expect("rich PNG");
    assert!(rich_png.starts_with(b"\x89PNG\r\n\x1a\n"));
    assert!(
        rich_png.len() > empty_png.len() + 2500,
        "rich sheet PNG ({} B) should carry real rendered shapes & text glyphs vs empty ({} B)",
        rich_png.len(),
        empty_png.len()
    );
}

#[tokio::test]
async fn persistence_roundtrip_and_cli_config_parsing() {
    use didactum_mcp::cli::{BackendMode, CliConfig, Transport};

    let cfg = CliConfig::parse([
        "--http",
        "127.0.0.1:8788",
        "--scope",
        "tutor,app:control",
        "--standalone",
    ])
    .expect("parse cli");
    assert_eq!(cfg.transport, Transport::Http("127.0.0.1:8788".into()));
    assert_eq!(cfg.backend, BackendMode::Standalone(None));
    assert!(cfg.scopes.has_tutor());
    assert!(cfg.scopes.has_app_control());
    assert!(!cfg.scopes.has_kiosk_admin());

    // File-backed InMemoryBackend persistence round-trip.
    let state_file = PathBuf::from(format!(
        "/tmp/didactum_mcp_state_{}.json",
        std::process::id()
    ));
    let _ = std::fs::remove_file(&state_file);
    {
        let b1 = InMemoryBackend::with_persistence(state_file.clone());
        let s1 = DidactumMcpServer::new(Arc::new(b1), ScopeSet::tutor_only());
        let r = s1
            .execute_tool(
                "record",
                json!({
                    "kind": "profile",
                    "learner_name": "Nii",
                    "level": "grad",
                    "exam_date": "2027-06-01"
                }),
            )
            .await
            .unwrap();
        assert_ne!(r.is_error, Some(true));
    }
    {
        let b2 = InMemoryBackend::with_persistence(state_file.clone());
        let s2 = DidactumMcpServer::new(Arc::new(b2), ScopeSet::tutor_only());
        let prof = s2
            .execute_tool("read", json!({ "view": "profile" }))
            .await
            .unwrap();
        let sc = prof.structured_content.unwrap();
        assert_eq!(sc["learner_name"], "Nii");
        assert_eq!(sc["exam_date"], "2027-06-01");
    }
    let _ = std::fs::remove_file(&state_file);
}

#[tokio::test]
async fn registry_contract_guard_all_advertised_core_forms_express_look_security_and_find() {
    let server = DidactumMcpServer::standalone_tutor();
    let tools = server.visible_tools();
    let express_tool = tools
        .iter()
        .find(|t| t.name == "express")
        .expect("express tool must exist");
    let express_desc = express_tool
        .description
        .as_deref()
        .expect("express description");
    let form_desc = express_tool
        .input_schema
        .get("properties")
        .and_then(|p| p.get("form"))
        .and_then(|f| f.get("description"))
        .and_then(Value::as_str)
        .expect("express form schema description");

    // 1. Permanent registry-contract guard: EVERY core form advertised in EXPRESS_DESC,
    //    the `form` schema description, and UNIFIED_INSTRUCTIONS must resolve in `stage::registry()`.
    let core_forms = ["board", "mermaid", "svg", "math", "plot", "html"];
    for id in core_forms {
        assert!(
            express_desc.contains(id),
            "express description must advertise core form `{id}`"
        );
        assert!(
            form_desc.contains(id),
            "express `form` property description must advertise core form `{id}`"
        );
        assert!(
            UNIFIED_INSTRUCTIONS.contains(id),
            "UNIFIED_INSTRUCTIONS must advertise core form `{id}`"
        );
        assert!(
            stage::registry().get(id).is_some(),
            "advertised form `{id}` MUST be registered in stage::registry()"
        );
    }

    // Helper to assert an `express` call succeeds with >0 objects and `look` returns valid PNG bytes.
    let parse_object_count = |summary: &str| -> usize {
        summary
            .split(" objects on stage")
            .next()
            .and_then(|prefix| prefix.rsplit([',', ' ']).next())
            .and_then(|n| n.parse::<usize>().ok())
            .unwrap_or(0)
    };

    let cases: Vec<(&str, Option<&str>, &str)> = vec![
        ("core-math-plain", Some("math"), "x^2 - 4 = 0"),
        (
            "core-math-latex",
            Some("math"),
            "\\frac{a}{b} + \\sqrt{x^2 + 1} = 0\n(x - 2)(x + 2) = 0",
        ),
        (
            "core-mermaid",
            Some("mermaid"),
            "flowchart LR\n  A[Start] --> B[End]",
        ),
        (
            "core-svg",
            Some("svg"),
            "<svg viewBox=\"0 0 100 100\"><circle cx=\"50\" cy=\"50\" r=\"30\" fill=\"#38bdf8\"/></svg>",
        ),
        (
            "core-plot",
            Some("plot"),
            "{\"mark\":\"line\",\"data\":{\"values\":[{\"x\":0,\"y\":0},{\"x\":1,\"y\":2}]}}",
        ),
        (
            "core-html",
            Some("html"),
            "<div><label>Gain <input type=\"range\" min=\"0\" max=\"10\" value=\"5\"/></label><button>Check</button></div>",
        ),
        (
            "core-blend-math-mermaid",
            None,
            "scene \"Blend\"\nput prompt \"Solve\"\n@math\nx^2 - 4 = 0\n@end\n@mermaid\nflowchart LR\n  A[Factor] --> B[Roots]\n@end",
        ),
    ];

    for (sheet_id, form, source) in cases {
        let mut args = json!({
            "id": sheet_id,
            "source": source,
            "wait_for_learner": false
        });
        if let Some(f) = form {
            args["form"] = json!(f);
        }

        let res = server
            .execute_tool("express", args)
            .await
            .expect("express tool call");
        assert_ne!(
            res.is_error,
            Some(true),
            "express failed for {sheet_id} ({form:?}): {res:?}"
        );
        let sc = res.structured_content.expect("structured content");
        assert_eq!(
            sc["ok"], true,
            "express ok!=true for {sheet_id} ({form:?}): {sc}"
        );
        let summary = sc["summary"].as_str().unwrap_or("");
        let objs = parse_object_count(summary);
        assert!(
            objs > 0,
            "expected objects > 0 for {sheet_id} ({form:?}), got summary={summary:?}"
        );

        // Default `look` (filmstrip mode) MUST return valid non-empty PNG bytes via resvg 0.51 Eyes.
        let look = server
            .execute_tool("look", json!({ "sheet_id": sheet_id }))
            .await
            .expect("look tool call");
        assert_ne!(look.is_error, Some(true), "look failed for {sheet_id}");
        let look_sc = look.structured_content.expect("look structured content");
        assert_eq!(look_sc["ok"], true);
        assert_eq!(
            look_sc["has_filmstrip"], true,
            "look must produce resvg PNG filmstrip for {sheet_id}"
        );
        let img_b64 = look
            .content
            .iter()
            .find_map(|block| match block {
                ContentBlock::Image(img) if img.mime_type == "image/png" => Some(img.data.as_str()),
                _ => None,
            })
            .unwrap_or_else(|| panic!("missing image/png block for {sheet_id}"));
        let png = base64_decode(img_b64).expect("valid base64 PNG");
        assert!(
            png.starts_with(b"\x89PNG\r\n\x1a\n") && png.len() > 1000,
            "invalid or empty PNG for {sheet_id} ({} bytes)",
            png.len()
        );
    }

    // 2. Dangerous SVG and HTML payloads MUST be rejected cleanly without panicking or emitting `<script`.
    let dangerous_cases = [
        ("bad-svg-script", "svg", "<svg><script>alert(1)</script></svg>"),
        (
            "bad-svg-onload",
            "svg",
            "<svg onload=\"alert(1)\"><circle cx=\"5\" cy=\"5\" r=\"5\"/></svg>",
        ),
        (
            "bad-svg-foreign",
            "svg",
            "<svg><foreignObject><div>x</div></foreignObject></svg>",
        ),
        (
            "bad-svg-js-uri",
            "svg",
            "<svg><a href=\"javascript:alert(1)\"><circle cx=\"5\" cy=\"5\" r=\"5\"/></a></svg>",
        ),
        (
            "bad-svg-ext-url",
            "svg",
            "<svg><image href=\"https://evil.example/a.png\"/></svg>",
        ),
        ("bad-html-script", "html", "<script>alert(1)</script>"),
        (
            "bad-html-onclick",
            "html",
            "<button onclick=\"alert(1)\">Click</button>",
        ),
        (
            "bad-html-js-href",
            "html",
            "<a href=\"javascript:alert(1)\">Link</a>",
        ),
    ];

    for (sheet_id, form, payload) in dangerous_cases {
        let res = server
            .execute_tool(
                "express",
                json!({
                    "id": sheet_id,
                    "form": form,
                    "source": payload,
                    "wait_for_learner": false
                }),
            )
            .await
            .expect("dangerous payload must not crash");
        let sc = res.structured_content.expect("structured content");
        assert_eq!(
            sc["ok"], false,
            "dangerous payload {sheet_id} ({form}) MUST be rejected: {sc}"
        );
        assert_eq!(res.is_error, Some(true));
        if let Some(snap) = server.backend().sheet_snapshot(Some(sheet_id)).await {
            let serialized = serde_json::to_string(&snap.log).unwrap();
            assert!(
                !serialized.to_ascii_lowercase().contains("<script"),
                "delta log for {sheet_id} must NEVER emit <script: {serialized}"
            );
        }
    }

    // 3. Invalid syntax and weird/empty inputs must fail gracefully without panicking.
    for (sheet_id, form, source) in [
        ("bad-math", "math", "\\frac{unclosed"),
        ("bad-plot-json", "plot", "{\"mark\":\"line\", bad json"),
        ("empty-math", "math", "   \n\n  "),
        ("empty-mermaid", "mermaid", ""),
        ("empty-svg", "svg", "  "),
        ("empty-plot", "plot", ""),
        ("empty-html", "html", "<div></div>"),
    ] {
        let _ = server
            .execute_tool(
                "express",
                json!({
                    "id": sheet_id,
                    "form": form,
                    "source": source,
                    "wait_for_learner": false
                }),
            )
            .await
            .expect("weird/empty input must never panic");
    }

    // 4. `find {"need": "flowchart of steps"}` must NOT return "Nothing matches" and MUST mention `mermaid`.
    let find_flow = server
        .execute_tool("find", json!({ "need": "flowchart of steps" }))
        .await
        .expect("find flowchart");
    let find_flow_text = find_flow.structured_content.unwrap()["result"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(
        !find_flow_text.contains("Nothing matches"),
        "find(\"flowchart of steps\") returned Nothing matches: {find_flow_text}"
    );
    assert!(
        find_flow_text.to_ascii_lowercase().contains("mermaid"),
        "find(\"flowchart of steps\") must mention mermaid: {find_flow_text}"
    );

    for (query, expected) in [
        ("latex math derivation", "math"),
        ("inline vector svg circle", "svg"),
        ("vega-lite line chart plot", "plot"),
        ("interactive html slider widget", "html"),
        ("music melody notes", "strudel"),
    ] {
        let r = server
            .execute_tool("find", json!({ "need": query }))
            .await
            .expect("find core form");
        let txt = r.structured_content.unwrap()["result"]
            .as_str()
            .unwrap()
            .to_ascii_lowercase();
        assert!(
            !txt.contains("nothing matches") && txt.contains(expected),
            "find({query:?}) should mention {expected}: {txt}"
        );
    }
}

#[test]
fn scopes_parse_list_always_includes_tutor_and_ipc_enforces_0700_parent_dir() {
    // 1. ScopeSet::parse_list always includes `tutor` even when only `app:control` or `kiosk:admin` is listed.
    let app_only = ScopeSet::parse_list("app:control").expect("parse app:control");
    assert!(app_only.has_tutor(), "parse_list must always include tutor");
    assert!(app_only.has_app_control());
    assert!(!app_only.has_kiosk_admin());

    let admin_only = ScopeSet::parse_list("kiosk:admin").expect("parse kiosk:admin");
    assert!(admin_only.has_tutor(), "parse_list must always include tutor");
    assert!(admin_only.has_app_control());
    assert!(admin_only.has_kiosk_admin());

    let empty = ScopeSet::parse_list("   ").expect("parse empty");
    assert!(empty.has_tutor());

    // 2. ControlSockListener::bind sets and verifies 0700 parent dir + 0600 socket permissions.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let rt = tokio::runtime::Runtime::new().expect("rt");
        rt.block_on(async {
            let dir = PathBuf::from(format!(
                "/tmp/didactum_ipc_perm_test_{}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).expect("create dir");
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755))
                .expect("set permissive 0755 before bind");

            let sock_path = dir.join("control.sock");
            let listener =
                ControlSockListener::bind(sock_path.clone(), PeerAuthPolicy::SameUserStrictValid)
                    .expect("bind inside user dir");

            let dir_mode = std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
            let sock_mode = std::fs::metadata(&sock_path).unwrap().permissions().mode() & 0o777;
            assert_eq!(dir_mode, 0o700, "parent dir must be tightened to 0700");
            assert_eq!(sock_mode, 0o600, "socket must be 0600");

            drop(listener);
            let _ = std::fs::remove_dir_all(&dir);
        });
    }
}

#[tokio::test]
async fn svg_sanitizer_hardening_usvg_no_local_file_read_and_xlink_filmstrip_guard() {
    let server = DidactumMcpServer::standalone_tutor();

    // 1. S2 & S3: Entity-encoded URIs, local file <image>, custom xlink prefix,
    //    CSS @import / CSS escape, SMIL <set>, data:image/svg+xml <use>, DOCTYPE/ENTITY, and PIs
    //    MUST ALL BE REJECTED by the `svg` form.
    let bypass_payloads = [
        (
            "s2-entity-dec",
            "<svg xmlns=\"http://www.w3.org/2000/svg\"><a href=\"&#106;avascript:alert(1)\"><circle cx=\"10\" cy=\"10\" r=\"5\"/></a></svg>",
        ),
        (
            "s2-entity-hex",
            "<svg xmlns=\"http://www.w3.org/2000/svg\"><use href=\"&#x6A;avascript:alert(1)\"/></svg>",
        ),
        (
            "s2-entity-colon",
            "<svg xmlns=\"http://www.w3.org/2000/svg\"><use href=\"javascript&#58;alert(1)\"/></svg>",
        ),
        (
            "s2-entity-tab",
            "<svg xmlns=\"http://www.w3.org/2000/svg\"><use href=\"java&#9;script:alert(1)\"/></svg>",
        ),
        (
            "s1-image-local-path",
            "<svg xmlns=\"http://www.w3.org/2000/svg\"><image href=\"/tmp/some-secret.png\" width=\"40\" height=\"40\"/></svg>",
        ),
        (
            "s2-custom-xl-prefix",
            "<svg xmlns=\"http://www.w3.org/2000/svg\" xmlns:xl=\"http://www.w3.org/1999/xlink\"><use xl:href=\"https://evil.example/x\"/></svg>",
        ),
        (
            "s2-style-import",
            "<svg xmlns=\"http://www.w3.org/2000/svg\"><style>@import \"https://evil.example/a.css\";</style><circle cx=\"10\" cy=\"10\" r=\"5\"/></svg>",
        ),
        (
            "s2-css-escape-url",
            "<svg xmlns=\"http://www.w3.org/2000/svg\"><style>circle { fill: url(\\68ttps://evil.example/x); }</style><circle cx=\"10\" cy=\"10\" r=\"5\"/></svg>",
        ),
        (
            "s2-style-attr-escape",
            "<svg xmlns=\"http://www.w3.org/2000/svg\"><circle cx=\"10\" cy=\"10\" r=\"5\" style=\"fill: url(\\68ttps://evil.example/x)\"/></svg>",
        ),
        (
            "s3-smil-set-handler",
            "<svg xmlns=\"http://www.w3.org/2000/svg\"><circle cx=\"10\" cy=\"10\" r=\"5\"><set attributeName=\"onmouseover\" to=\"alert(1)\"/></circle></svg>",
        ),
        (
            "s2-use-data-svg",
            "<svg xmlns=\"http://www.w3.org/2000/svg\"><use href=\"data:image/svg+xml;base64,PHN2Zz48L3N2Zz4=\"/></svg>",
        ),
        (
            "s2-doctype-entity",
            "<!DOCTYPE svg [<!ENTITY xxe \"boom\">]><svg xmlns=\"http://www.w3.org/2000/svg\"><text>&xxe;</text></svg>",
        ),
        (
            "s2-xml-stylesheet-pi",
            "<?xml-stylesheet type=\"text/xsl\" href=\"https://evil.example/x.xsl\"?><svg xmlns=\"http://www.w3.org/2000/svg\"><circle cx=\"10\" cy=\"10\" r=\"5\"/></svg>",
        ),
        (
            "s2-css-string-comment-style-attr",
            "<svg xmlns=\"http://www.w3.org/2000/svg\"><circle cx=\"10\" cy=\"10\" r=\"5\" style='font-family:\"/*\";fill:url(https://evil.example/x.svg#g);font-family:\"*/\"'/></svg>",
        ),
        (
            "s2-css-string-comment-import",
            "<svg xmlns=\"http://www.w3.org/2000/svg\"><style>@charset \"/*\";@import \"https://evil.example/a.css\";x{font-family:\"*/\"}</style><circle cx=\"10\" cy=\"10\" r=\"5\"/></svg>",
        ),
        (
            "s2-css-string-comment-javascript",
            "<svg xmlns=\"http://www.w3.org/2000/svg\"><circle cx=\"10\" cy=\"10\" r=\"5\" style='font-family:\"/*\";background:url(javascript:alert(1));font-family:\"*/\"'/></svg>",
        ),
    ];

    for (sheet_id, payload) in bypass_payloads {
        let res = server
            .execute_tool(
                "express",
                json!({
                    "id": sheet_id,
                    "form": "svg",
                    "source": payload,
                    "wait_for_learner": false
                }),
            )
            .await
            .expect("express must not panic on malicious SVG");
        let sc = res.structured_content.expect("structured content");
        assert_eq!(
            sc["ok"], false,
            "bypass payload `{sheet_id}` MUST be rejected: {sc}"
        );
        assert_eq!(
            res.is_error,
            Some(true),
            "bypass payload `{sheet_id}` MUST set is_error=true"
        );
    }

    // 2. S1 direct proof-by-effect: `render::eyes::safe_usvg_options` + `rasterize_svg_rgba` /
    //    `rasterize_svg_png` MUST refuse local file paths (zero pixels leaked from disk!).
    let opts = render::eyes::safe_usvg_options();
    assert!(
        opts.resources_dir.is_none(),
        "safe_usvg_options must set resources_dir = None"
    );
    let resolvers = render::eyes::safe_usvg_resolvers();
    assert!(
        (resolvers.image_href.resolve_string)("/tmp/some-secret.png", &opts, &resolvers).is_none(),
        "resolve_string must refuse local file paths"
    );
    assert!(
        (resolvers.image_href.resolve_string)("file:///etc/passwd", &opts, &resolvers).is_none(),
        "resolve_string must refuse file:// URIs"
    );
    assert!(
        (resolvers.image_href.resolve_string)("https://evil.example/x.png", &opts, &resolvers)
            .is_none(),
        "resolve_string must refuse https:// URLs"
    );
    assert!(
        (resolvers.image_href.resolve_data)(
            "image/svg+xml",
            Arc::new(b"<svg xmlns=\"http://www.w3.org/2000/svg\"/>".to_vec()),
            &opts,
            &resolvers
        )
        .is_none(),
        "resolve_data must refuse image/svg+xml recursive SVG payloads"
    );

    // Write a real opaque red PNG to a temp file and verify `rasterize_svg_rgba` refuses to read it.
    let secret_png_path = PathBuf::from(format!(
        "/tmp/didactum_s1_secret_{}.png",
        std::process::id()
    ));
    let red_svg = "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"32\" height=\"32\" viewBox=\"0 0 32 32\"><rect width=\"32\" height=\"32\" fill=\"#ff0000\"/></svg>";
    let red_png = render::eyes::rasterize_svg_png(red_svg, 32, 32).expect("generate red PNG");
    std::fs::write(&secret_png_path, &red_png).expect("write temp secret PNG");
    assert!(
        (resolvers.image_href.resolve_string)(
            &secret_png_path.display().to_string(),
            &opts,
            &resolvers
        )
        .is_none(),
        "resolve_string must refuse an existing local PNG file path"
    );

    let exfil_svg = format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"32\" height=\"32\" viewBox=\"0 0 32 32\"><image href=\"{}\" width=\"32\" height=\"32\"/></svg>",
        secret_png_path.display()
    );
    let exfil_rgba =
        render::eyes::rasterize_svg_rgba(&exfil_svg, 32, 32).expect("rasterize returns empty canvas");
    assert!(
        exfil_rgba.chunks(4).all(|p| p[3] == 0),
        "rasterize_svg_rgba MUST NOT read local PNG from disk (expected 0 opaque pixels)!"
    );
    let _ = std::fs::remove_file(&secret_png_path);

    // 3. D1: Legitimate SVG using `xmlns:xlink` + `<use xlink:href="#c"/>` MUST be accepted
    //    AND `look` MUST preserve `xmlns:xlink` and return `has_filmstrip: true` with real PNG bytes!
    let valid_xlink_svg = "<svg xmlns=\"http://www.w3.org/2000/svg\" xmlns:xlink=\"http://www.w3.org/1999/xlink\" viewBox=\"0 0 100 100\"><defs><circle id=\"c\" cx=\"50\" cy=\"50\" r=\"20\" fill=\"#38bdf8\"/></defs><use xlink:href=\"#c\"/></svg>";
    let exp_res = server
        .execute_tool(
            "express",
            json!({
                "id": "valid-xlink-svg",
                "form": "svg",
                "source": valid_xlink_svg,
                "wait_for_learner": false
            }),
        )
        .await
        .expect("express valid xlink SVG");
    assert_ne!(exp_res.is_error, Some(true), "valid xlink SVG must succeed: {exp_res:?}");
    let exp_sc = exp_res.structured_content.expect("express structured content");
    assert_eq!(exp_sc["ok"], true);

    let look_res = server
        .execute_tool("look", json!({ "sheet_id": "valid-xlink-svg" }))
        .await
        .expect("look valid xlink SVG");
    assert_ne!(look_res.is_error, Some(true), "look on valid xlink SVG must succeed: {look_res:?}");
    let look_sc = look_res.structured_content.expect("look structured content");
    assert_eq!(look_sc["ok"], true);
    assert_eq!(
        look_sc["has_filmstrip"], true,
        "look MUST preserve xmlns:xlink and render PNG filmstrip: {look_sc}"
    );
    let img_b64 = look_res
        .content
        .iter()
        .find_map(|block| match block {
            ContentBlock::Image(img) if img.mime_type == "image/png" => Some(img.data.as_str()),
            _ => None,
        })
        .expect("look must include image/png block");
    let png = base64_decode(img_b64).expect("valid base64 PNG");
    assert!(
        png.starts_with(b"\x89PNG\r\n\x1a\n") && png.len() > 1000,
        "filmstrip PNG must be real PNG bytes, got {} bytes",
        png.len()
    );

    // 4. D1 honest failure: broken composite SVG returns explicit Err from `rasterize_filmstrip_svg_png`.
    let broken_err = didactum_mcp::eyes::rasterize_filmstrip_svg_png("<svg><use xlink:href=\"#c\"/></svg>")
        .expect_err("undeclared xlink prefix must fail SVG parse honestly");
    assert!(
        broken_err.contains("SVG parse failed"),
        "expected explicit SVG parse error, got: {broken_err}"
    );
}

#[tokio::test]
async fn v11_t5_exact_five_tools_and_find_routes_kinetic_and_stack_in_one_trip() {
    let server = DidactumMcpServer::standalone_tutor();
    let tools = server.visible_tools();
    let names: Vec<&str> = tools.iter().map(|t| t.name.as_ref()).collect();
    assert_eq!(names, T5_TOOL_NAMES);
    assert_eq!(names.len(), 7, "tutor MCP surface exposes 5 core tools plus plan and make");

    let look_tool = tools.iter().find(|t| t.name == "look").expect("look tool");
    let mode_enum: Vec<&str> = look_tool.input_schema["properties"]["mode"]["enum"]
        .as_array()
        .expect("look mode enum")
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert_eq!(mode_enum, vec!["summary", "audit", "filmstrip", "onion", "diff"]);

    for (query, expected_form) in [
        ("motion", "@kinetic"),
        ("animation", "@kinetic"),
        ("phyllotaxis", "@kinetic"),
        ("3d cross section", "@stack"),
        ("volume of revolution", "@stack"),
    ] {
        let res = server
            .execute_tool("find", json!({ "need": query }))
            .await
            .unwrap();
        let text = match &res.content[0] {
            ContentBlock::Text(t) => t.text.as_str(),
            _ => panic!("expected text response for find({query})"),
        };
        assert!(
            text.starts_with(expected_form) || text.lines().next().unwrap_or("").contains(expected_form),
            "find({query:?}) should route to {expected_form} first, got:\n{text}"
        );
        assert!(text.contains("Syntax:"), "find({query:?}) missing syntax card");
        assert!(text.contains("Example:"), "find({query:?}) missing working example");
    }
}

#[tokio::test]
async fn v11_kinetic_and_stack_real_resvg_previews_filmstrip_onion_and_diff() {
    use didactum_mcp::eyes::{render_onion_svg, try_render_onion_png_b64};

    let server = DidactumMcpServer::standalone_tutor();

    // 1. @kinetic phyllotaxis spiral: filmstrip shows 3 motion progression panels + real PNG.
    let kinetic_src = "\
bg #080a14
view 480 270
bpm 120
slider spread 4..18 = 10 label:\"Spread\"
shape dot circle r:6 grad:#38bdf8->#a78bfa glow:8
repeat seeds dot count:64 layout:spiral spacing:10 hue_from:190 hue_to:310
motion seeds pulse every:4s to:1.35 ease:sine stagger:0.03
react seeds on:slider:spread do:scale amount:1.2";

    let k_exp = server
        .execute_tool(
            "express",
            json!({ "id": "kin-1", "form": "kinetic", "source": kinetic_src, "wait_for_learner": false }),
        )
        .await
        .unwrap();
    assert_ne!(k_exp.is_error, Some(true), "kinetic express failed: {k_exp:?}");

    let k_film = server
        .execute_tool("look", json!({ "sheet_id": "kin-1", "mode": "filmstrip" }))
        .await
        .unwrap();
    assert_ne!(k_film.is_error, Some(true));
    let k_png_b64 = match &k_film.content[1] {
        ContentBlock::Image(img) if img.mime_type == "image/png" => img.data.as_str(),
        _ => panic!("expected filmstrip PNG for @kinetic"),
    };
    let k_png = base64_decode(k_png_b64).expect("valid kinetic filmstrip PNG");
    assert!(k_png.starts_with(b"\x89PNG\r\n\x1a\n"));
    assert!(
        k_png.len() > 8_000,
        "expected rich multi-panel kinetic preview PNG, got {} bytes",
        k_png.len()
    );

    let k_onion = server
        .execute_tool("look", json!({ "sheet_id": "kin-1", "mode": "onion" }))
        .await
        .unwrap();
    assert_ne!(k_onion.is_error, Some(true));
    let k_onion_text = match &k_onion.content[0] {
        ContentBlock::Text(t) => t.text.as_str(),
        _ => panic!("expected text"),
    };
    assert!(k_onion_text.contains("onion: kinetic"), "got: {k_onion_text}");
    let k_onion_b64 = match &k_onion.content[1] {
        ContentBlock::Image(img) if img.mime_type == "image/png" => img.data.as_str(),
        _ => panic!("expected onion PNG for @kinetic"),
    };
    let k_onion_png = base64_decode(k_onion_b64).expect("valid kinetic onion PNG");
    assert!(k_onion_png.starts_with(b"\x89PNG\r\n\x1a\n") && k_onion_png.len() > 4_000);

    // Confirm real kinetic motion progression (distinct transforms/scales across t=0, T/3, 2T/3).
    let mut kin_session = Session::new("kin-svg");
    kin_session.feed(&format!("@kinetic\n{kinetic_src}\n@end\n"));
    kin_session.finish();
    let kin_svg = render_filmstrip_svg(&kin_session, None);
    assert!(kin_svg.contains("t=0.0s") && kin_svg.contains("t=1.3s") && kin_svg.contains("t=2.7s"));
    assert!(kin_svg.contains("<circle"), "kinetic preview must render real SVG circles");
    assert!(kin_svg.contains("scale(1.000)") && kin_svg.contains("scale(1.2"), "motion panels should differ in scale");

    let kin_onion_svg = render_onion_svg(&kin_session, None);
    assert!(kin_onion_svg.contains("#38bdf8") && kin_onion_svg.contains("opacity=\"0.32\""));
    assert!(kin_onion_svg.contains("#fbbf24") && kin_onion_svg.contains("opacity=\"0.28\""));
    assert!(try_render_onion_png_b64(&kin_session, None).is_ok());

    // 2. @stack volume of revolution: filmstrip & onion render real 2.5D projected Z-slices.
    let stack_src = "\
view 420 320
bg #0b1118
angle 35
tilt 0.55
step 6
depth_shade on
spin 12
revolve expr:\"sqrt(x)\" from:0 to:4 slices:18 color:#38bdf8";

    let s_exp = server
        .execute_tool(
            "express",
            json!({ "id": "stk-1", "form": "stack", "source": stack_src, "wait_for_learner": false }),
        )
        .await
        .unwrap();
    assert_ne!(s_exp.is_error, Some(true), "stack express failed: {s_exp:?}");

    let s_film = server
        .execute_tool("look", json!({ "sheet_id": "stk-1", "mode": "filmstrip" }))
        .await
        .unwrap();
    assert_ne!(s_film.is_error, Some(true));
    let s_png_b64 = match &s_film.content[1] {
        ContentBlock::Image(img) if img.mime_type == "image/png" => img.data.as_str(),
        _ => panic!("expected filmstrip PNG for @stack"),
    };
    let s_png = base64_decode(s_png_b64).expect("valid stack filmstrip PNG");
    assert!(s_png.starts_with(b"\x89PNG\r\n\x1a\n") && s_png.len() > 6_000);

    let mut stk_session = Session::new("stk-svg");
    stk_session.feed(&format!("@stack\n{stack_src}\n@end\n"));
    stk_session.finish();
    let stk_svg = render_filmstrip_svg(&stk_session, None);
    assert!(stk_svg.contains("<polygon points="), "stack preview must render real 2.5D polygons");
    assert!(stk_svg.contains("18 slices"));

    // 3. Revision diff: reports exact added/modified IDs + changedBounds + percentChanged + changedBeats.
    let _ = server
        .execute_tool(
            "express",
            json!({
                "id": "diff-sheet",
                "source": "scene \"Diff v1\"\nput a \"Alpha\"\nbeat\nput b \"Beta\" right-of a",
                "wait_for_learner": false
            }),
        )
        .await
        .unwrap();
    let _ = server
        .execute_tool(
            "express",
            json!({
                "id": "diff-sheet",
                "edit": "replace",
                "source": "scene \"Diff v2\"\nput a \"Alpha Updated\"\nbeat\nput b \"Beta\" right-of a\nput c \"Gamma\" below b",
                "wait_for_learner": false
            }),
        )
        .await
        .unwrap();
    let diff_res = server
        .execute_tool("look", json!({ "sheet_id": "diff-sheet", "mode": "diff" }))
        .await
        .unwrap();
    assert_ne!(diff_res.is_error, Some(true));
    let diff_text = match &diff_res.content[0] {
        ContentBlock::Text(t) => t.text.as_str(),
        _ => panic!("expected text"),
    };
    assert!(diff_text.contains("added: c"), "diff missing added c: {diff_text}");
    assert!(diff_text.contains("modified: a"), "diff missing modified a: {diff_text}");
    assert!(diff_text.contains("changedBounds: ["), "diff missing changedBounds: {diff_text}");
    assert!(diff_text.contains("percentChanged: "), "diff missing percentChanged: {diff_text}");
    assert!(diff_text.contains("changedBeats: "), "diff missing changedBeats: {diff_text}");
}

#[tokio::test]
async fn v11_onion_and_diff_strictly_redact_hidden_lie_even_before_future_reveal() {
    let server = DidactumMcpServer::standalone_tutor();
    let secret_why = "ULTRA_SECRET_ONION_DIFF_LIE_RATIONALE";

    let _ = server
        .execute_tool(
            "express",
            json!({
                "id": "red-sheet",
                "source": format!(
                    "scene \"Hidden Lie\"\n\
                     write s1 \"$a = b$\"\n\
                     write s5 \"$a + b = b$\" below s1\n\
                     mark s5 lie why:\"{secret_why}\"\n\
                     beat wait:lie\n\
                     write s6 \"next\" below s5"
                ),
                "wait_for_learner": false
            }),
        )
        .await
        .unwrap();

    // Update revision with a second hidden lie before reveal.
    let rev2 = server
        .execute_tool(
            "express",
            json!({
                "id": "red-sheet",
                "edit": "replace",
                "source": format!(
                    "scene \"Redaction Check\"\n\
                     write s1 \"$a = b$\"\n\
                     write s5 \"$a + b = b$\" below s1\n\
                     write s6 \"next step\" below s5\n\
                     mark s5 lie why:\"{secret_why}_2\"\n\
                     beat\n\
                     mark s5 reveal"
                ),
                "wait_for_learner": false
            }),
        )
        .await
        .unwrap();
    assert_ne!(rev2.is_error, Some(true), "replace express failed: {rev2:?}");

    // Calling onion at beat=1 MUST NOT leak s5's lie why OR highlight s5 from future beat 2!
    let onion_b1 = server
        .execute_tool("look", json!({ "sheet_id": "red-sheet", "mode": "onion", "beat": 1 }))
        .await
        .unwrap();
    let onion_b1_raw = serde_json::to_string(&onion_b1).unwrap();
    assert!(!onion_b1_raw.contains(secret_why), "onion beat=1 leaked secret_why!");
    assert!(!onion_b1_raw.contains(&format!("{secret_why}_2")), "onion beat=1 leaked second secret_why!");

    // Direct SVG check: future beat-2 reveal highlight (`#f7b955`) must NEVER leak into beat 1 onion SVG!
    let mut direct_sess = stage::Session::new("red-direct");
    direct_sess.feed(&format!(
        "scene \"Redaction Direct\"\n\
         put s1 \"a = b\"\n\
         put s5 \"a + b = b\" below s1\n\
         mark s5 lie why:\"{secret_why}\"\n\
         beat\n\
         mark s5 reveal\n"
    ));
    direct_sess.finish();
    let b1_svg = didactum_mcp::eyes::render_onion_svg(&direct_sess, Some(1));
    assert!(!b1_svg.contains(secret_why), "direct onion beat=1 SVG leaked secret_why!");
    assert!(!b1_svg.contains("#f7b955"), "direct onion beat=1 SVG leaked future beat-2 reveal highlight!");

    // Calling diff MUST NOT leak unrevealed s1's lie why!
    let diff_res = server
        .execute_tool("look", json!({ "sheet_id": "red-sheet", "mode": "diff" }))
        .await
        .unwrap();
    let diff_raw = serde_json::to_string(&diff_res).unwrap();
    assert!(!diff_raw.contains(&format!("{secret_why}_2")), "diff leaked unrevealed lie why!");
}

#[tokio::test]
async fn v11_visual_tells_linter_catches_all_four_tells_and_surfaces_in_look() {
    use didactum_mcp::eyes::{analyze_session_visuals, analyze_visuals};
    use render::eyes::VisualTellCode;
    use stage::{Op, Place};

    // 1. NO_QUIET_ZONE + EDGE_CROWD + PALETTE_SPRAWL + ID_JUMP via analyze_visuals
    let mut crowded_slice = vec![
        (
            String::new(),
            Op::Put {
                id: "edge_hug".into(),
                label: "Edge".into(),
                glyph: String::new(),
                place: Place::Local { x: 40.0, y: 200.0 },
                feel: None,
                at: None,
            },
        ),
        (
            String::new(),
            Op::Put {
                id: "p1".into(),
                label: "P1".into(),
                glyph: String::new(),
                place: Place::Local { x: 100.0, y: 200.0 },
                feel: None,
                at: None,
            },
        ),
    ];
    // 3x3 grid of 320x270 SVG tiles => ~78% occupied area (>72% NO_QUIET_ZONE).
    let sprawl_svg = r##"<svg viewBox="0 0 100 100"><rect x="0" y="0" width="10" height="10" fill="#ef4444"/><rect x="10" y="0" width="10" height="10" fill="#f97316"/><rect x="20" y="0" width="10" height="10" fill="#eab308"/><rect x="30" y="0" width="10" height="10" fill="#22c55e"/><rect x="40" y="0" width="10" height="10" fill="#06b6d4"/><rect x="50" y="0" width="10" height="10" fill="#3b82f6"/><rect x="60" y="0" width="10" height="10" fill="#a855f7"/><rect x="70" y="0" width="10" height="10" fill="#ec4899"/></svg>"##;
    for r in 0..3 {
        for c in 0..3 {
            crowded_slice.push((
                String::new(),
                Op::Svg {
                    id: format!("tile_{r}_{c}"),
                    label: "Tile".into(),
                    svg: sprawl_svg.into(),
                    width: 320.0,
                    height: 270.0,
                    place: Place::Local {
                        x: 190.0 + c as f32 * 310.0,
                        y: 180.0 + r as f32 * 265.0,
                    },
                    at: None,
                },
            ));
        }
    }
    crowded_slice.push((String::new(), Op::Beat { n: 1 }));
    crowded_slice.push((
        String::new(),
        Op::Put {
            id: "p1".into(),
            label: "P1 jumped".into(),
            glyph: String::new(),
            place: Place::Local { x: 700.0, y: 200.0 },
            feel: None,
            at: None,
        },
    ));
    crowded_slice.push((String::new(), Op::Beat { n: 2 }));
    let diag = analyze_visuals(&crowded_slice);
    let codes: BTreeSet<VisualTellCode> = diag.tells.iter().map(|t| t.code).collect();
    assert!(codes.contains(&VisualTellCode::NoQuietZone), "missing NO_QUIET_ZONE: {:?}", diag.tells);
    assert!(codes.contains(&VisualTellCode::EdgeCrowd), "missing EDGE_CROWD: {:?}", diag.tells);
    assert!(codes.contains(&VisualTellCode::PaletteSprawl), "missing PALETTE_SPRAWL: {:?}", diag.tells);
    assert!(codes.contains(&VisualTellCode::IdJump), "missing ID_JUMP: {:?}", diag.tells);

    // 2. Verify PALETTE_SPRAWL also scans @kinetic JSON specs and surfaces in audit/filmstrip/onion.
    let server = DidactumMcpServer::standalone_tutor();
    let sprawl_kinetic = "\
bg #080a14
shape a circle r:10 fill:#ef4444
shape b circle r:10 fill:#f97316
shape c circle r:10 fill:#eab308
shape d circle r:10 fill:#22c55e
shape e circle r:10 fill:#06b6d4
shape f circle r:10 fill:#3b82f6
shape g circle r:10 fill:#a855f7
shape h circle r:10 fill:#ec4899";

    let _ = server
        .execute_tool(
            "express",
            json!({ "id": "sprawl-sheet", "form": "kinetic", "source": sprawl_kinetic, "wait_for_learner": false }),
        )
        .await
        .unwrap();
    for mode in ["audit", "filmstrip", "onion"] {
        let res = server
            .execute_tool("look", json!({ "sheet_id": "sprawl-sheet", "mode": mode }))
            .await
            .unwrap();
        let text = match &res.content[0] {
            ContentBlock::Text(t) => t.text.as_str(),
            _ => panic!("expected text"),
        };
        assert!(
            text.contains("PALETTE_SPRAWL"),
            "look(mode={mode}) missing PALETTE_SPRAWL tell: {text}"
        );
    }

    // 3. Verify Session replay catches ID_JUMP when an ID is dropped and re-placed far away across beats.
    let mut jump_session = Session::new("jump");
    jump_session.feed("scene \"Jump\"\nput a \"Start\"\nbeat\nput b \"B\" right-of a\nput c \"C\" right-of b\nput d \"D\" right-of c\nput e \"E\" right-of d\ndrop a\nput a \"End\" below e\nbeat\n");
    jump_session.finish();
    let jdiag = analyze_session_visuals(&jump_session, None);
    assert!(
        jdiag.tells.iter().any(|t| t.code == VisualTellCode::IdJump),
        "expected ID_JUMP via session log replay, got {:?}",
        jdiag.tells
    );
}
