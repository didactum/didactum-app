//! End-to-end JSON-RPC, resource, HTTP transport, and loopback attach integration tests
//! for standalone `stage-mcp`.

use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};
use stage_mcp::attach::{validate_loopback_url, AttachClient, AttachError};
use stage_mcp::cli::{AttachMode, CliConfig};
use stage_mcp::{StageMcpServer, LIVE_STAGE_URI};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

/// Helper that spawns the real `stage-mcp` binary over stdio and exchanges newline-delimited
/// JSON-RPC 2.0 frames.
struct StdioMcpClient {
    child: std::process::Child,
    stdin: std::process::ChildStdin,
    stdout: BufReader<std::process::ChildStdout>,
    next_id: u64,
}

impl StdioMcpClient {
    fn spawn(extra_args: &[&str]) -> Self {
        let bin = env!("CARGO_BIN_EXE_stage-mcp");
        let mut child = Command::new(bin)
            .args(extra_args)
            .env_remove("DIDACTUM_MCP_CONTROL_URL")
            .env_remove("DIDACTUM_MCP_URL")
            .env_remove("DIDACTUM_MCP_CONTROL_TOKEN")
            .env_remove("DIDACTUM_MCP_TOKEN")
            .env_remove("DIDACTUM_MCP_CONTROL_FILE")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn stage-mcp binary");

        let stdin = child.stdin.take().expect("child stdin");
        let stdout = BufReader::new(child.stdout.take().expect("child stdout"));
        let mut client = Self {
            child,
            stdin,
            stdout,
            next_id: 1,
        };
        client.initialize();
        client
    }

    fn send_raw(&mut self, msg: &Value) {
        let line = serde_json::to_string(msg).expect("serialize json-rpc");
        writeln!(self.stdin, "{line}").expect("write json-rpc line");
        self.stdin.flush().expect("flush stdin");
    }

    fn read_response(&mut self) -> Value {
        let mut line = String::new();
        let n = self.stdout.read_line(&mut line).expect("read json-rpc line");
        assert!(n > 0, "unexpected EOF from stage-mcp stdout");
        serde_json::from_str(&line).unwrap_or_else(|e| panic!("invalid JSON from server: {e}: {line}"))
    }

    fn request(&mut self, method: &str, params: Option<Value>) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        let mut req = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
        });
        if let Some(p) = params {
            req["params"] = p;
        }
        self.send_raw(&req);
        let resp = self.read_response();
        assert_eq!(resp["id"], json!(id), "mismatched json-rpc id: {resp}");
        resp
    }

    fn initialize(&mut self) {
        let init = self.request(
            "initialize",
            Some(json!({
                "protocolVersion": "2025-03-26",
                "capabilities": {},
                "clientInfo": { "name": "stage-mcp-test", "version": "0.1.0" }
            })),
        );
        assert!(
            init.get("error").is_none(),
            "initialize returned error: {init}"
        );
        assert_eq!(init["result"]["serverInfo"]["name"], "didactum-stage-mcp");
        assert!(init["result"]["capabilities"]["tools"].is_object());
        assert!(init["result"]["capabilities"]["resources"].is_object());

        self.send_raw(&json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized"
        }));
    }

    fn call_tool(&mut self, name: &str, arguments: Value) -> Value {
        self.request(
            "tools/call",
            Some(json!({
                "name": name,
                "arguments": arguments
            })),
        )
    }
}

impl Drop for StdioMcpClient {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// (a) `tools/list` returns exactly 3 tools (`stage_show`, `stage_find`, `stage_look`)
/// and stays strictly `<= 1,800 B`.
#[test]
fn a_tools_list_has_exact_three_o1_tools_under_1800_bytes() {
    let mut client = StdioMcpClient::spawn(&[]);
    let resp = client.request("tools/list", None);
    assert!(resp.get("error").is_none(), "tools/list error: {resp}");

    let tools = resp["result"]["tools"]
        .as_array()
        .expect("result.tools must be an array");
    let names: Vec<&str> = tools
        .iter()
        .map(|t| t["name"].as_str().expect("tool name"))
        .collect();
    assert_eq!(names, vec!["stage_show", "stage_find", "stage_look"]);

    // Verify `aim` is first in `stage_show` required params.
    let required = tools[0]["inputSchema"]["required"]
        .as_array()
        .expect("stage_show required");
    assert_eq!(required[0], "aim");

    // Both the raw literal and the full `{"tools":[...]}` wire object stay <= 1,800 bytes.
    let raw_bytes = StageMcpServer::tools_list_json().len();
    let result_bytes = serde_json::to_vec(&resp["result"]).expect("serialize result").len();
    assert!(
        raw_bytes <= 1_800,
        "TOOLS_JSON exceeded 1,800 bytes: {raw_bytes} B"
    );
    assert!(
        result_bytes <= 1_800,
        "tools/list result exceeded 1,800 bytes: {result_bytes} B"
    );
}

/// (b) `stage_show` creates a stage, emits compact JSON without raw `<svg>`/`<html>`,
/// increments `rev` on edit, and rejects raw vibration specs.
#[test]
fn b_stage_show_creates_edits_revs_and_rejects_raw_vibration() {
    let mut client = StdioMcpClient::spawn(&[]);

    // 1. Create a stage.
    let create = client.call_tool(
        "stage_show",
        json!({
            "aim": "Show how Earth orbits the Sun and receives sunlight.",
            "form": "board",
            "source": "scene \"Seasons\"\nput sun \"Sun\"\nput earth \"Earth\" right-of sun\nlink sun -> earth \"sunlight\"\nbeat"
        }),
    );
    assert!(create.get("error").is_none(), "stage_show protocol error: {create}");
    let result = &create["result"];
    assert_eq!(result["isError"], json!(false));

    let text = result["content"][0]["text"]
        .as_str()
        .expect("content[0].text");
    assert!(!text.contains("<svg"), "stage_show must never emit raw <svg>: {text}");
    assert!(!text.contains("<html"), "stage_show must never emit raw <html>: {text}");

    let payload: Value = serde_json::from_str(text).expect("compact JSON output");
    let stage_id = payload["id"].as_str().expect("id").to_string();
    assert!(!stage_id.is_empty());
    assert_eq!(payload["rev"], json!(1));
    assert!(payload["rendered_summary"].as_str().is_some_and(|s| !s.is_empty()));
    assert!(payload["audit_findings"].as_array().is_some_and(|a| a.is_empty()));

    // 2. Edit existing stage -> rev increments to 2.
    let edit = client.call_tool(
        "stage_show",
        json!({
            "aim": "Highlight Earth's axial tilt.",
            "form": "board",
            "id": stage_id,
            "edit": "append",
            "source": "mark earth spotlight\nbeat"
        }),
    );
    let edit_text = edit["result"]["content"][0]["text"]
        .as_str()
        .expect("edit text");
    let edit_payload: Value = serde_json::from_str(edit_text).expect("edit JSON");
    assert_eq!(edit_payload["id"], json!(stage_id));
    assert_eq!(edit_payload["rev"], json!(2));
    assert!(!edit_text.contains("<svg") && !edit_text.contains("<html"));

    // 2b. Better-form hint surfaces when using board for a specialized domain aim.
    let hinted = client.call_tool(
        "stage_show",
        json!({
            "aim": "Show kubernetes pods behind an ingress.",
            "form": "board",
            "source": "put pod \"Pod\"\nbeat"
        }),
    );
    let hinted_payload: Value = serde_json::from_str(
        hinted["result"]["content"][0]["text"].as_str().unwrap(),
    )
    .unwrap();
    assert!(
        hinted_payload["better_form_hint"]
            .as_str()
            .is_some_and(|h| h.contains("arch.k8s")),
        "expected better_form_hint for kubernetes aim: {hinted_payload}"
    );

    // 3. Reject raw vibration specs (ms/Hz).
    let raw_vib = client.call_tool(
        "stage_show",
        json!({
            "aim": "Feel a strong collision impulse.",
            "form": "haptics.motif",
            "source": "vibrate 250ms 140Hz"
        }),
    );
    assert_eq!(
        raw_vib["result"]["isError"],
        json!(true),
        "raw vibration spec must fail: {raw_vib}"
    );
    let vib_text = raw_vib["result"]["content"][0]["text"]
        .as_str()
        .expect("vib text");
    let vib_payload: Value = serde_json::from_str(vib_text).expect("vib JSON");
    let findings = vib_payload["audit_findings"]
        .as_array()
        .expect("audit_findings array");
    assert!(
        findings.iter().any(|f| {
            f["severity"] == "error"
                && f["message"]
                    .as_str()
                    .is_some_and(|m| m.to_ascii_lowercase().contains("vibration"))
        }),
        "expected raw vibration error finding, got: {findings:?}"
    );
}

/// (c) `stage_find` returns matching form card + syntax + working example in 1 call.
#[test]
fn c_stage_find_returns_card_and_example_in_one_call() {
    let mut client = StdioMcpClient::spawn(&[]);

    // Free-text query -> full card + syntax + example in 1 round trip!
    let k8s = client.call_tool("stage_find", json!({ "need": "kubernetes pods ingress" }));
    assert_eq!(k8s["result"]["isError"], json!(false));
    let k8s_text = k8s["result"]["content"][0]["text"]
        .as_str()
        .expect("k8s find text");
    assert!(k8s_text.contains("@arch.k8s"), "expected @arch.k8s card: {k8s_text}");
    assert!(k8s_text.contains("Syntax:"), "expected Syntax line: {k8s_text}");
    assert!(k8s_text.contains("Example:"), "expected Example block: {k8s_text}");
    assert!(k8s_text.contains("deploy "), "expected working example: {k8s_text}");

    // Family query -> also includes full card + example in 1 call!
    let chem = client.call_tool("stage_find", json!({ "need": "chem" }));
    let chem_text = chem["result"]["content"][0]["text"]
        .as_str()
        .expect("chem find text");
    assert!(chem_text.contains("@chem.molecule"), "expected chem.molecule: {chem_text}");
    assert!(chem_text.contains("Syntax:") && chem_text.contains("Example:"));

    // Empty need -> lists families cleanly.
    let families = client.call_tool("stage_find", json!({ "need": "" }));
    let fam_text = families["result"]["content"][0]["text"]
        .as_str()
        .expect("families text");
    assert!(fam_text.contains("arch") && fam_text.contains("audio") && fam_text.contains("board"));
}

/// (d) `stage_look` returns numeric audit + ASCII occupancy map.
#[test]
fn d_stage_look_returns_numeric_audit_and_ascii_occupancy_map() {
    let mut client = StdioMcpClient::spawn(&[]);

    // Create a stage with a dangling arrow so audit catches a concrete numeric finding too.
    let created = client.call_tool(
        "stage_show",
        json!({
            "aim": "Map request flow through a proxy and cache.",
            "form": "board",
            "source": "scene \"Proxy\"\nput client \"Client\"\nput cache \"Cache\" right-of client\nlink client -> missing_db \"miss\"\nbeat"
        }),
    );
    let created_payload: Value = serde_json::from_str(
        created["result"]["content"][0]["text"].as_str().unwrap(),
    )
    .unwrap();
    let stage_id = created_payload["id"].as_str().unwrap().to_string();

    // Summary mode includes outline + ASCII occupancy map.
    let summary = client.call_tool(
        "stage_look",
        json!({ "stage_id": stage_id, "mode": "summary" }),
    );
    assert_eq!(summary["result"]["isError"], json!(false));
    let summary_text = summary["result"]["content"][0]["text"]
        .as_str()
        .expect("summary text");
    assert!(summary_text.contains("scene \"Proxy\""), "expected scene outline: {summary_text}");
    assert!(summary_text.contains("map (! = overlap):"), "expected ASCII occupancy map: {summary_text}");
    assert!(
        summary_text.contains("=client") && summary_text.contains("=cache"),
        "expected legend entries for client and cache: {summary_text}"
    );

    // Audit mode includes numeric finding count + line/severity + ASCII occupancy map.
    let audit = client.call_tool(
        "stage_look",
        json!({ "stage_id": stage_id, "mode": "audit" }),
    );
    assert_eq!(audit["result"]["isError"], json!(false));
    let audit_text = audit["result"]["content"][0]["text"]
        .as_str()
        .expect("audit text");
    assert!(
        audit_text.contains("audit: 1 finding(s)"),
        "expected numeric audit count: {audit_text}"
    );
    assert!(audit_text.contains("missing_db"), "expected dangling target detail: {audit_text}");
    assert!(audit_text.contains("map (! = overlap):"), "expected ASCII map in audit: {audit_text}");

    // Filmstrip mode succeeds even without `--features eyes` (returns text + occupancy map).
    let film = client.call_tool(
        "stage_look",
        json!({ "stage_id": stage_id, "mode": "filmstrip" }),
    );
    assert_eq!(film["result"]["isError"], json!(false));
    let film_text = film["result"]["content"][0]["text"].as_str().expect("film text");
    assert!(film_text.contains("map (! = overlap):"));
}

/// (e) `resources/read` on `ui://didactum/stage/live` returns valid self-contained HTML
/// with zero external `http(s)://` script/link URLs.
#[test]
fn e_resources_read_live_stage_returns_self_contained_html_with_zero_external_urls() {
    let mut client = StdioMcpClient::spawn(&[]);

    // Populate a stage first so live HTML embeds its source + delta log.
    let _ = client.call_tool(
        "stage_show",
        json!({
            "aim": "Show a simple two-node circuit.",
            "form": "board",
            "source": "scene \"Live Shell\"\nput src \"Battery\"\nput lamp \"Lamp\" right-of src\nlink src -> lamp \"current\"\nbeat"
        }),
    );

    let listed = client.request("resources/list", None);
    assert!(listed.get("error").is_none(), "resources/list error: {listed}");
    let resources = listed["result"]["resources"]
        .as_array()
        .expect("resources array");
    assert!(
        resources.iter().any(|r| r["uri"] == LIVE_STAGE_URI),
        "expected {LIVE_STAGE_URI} in resources/list: {resources:?}"
    );

    let read = client.request(
        "resources/read",
        Some(json!({ "uri": LIVE_STAGE_URI })),
    );
    assert!(read.get("error").is_none(), "resources/read error: {read}");
    let contents = read["result"]["contents"]
        .as_array()
        .expect("contents array");
    assert_eq!(contents.len(), 1);
    assert_eq!(contents[0]["uri"], LIVE_STAGE_URI);
    assert_eq!(contents[0]["mimeType"], "text/html");

    let html = contents[0]["text"].as_str().expect("resource HTML text");
    assert!(html.starts_with("<!doctype html>"), "expected HTML5 doctype");
    assert!(html.contains("<didactum-stage"), "expected <didactum-stage> element");
    assert!(html.contains("Live Shell"), "expected active stage content in HTML");
    assert!(html.contains("</html>"), "expected closing </html>");

    // Strictly ZERO external http:// or https:// URLs anywhere in the HTML!
    let lower = html.to_ascii_lowercase();
    assert!(
        !lower.contains("http://") && !lower.contains("https://"),
        "live stage HTML must contain zero external http(s):// URLs"
    );
}

/// (f) `--attach` refuses non-loopback URLs (both unit-level and spawning the CLI binary).
#[test]
fn f_attach_refuses_non_loopback_urls() {
    let bad_urls = [
        "https://example.com",
        "https://127.0.0.1:8080",
        "http://example.com:8080",
        "http://127.0.0.1.evil.com:8080",
        "http://localhost.evil.com:8080",
        "http://127.0.0.1@evil.com:8080",
        "http://192.0.2.10:8080",
        "http://169.254.169.254:80",
        "http://0.0.0.0:8080",
        "http://127.0.0.1",
        "http://127.0.0.1:0",
        "file:///etc/passwd",
    ];
    for url in bad_urls {
        let err = validate_loopback_url(url).expect_err(&format!("must reject '{url}'"));
        assert!(
            matches!(err, AttachError::NonLoopbackUrl(_)),
            "unexpected error variant for '{url}': {err:?}"
        );
        assert!(
            CliConfig::parse_with_env(["--attach", url, "--token", "abc"], None, None, None)
                .is_err(),
            "CliConfig must reject --attach {url}"
        );
    }

    // Valid loopback forms succeed.
    assert_eq!(
        validate_loopback_url("http://127.0.0.1:4321").unwrap().connect_ip,
        "127.0.0.1"
    );
    assert_eq!(
        validate_loopback_url("http://localhost:4321").unwrap().connect_ip,
        "127.0.0.1"
    );
    assert_eq!(
        validate_loopback_url("http://[::1]:4321").unwrap().connect_ip,
        "::1"
    );

    // Spawning the actual binary with `--attach https://example.com` fails immediately with non-zero exit.
    let bin = env!("CARGO_BIN_EXE_stage-mcp");
    let output = Command::new(bin)
        .args(["--attach", "https://example.com", "--token", "deadbeef"])
        .output()
        .expect("run stage-mcp --attach https://example.com");
    assert!(
        !output.status.success(),
        "stage-mcp must exit non-zero for non-loopback --attach"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("non-loopback") || stderr.contains("loopback"),
        "expected loopback refusal on stderr, got: {stderr}"
    );
}

/// (g) Loopback attach against an ephemeral local mock HTTP server verifies:
/// - Bearer `Authorization` header sent to `POST /mcp/cmd/stage_rpc`
/// - `200 OK` response returned cleanly via MCP tool call
/// - `403 Forbidden` kiosk refusal propagated cleanly as an MCP tool error
/// - Standalone graceful fallback when `--attach` auto-discover finds no control file
struct RecordedRequest {
    req_line: String,
    auth: Option<String>,
    body: Value,
}

#[tokio::test]
async fn g_loopback_attach_verifies_bearer_header_and_kiosk_refusal() {
    let expected_token = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    let kiosk_active = Arc::new(Mutex::new(false));
    let seen_requests: Arc<Mutex<Vec<RecordedRequest>>> = Arc::new(Mutex::new(Vec::new()));

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind mock");
    let addr = listener.local_addr().expect("mock addr");

    let mock_kiosk = Arc::clone(&kiosk_active);
    let mock_seen = Arc::clone(&seen_requests);
    let mock_token = expected_token.to_string();

    let server_task = tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let mock_kiosk = Arc::clone(&mock_kiosk);
            let mock_seen = Arc::clone(&mock_seen);
            let mock_token = mock_token.clone();
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut tmp = [0u8; 4096];
                let head_end = loop {
                    let n = stream.read(&mut tmp).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                    if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        break pos;
                    }
                };
                let head = String::from_utf8_lossy(&buf[..head_end]).to_string();
                let mut lines = head.split("\r\n");
                let req_line = lines.next().unwrap_or("").to_string();
                let mut auth_header = None;
                let mut content_length = 0usize;
                for line in lines {
                    if let Some((k, v)) = line.split_once(':') {
                        if k.trim().eq_ignore_ascii_case("authorization") {
                            auth_header = Some(v.trim().to_string());
                        } else if k.trim().eq_ignore_ascii_case("content-length") {
                            content_length = v.trim().parse().unwrap_or(0);
                        }
                    }
                }
                let mut body = buf.split_off(head_end + 4);
                while body.len() < content_length {
                    let n = stream.read(&mut tmp).await.unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    body.extend_from_slice(&tmp[..n]);
                }
                body.truncate(content_length);
                let parsed_body: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);

                mock_seen.lock().unwrap().push(RecordedRequest {
                    req_line: req_line.clone(),
                    auth: auth_header.clone(),
                    body: parsed_body,
                });

                let expected_auth = format!("Bearer {mock_token}");
                let (status_line, resp_body) = if auth_header.as_deref() != Some(&expected_auth) {
                    (
                        "HTTP/1.1 401 Unauthorized",
                        json!({ "code": "UNAUTHORIZED", "message": "missing or invalid bearer token" }),
                    )
                } else if *mock_kiosk.lock().unwrap() {
                    (
                        "HTTP/1.1 403 Forbidden",
                        json!({
                            "code": "FORBIDDEN",
                            "message": "Kiosk Mode is active; control mutations are refused unless DIDACTUM_MCP_ALLOW_KIOSK=1"
                        }),
                    )
                } else {
                    (
                        "HTTP/1.1 200 OK",
                        json!({
                            "ok": true,
                            "stageId": "live-1",
                            "rev": 3,
                            "text": "2 changes, 2 objects on live Didactum stage \"live-1\" (rev 3)."
                        }),
                    )
                };

                let bytes = serde_json::to_vec(&resp_body).unwrap();
                let raw_resp = format!(
                    "{status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    bytes.len()
                );
                let _ = stream.write_all(raw_resp.as_bytes()).await;
                let _ = stream.write_all(&bytes).await;
                let _ = stream.shutdown().await;
            });
        }
    });

    let url = format!("http://127.0.0.1:{}", addr.port());
    let client = AttachClient::new(&url, expected_token).expect("valid loopback attach client");
    let server = StageMcpServer::with_attach(client);

    // 1. Authorized call succeeds and sends Bearer token to POST /mcp/cmd/stage_rpc.
    let ok_res = server
        .execute_tool(
            "stage_show",
            json!({
                "aim": "Draw in the attached Didactum window.",
                "form": "board",
                "source": "put a \"Alpha\"\nbeat"
            }),
        )
        .await
        .expect("execute_tool should return CallToolResult");
    assert_eq!(ok_res.is_error, Some(false));
    let ok_json: Value = serde_json::from_str(
        ok_res.content[0].as_text().expect("text block").text.as_str(),
    )
    .expect("compact stage_show JSON");
    assert_eq!(ok_json["id"], "live-1");
    assert_eq!(ok_json["rev"], 3);

    // Verify request line and Bearer header recorded by mock.
    {
        let seen = seen_requests.lock().unwrap();
        assert_eq!(seen.len(), 1);
        assert!(
            seen[0].req_line.starts_with("POST /mcp/cmd/stage_rpc "),
            "expected POST /mcp/cmd/stage_rpc, got {}",
            seen[0].req_line
        );
        assert_eq!(
            seen[0].auth.as_deref(),
            Some(format!("Bearer {expected_token}").as_str())
        );
        assert_eq!(seen[0].body["tool"], "stage_show");
    }

    // 2. Enable kiosk mode on mock -> 403 refusal propagates cleanly!
    *kiosk_active.lock().unwrap() = true;
    let kiosk_res = server
        .execute_tool(
            "stage_show",
            json!({
                "aim": "Attempt mutation while kiosk is active.",
                "form": "board",
                "source": "put b \"Beta\"\nbeat"
            }),
        )
        .await
        .expect("kiosk refusal returns CallToolResult::error");
    assert_eq!(kiosk_res.is_error, Some(true));
    let kiosk_text = &kiosk_res.content[0].as_text().expect("kiosk text").text;
    assert!(
        kiosk_text.contains("KIOSK_FORBIDDEN") && kiosk_text.contains("Kiosk Mode is active"),
        "expected kiosk refusal propagation, got: {kiosk_text}"
    );

    // 3. Wrong bearer token -> 401 unauthorized propagates cleanly!
    *kiosk_active.lock().unwrap() = false;
    let bad_client = AttachClient::new(&url, "wrong-token").expect("client");
    let bad_server = StageMcpServer::with_attach(bad_client);
    let unauth_res = bad_server
        .execute_tool(
            "stage_show",
            json!({
                "aim": "Attempt with wrong token.",
                "form": "board",
                "source": "put c \"Gamma\"\nbeat"
            }),
        )
        .await
        .expect("unauth returns CallToolResult::error");
    assert_eq!(unauth_res.is_error, Some(true));
    let unauth_text = &unauth_res.content[0].as_text().expect("unauth text").text;
    assert!(
        unauth_text.contains("UNAUTHORIZED"),
        "expected UNAUTHORIZED error, got: {unauth_text}"
    );

    // 4. Bare `--attach` with missing control file falls back gracefully to standalone mode.
    let cfg = CliConfig::parse_with_env(
        ["--attach", "--control-file", "/nonexistent/didactum/mcp-control.json"],
        None,
        None,
        None,
    )
    .expect("parse bare --attach");
    assert!(matches!(cfg.attach, AttachMode::AutoDiscover { .. }));
    assert!(
        cfg.resolve_attach_client()
            .expect("graceful standalone fallback")
            .is_none()
    );

    server_task.abort();
}

/// Streamable HTTP transport (`/mcp` + `/health`) test when `feature = "http"` is enabled.
#[cfg(feature = "http")]
#[tokio::test]
async fn h_streamable_http_serves_mcp_and_health() {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind http");
    let addr = listener.local_addr().expect("http addr");
    let server = StageMcpServer::new();

    let task = tokio::spawn(async move {
        let _ = stage_mcp::http::serve_listener(listener, server).await;
    });

    // 1. GET /health returns 200 OK JSON.
    let (status, body) = send_raw_http(
        addr,
        "GET /health HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
    )
    .await;
    assert_eq!(status, 200);
    assert!(body.contains("didactum-stage-mcp"), "unexpected health body: {body}");

    // 2. POST /mcp JSON-RPC initialize succeeds (200 OK).
    let init_payload = serde_json::to_string(&json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": "2025-03-26",
            "capabilities": {},
            "clientInfo": { "name": "http-test", "version": "0.1.0" }
        }
    }))
    .unwrap();
    let req = format!(
        "POST /mcp HTTP/1.1\r\n\
         Host: 127.0.0.1\r\n\
         Content-Type: application/json\r\n\
         Accept: application/json, text/event-stream\r\n\
         Content-Length: {}\r\n\
         Connection: close\r\n\r\n\
         {init_payload}",
        init_payload.len()
    );
    let (status, body) = send_raw_http(addr, &req).await;
    assert_eq!(status, 200, "POST /mcp initialize failed: {body}");
    assert!(
        body.contains("didactum-stage-mcp"),
        "expected serverInfo in /mcp response: {body}"
    );

    // 3. Unknown path returns 404.
    let (status, _) = send_raw_http(
        addr,
        "GET /nope HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
    )
    .await;
    assert_eq!(status, 404);

    task.abort();
}

#[cfg(feature = "http")]
async fn send_raw_http(addr: std::net::SocketAddr, raw_req: &str) -> (u16, String) {
    let mut stream = tokio::net::TcpStream::connect(addr)
        .await
        .expect("connect http server");
    stream
        .write_all(raw_req.as_bytes())
        .await
        .expect("write raw http");
    stream.flush().await.expect("flush raw http");

    let mut resp = Vec::new();
    let _ = stream.read_to_end(&mut resp).await;
    let text = String::from_utf8_lossy(&resp).into_owned();
    let status = text
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(0);
    (status, text)
}

/// Teacher Eyes SVG contact-sheet builder never leaks hidden misconception-hunt `why`
/// pre-reveal, and when compiled with `--features eyes` rasterizes a compact PNG filmstrip.
#[test]
fn i_eyes_filmstrip_svg_and_optional_resvg_hook() {
    let mut session = stage::Session::new("eyes-1");
    let _ = session.feed(
        "scene \"Lie Hunt\"\n\
         put a \"Correct\"\n\
         put b \"Trap\" right-of a\n\
         mark b lie why:\"SECRET_EXPLANATION\"\n\
         beat\n",
    );
    let _ = session.finish();

    let svg = stage_mcp::eyes::render_filmstrip_svg(&session, None);
    assert!(svg.starts_with("<svg") && svg.ends_with("</svg>"));
    assert!(
        !svg.contains("SECRET_EXPLANATION"),
        "filmstrip SVG must never leak hidden lie rationale pre-reveal"
    );

    #[cfg(feature = "eyes")]
    {
        let b64 = stage_mcp::eyes::render_filmstrip_png_b64(&session, None)
            .expect("eyes feature should rasterize PNG filmstrip");
        assert!(b64.starts_with("iVBORw0KGgo"), "expected PNG base64 header");
        // Compact filmstrip well under 60 KB raw (~80 KB base64).
        assert!(b64.len() <= 80_000, "filmstrip too large: {} b64 bytes", b64.len());
    }
    #[cfg(not(feature = "eyes"))]
    {
        assert!(stage_mcp::eyes::render_filmstrip_png_b64(&session, None).is_none());
    }
}

