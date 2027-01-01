//! The loopback server coding agents are pointed at: one stable address in front of the local
//! engine, whose port and key change at every launch.
//!
//! It forwards only to an engine on this Mac, so nothing sent through it leaves the machine,
//! and it counts what the engine writes back. Web pages are refused (any `Origin`, a fetch the
//! browser marks as coming from another site, or a `Host` that is not ours, which defeats DNS
//! rebinding).

use std::collections::VecDeque;
use std::convert::Infallible;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicU16, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll};
use std::time::Instant;

use http::{header, Method, Request, Response, StatusCode};
use http_body_util::{BodyExt, Full, Limited};
use hyper::body::{Body, Bytes, Frame, Incoming};
use hyper::service::service_fn;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::client::legacy::Client;
use hyper_util::rt::{TokioExecutor, TokioIo};
use protocol::{brand, ApiError};
use serde::Serialize;
use serde_json::{json, Value};
use tokio::net::TcpListener;
use tokio::task::JoinSet;

use crate::power::{Hold, KeepAwake};

const RECENT: usize = 40;
/// Agents send whole files and images.
const MAX_REQUEST_BYTES: usize = 64 * 1024 * 1024;
/// A non-streamed reply is read back to count it; a larger one is passed on uncounted.
const MAX_COUNTED_BYTES: usize = 8 * 1024 * 1024;

/// The engine to forward to, resolved per request.
#[derive(Debug, Clone)]
pub struct Upstream {
    /// Server root, without `/v1`.
    pub base_url: String,
    pub api_key: String,
    /// The model the person picked in the app.
    pub model: String,
    /// What an agent may ask for by name. Any other name becomes `model`.
    pub known: Vec<String>,
    /// The person's own, for every agent.
    pub custom_instructions: Option<String>,
}

/// Put the person's instructions at the end of the system prompt, in the shape the agent's API
/// has for one. Always the same bytes in the same place, so the engine's prefix cache holds.
fn add_instructions(path: &str, body: &mut Value, text: &str) {
    let block = tutor::custom_instructions_block(text);
    let append = |to: &mut Value| match to {
        Value::String(own) => {
            own.push_str("\n\n");
            own.push_str(&block);
        }
        Value::Array(parts) => parts.push(json!({ "type": "text", "text": block })),
        other => *other = json!(block),
    };
    match path {
        "/v1/messages" | "/v1/messages/count_tokens" => append(&mut body["system"]),
        "/v1/responses" => append(&mut body["instructions"]),
        "/v1/chat/completions" => {
            let Some(messages) = body["messages"].as_array_mut() else {
                return;
            };
            let is_system = |m: &Value| matches!(m["role"].as_str(), Some("system" | "developer"));
            match messages.iter_mut().take_while(|m| is_system(m)).last() {
                Some(system) => append(&mut system["content"]),
                None => messages.insert(0, json!({ "role": "system", "content": block })),
            }
        }
        _ => {}
    }
}

pub type Resolver =
    Arc<dyn Fn() -> Pin<Box<dyn Future<Output = Result<Upstream, String>> + Send>> + Send + Sync>;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LoggedRequest {
    pub id: u64,
    /// Unix milliseconds.
    pub at: i64,
    pub agent: &'static str,
    pub path: String,
    pub words: u64,
    pub ms: u64,
    pub ok: bool,
    /// Tokens a second while the model was writing.
    pub tok_s: Option<f64>,
    /// Still being written.
    pub live: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TrafficSnapshot {
    pub local_words_written: u64,
    /// Always zero: [`Gateway`] refuses any engine that is not on this Mac.
    pub external_words_sent: u64,
    /// Newest first.
    pub requests: Vec<LoggedRequest>,
}

#[derive(Default)]
struct Traffic {
    words: AtomicU64,
    ids: AtomicU64,
    recent: Mutex<VecDeque<LoggedRequest>>,
    in_flight: AtomicU64,
}

/// Counts a request from its arrival to the last byte of its reply.
struct InFlight(Arc<Traffic>, #[allow(dead_code, reason = "held, not read")] Option<Hold>);

impl InFlight {
    fn new(traffic: &Arc<Traffic>, awake: Option<&Arc<KeepAwake>>) -> Self {
        traffic.in_flight.fetch_add(1, Ordering::SeqCst);
        Self(Arc::clone(traffic), awake.map(KeepAwake::hold))
    }
}

impl Drop for InFlight {
    fn drop(&mut self) {
        self.0.in_flight.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Traffic {
    fn next_id(&self) -> u64 {
        self.ids.fetch_add(1, Ordering::Relaxed)
    }

    /// Log a request, or bring the one with its id up to date.
    fn record(&self, request: LoggedRequest) {
        if !request.live {
            self.words.fetch_add(request.words, Ordering::Relaxed);
        }
        let mut recent = self.recent.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(entry) = recent.iter_mut().find(|r| r.id == request.id) {
            *entry = request;
        } else {
            recent.push_front(request);
            recent.truncate(RECENT);
        }
    }
}

pub struct Gateway {
    wanted_port: u16,
    port: AtomicU16,
    traffic: Arc<Traffic>,
    task: tokio::sync::Mutex<Option<tokio::task::JoinHandle<()>>>,
    awake: Option<Arc<KeepAwake>>,
}

impl Gateway {
    /// `port` 0 binds any free one, for tests.
    pub fn new(port: u16) -> Self {
        Self {
            wanted_port: port,
            port: AtomicU16::new(port),
            traffic: Arc::default(),
            task: tokio::sync::Mutex::new(None),
            awake: None,
        }
    }

    /// Hold the Mac awake while an agent waits for an answer.
    pub fn keeping_awake(mut self, awake: Arc<KeepAwake>) -> Self {
        self.awake = Some(awake);
        self
    }

    /// `http://127.0.0.1:<port>`.
    pub fn base_url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port.load(Ordering::Relaxed))
    }

    pub fn traffic(&self) -> TrafficSnapshot {
        TrafficSnapshot {
            local_words_written: self.traffic.words.load(Ordering::Relaxed),
            external_words_sent: 0,
            requests: self
                .traffic
                .recent
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .iter()
                .cloned()
                .collect(),
        }
    }

    /// Requests being answered now.
    pub fn in_flight(&self) -> u64 {
        self.traffic.in_flight.load(Ordering::SeqCst)
    }

    /// Listen, unless already listening.
    pub async fn start(&self, resolver: Resolver) -> Result<(), ApiError> {
        let mut task = self.task.lock().await;
        if task.as_ref().is_some_and(|t| !t.is_finished()) {
            return Ok(());
        }
        let listener = TcpListener::bind(("127.0.0.1", self.wanted_port)).await.map_err(|e| {
            ApiError::unavailable(format!(
                "Port {} is taken by another app, so agents cannot reach {}: {e}",
                self.wanted_port,
                brand::DISPLAY
            ))
        })?;
        let port = listener.local_addr().map_err(|e| ApiError::internal(e.to_string()))?.port();
        self.port.store(port, Ordering::Relaxed);
        let server = Arc::new(Server {
            port,
            resolver,
            traffic: Arc::clone(&self.traffic),
            client: Client::builder(TokioExecutor::new()).build_http(),
            served: Mutex::default(),
            awake: self.awake.clone(),
        });
        *task = Some(tokio::spawn(async move {
            // Dropped with this task, so stopping also ends the open connections.
            let mut connections = JoinSet::new();
            loop {
                let accepted = tokio::select! {
                    accepted = listener.accept() => accepted,
                    Some(_) = connections.join_next() => continue,
                };
                let Ok((stream, _)) = accepted else {
                    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                    continue;
                };
                let server = Arc::clone(&server);
                connections.spawn(async move {
                    let service = service_fn(move |request| Arc::clone(&server).handle(request));
                    let _ = hyper::server::conn::http1::Builder::new()
                        .serve_connection(TokioIo::new(stream), service)
                        .await;
                });
            }
        }));
        Ok(())
    }

    pub async fn is_running(&self) -> bool {
        self.task.lock().await.as_ref().is_some_and(|t| !t.is_finished())
    }

    pub async fn stop(&self) {
        if let Some(task) = self.task.lock().await.take() {
            task.abort();
            let _ = task.await;
        }
    }
}

/* ---------------- requests ---------------- */

struct Server {
    port: u16,
    resolver: Resolver,
    traffic: Arc<Traffic>,
    client: Client<HttpConnector, Full<Bytes>>,
    /// The models the app has run on. An agent still asking for an earlier one was set up with
    /// it and gets the current one.
    served: Mutex<Vec<String>>,
    awake: Option<Arc<KeepAwake>>,
}

type Reply = Response<ReplyBody>;

fn respond(status: StatusCode, value: &Value) -> Reply {
    let mut response = Response::new(ReplyBody::Full(Full::new(Bytes::from(value.to_string()))));
    *response.status_mut() = status;
    response
        .headers_mut()
        .insert(header::CONTENT_TYPE, header::HeaderValue::from_static("application/json"));
    response
}

fn failure(status: StatusCode, message: &str) -> Reply {
    respond(status, &json!({ "error": { "type": "local_gateway", "message": message } }))
}

/// The engine must be on this Mac.
pub(crate) fn on_this_mac(base_url: &str) -> bool {
    base_url
        .parse::<http::Uri>()
        .ok()
        .filter(|uri| uri.scheme_str() == Some("http"))
        .and_then(|uri| uri.host().map(str::to_string))
        .is_some_and(|host| {
            host == "localhost"
                || host
                    .trim_matches(['[', ']'])
                    .parse::<std::net::IpAddr>()
                    .is_ok_and(|ip| ip.is_loopback())
        })
}

fn agent_name(user_agent: &str) -> &'static str {
    let ua = user_agent.to_ascii_lowercase();
    [
        ("claude-cli", "Claude Code"),
        ("claude-code", "Claude Code"),
        ("codex", "Codex"),
        ("opencode", "OpenCode"),
        ("zed", "Zed"),
        ("aider", "Aider"),
        ("litellm", "Aider"),
        ("cline", "Cline"),
        ("continue", "Continue"),
        ("oh-my-pi", "omp"),
        ("omp/", "omp"),
        ("pi-coding-agent", "pi"),
        ("pi/", "pi"),
        ("cursor", "Cursor"),
        ("windsurf", "Windsurf"),
    ]
    .iter()
    .find(|(mark, _)| ua.contains(mark))
    .map_or("Local app", |(_, name)| name)
}

impl Server {
    async fn handle(self: Arc<Self>, request: Request<Incoming>) -> Result<Reply, Infallible> {
        let host = request.headers().get(header::HOST).and_then(|h| h.to_str().ok());
        let ours = host.is_some_and(|h| {
            h == format!("127.0.0.1:{}", self.port)
                || h.eq_ignore_ascii_case(&format!("localhost:{}", self.port))
        });
        // Browsers leave `Origin` out of some requests, never `Sec-Fetch-Site`.
        let from_a_page = request.headers().contains_key(header::ORIGIN)
            || request.headers().get("sec-fetch-site").is_some_and(|site| {
                !["none", "same-origin"].iter().any(|own| site.as_bytes().eq_ignore_ascii_case(own.as_bytes()))
            });
        if !ours || from_a_page {
            return Ok(failure(StatusCode::FORBIDDEN, "only apps on this Mac may connect"));
        }
        let path = request.uri().path().to_string();
        let reply = match (request.method(), path.as_str()) {
            (&Method::GET, "/health") => respond(StatusCode::OK, &json!({ "status": "ok" })),
            (&Method::GET, "/v1/models") => self.models().await,
            (&Method::POST, "/mcp") => self.mcp(request).await,
            (_, "/mcp") => failure(StatusCode::METHOD_NOT_ALLOWED, "POST only"),
            (
                &Method::POST,
                "/v1/chat/completions" | "/v1/completions" | "/v1/messages" | "/v1/messages/count_tokens"
                | "/v1/responses" | "/v1/embeddings",
            ) => self.forward(request).await,
            _ => failure(StatusCode::NOT_FOUND, "not served here"),
        };
        Ok(reply)
    }

    async fn upstream(&self) -> Result<Upstream, (StatusCode, String)> {
        let upstream = (self.resolver)()
            .await
            .map_err(|message| (StatusCode::SERVICE_UNAVAILABLE, message))?;
        if !on_this_mac(&upstream.base_url) {
            return Err((
                StatusCode::BAD_GATEWAY,
                "the selected engine is not on this Mac, so agents are not sent to it".into(),
            ));
        }
        Ok(upstream)
    }

    async fn models(&self) -> Reply {
        let upstream = match self.upstream().await {
            Ok(upstream) => upstream,
            Err((status, message)) => return failure(status, &message),
        };
        let mut ids = vec![upstream.model.clone()];
        ids.extend(upstream.known.into_iter().filter(|m| *m != upstream.model));
        let data: Vec<Value> = ids
            .into_iter()
            .map(|id| json!({ "id": id, "object": "model", "owned_by": brand::SLUG }))
            .collect();
        respond(StatusCode::OK, &json!({ "object": "list", "data": data }))
    }

    async fn send(
        &self,
        upstream: &Upstream,
        path_and_query: &str,
        headers: &http::HeaderMap,
        body: Vec<u8>,
    ) -> Result<Response<Incoming>, String> {
        let mut request = Request::post(format!("{}{path_and_query}", upstream.base_url.trim_end_matches('/')))
            .header(header::CONTENT_TYPE, "application/json");
        for name in ["accept", "anthropic-version", "anthropic-beta"] {
            if let Some(value) = headers.get(name) {
                request = request.header(name, value);
            }
        }
        if !upstream.api_key.is_empty() {
            request = request
                .header(header::AUTHORIZATION, format!("Bearer {}", upstream.api_key))
                .header("x-api-key", &upstream.api_key);
        }
        let request = request.body(Full::new(Bytes::from(body))).map_err(|e| e.to_string())?;
        self.client
            .request(request)
            .await
            .map_err(|e| format!("the local engine did not answer: {e}"))
    }

    /// Whether `asked` is a model the agent picked itself, rather than one it was set up with
    /// before the app moved on.
    fn may_choose(&self, asked: &str, upstream: &Upstream) -> bool {
        let mut served = self.served.lock().unwrap_or_else(PoisonError::into_inner);
        if !served.contains(&upstream.model) {
            served.push(upstream.model.clone());
        }
        asked == upstream.model
            || (upstream.known.iter().any(|m| m == asked) && !served.iter().any(|m| m == asked))
    }

    async fn forward(&self, request: Request<Incoming>) -> Reply {
        let started = Instant::now();
        let in_flight = InFlight::new(&self.traffic, self.awake.as_ref());
        let (parts, body) = request.into_parts();
        let path = parts.uri.path().to_string();
        let agent = agent_name(
            parts.headers.get(header::USER_AGENT).and_then(|h| h.to_str().ok()).unwrap_or_default(),
        );
        let Ok(body) = Limited::new(body, MAX_REQUEST_BYTES).collect().await else {
            return failure(StatusCode::PAYLOAD_TOO_LARGE, "that request is too large");
        };
        let Ok(mut body) = serde_json::from_slice::<Value>(&body.to_bytes()) else {
            return failure(StatusCode::BAD_REQUEST, "the request is not JSON");
        };
        let upstream = match self.upstream().await {
            Ok(upstream) => upstream,
            Err((status, message)) => return failure(status, &message),
        };
        // Agents ask for their own cloud model names, for side tasks especially.
        let asked = body.get("model").and_then(Value::as_str).unwrap_or_default();
        if !self.may_choose(asked, &upstream) {
            body["model"] = json!(upstream.model);
        }
        if let Some(text) = &upstream.custom_instructions {
            add_instructions(&path, &mut body, text);
        }
        let path_and_query = parts.uri.path_and_query().map_or(path.as_str(), |p| p.as_str()).to_string();
        let mut meter = Meter::new(Arc::clone(&self.traffic), agent, path, started);
        meter.in_flight = Some(in_flight);
        let response = match self
            .send(&upstream, &path_and_query, &parts.headers, body.to_string().into_bytes())
            .await
        {
            Ok(response) => response,
            Err(message) => return failure(StatusCode::BAD_GATEWAY, &message),
        };
        let (mut parts, body) = response.into_parts();
        meter.ok = parts.status.is_success();
        meter.stream = parts
            .headers
            .get(header::CONTENT_TYPE)
            .and_then(|h| h.to_str().ok())
            .and_then(|t| t.split(';').next())
            .is_some_and(|t| t.trim().eq_ignore_ascii_case("text/event-stream"));
        parts.headers.remove(header::CONNECTION);
        parts.headers.remove(header::TRANSFER_ENCODING);
        Response::from_parts(parts, ReplyBody::Counted { inner: body, meter: Box::new(meter) })
    }

    /* ---------------- MCP, for Cursor and Windsurf ---------------- */

    async fn mcp(&self, request: Request<Incoming>) -> Reply {
        let started = Instant::now();
        let agent = agent_name(
            request.headers().get(header::USER_AGENT).and_then(|h| h.to_str().ok()).unwrap_or_default(),
        );
        let Ok(body) = Limited::new(request.into_body(), MAX_REQUEST_BYTES).collect().await else {
            return failure(StatusCode::PAYLOAD_TOO_LARGE, "that request is too large");
        };
        let Ok(message) = serde_json::from_slice::<Value>(&body.to_bytes()) else {
            return failure(StatusCode::BAD_REQUEST, "the request is not JSON");
        };
        // Notifications and replies take no answer.
        let (Some(id), Some(method)) = (message.get("id"), message["method"].as_str()) else {
            let mut response = Response::new(ReplyBody::Full(Full::default()));
            *response.status_mut() = StatusCode::ACCEPTED;
            return response;
        };
        let result = match method {
            "initialize" => Ok(json!({
                "protocolVersion": message["params"]["protocolVersion"].as_str().unwrap_or("2025-06-18"),
                "capabilities": { "tools": {} },
                "serverInfo": { "name": brand::SLUG, "version": env!("CARGO_PKG_VERSION") },
            })),
            "ping" => Ok(json!({})),
            "tools/list" => Ok(json!({ "tools": [{
                "name": "ask_local_model",
                "description": "Ask the model running on this Mac. Nothing leaves the machine.",
                "inputSchema": {
                    "type": "object",
                    "properties": { "prompt": { "type": "string" } },
                    "required": ["prompt"],
                },
            }] })),
            "tools/call" if message["params"]["name"] == "ask_local_model" => {
                let prompt = message["params"]["arguments"]["prompt"].as_str().unwrap_or_default();
                let answer = self.ask(prompt).await;
                let mut words = WordCounter::default();
                if let Ok(text) = &answer {
                    words.push(text);
                }
                self.traffic.record(LoggedRequest {
                    id: self.traffic.next_id(),
                    at: now_millis(),
                    agent,
                    path: "/mcp".into(),
                    words: words.count,
                    ms: started.elapsed().as_millis() as u64,
                    ok: answer.is_ok(),
                    tok_s: None,
                    live: false,
                });
                let failed = answer.is_err();
                Ok(json!({
                    "content": [{ "type": "text", "text": answer.unwrap_or_else(|e| e) }],
                    "isError": failed,
                }))
            }
            _ => Err(json!({ "code": -32601, "message": "method not found" })),
        };
        let body = match result {
            Ok(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }),
            Err(error) => json!({ "jsonrpc": "2.0", "id": id, "error": error }),
        };
        respond(StatusCode::OK, &body)
    }

    async fn ask(&self, prompt: &str) -> Result<String, String> {
        let _in_flight = InFlight::new(&self.traffic, self.awake.as_ref());
        let upstream = self.upstream().await.map_err(|(_, message)| message)?;
        let body = json!({ "model": upstream.model, "stream": false,
            "messages": [{ "role": "user", "content": prompt }] });
        let response = self
            .send(&upstream, "/v1/chat/completions", &http::HeaderMap::new(), body.to_string().into_bytes())
            .await?;
        let ok = response.status().is_success();
        let bytes = Limited::new(response.into_body(), MAX_COUNTED_BYTES)
            .collect()
            .await
            .map_err(|e| e.to_string())?
            .to_bytes();
        let reply: Value = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
        match reply["choices"][0]["message"]["content"].as_str() {
            Some(text) if ok => Ok(text.to_string()),
            _ => Err("the local model did not answer".into()),
        }
    }
}

/* ---------------- counting ---------------- */

fn now_millis() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

/// Words across a stream of fragments: a word split between two deltas counts once.
#[derive(Default)]
struct WordCounter {
    count: u64,
    inside: bool,
}

impl WordCounter {
    fn push(&mut self, text: &str) {
        for c in text.chars() {
            if c.is_whitespace() {
                self.inside = false;
            } else if !self.inside {
                self.inside = true;
                self.count += 1;
            }
        }
    }
}

/// Counts the model's words in one streamed event or one whole reply, in the chat-completions,
/// completions, Anthropic messages and Responses shapes. What it writes into a tool call
/// counts too: for a coding agent that is most of the work. Answers whether there was any text.
fn written_text(value: &Value, words: &mut WordCounter) -> bool {
    let mut any = false;
    let mut push = |v: &Value| {
        if let Some(text) = v.as_str().filter(|t| !t.is_empty()) {
            any = true;
            words.push(text);
        }
    };
    for choice in value["choices"].as_array().into_iter().flatten() {
        for field in ["content", "reasoning_content"] {
            push(&choice["delta"][field]);
            push(&choice["message"][field]);
        }
        for side in ["delta", "message"] {
            for call in choice[side]["tool_calls"].as_array().into_iter().flatten() {
                push(&call["function"]["arguments"]);
            }
        }
        push(&choice["text"]);
    }
    let kind = value["type"].as_str().unwrap_or_default();
    if kind == "content_block_delta" {
        push(&value["delta"]["text"]);
        push(&value["delta"]["thinking"]);
        push(&value["delta"]["partial_json"]);
    } else if (kind.starts_with("response.") && kind.ends_with("_text.delta"))
        || kind == "response.function_call_arguments.delta"
    {
        push(&value["delta"]);
    }
    for block in value["content"].as_array().into_iter().flatten() {
        push(&block["text"]);
        if block["input"].is_object() {
            push(&Value::String(block["input"].to_string()));
        }
    }
    for item in value["output"].as_array().into_iter().flatten() {
        push(&item["arguments"]);
        for block in item["content"].as_array().into_iter().flatten() {
            push(&block["text"]);
        }
    }
    any
}

/// How fast the model wrote: the engine's own figure when it gives one, else tokens over the
/// time between the first and the last piece of the stream.
#[derive(Default)]
struct Speed {
    first: Option<Instant>,
    last: Option<Instant>,
    pieces: u64,
    tokens: Option<u64>,
    reported: Option<f64>,
}

impl Speed {
    fn piece(&mut self) {
        let now = Instant::now();
        self.first.get_or_insert(now);
        self.last = Some(now);
        self.pieces += 1;
    }

    fn usage(&mut self, event: &Value) {
        for usage in [&event["usage"], &event["response"]["usage"]] {
            let tokens = usage["completion_tokens"].as_u64().or_else(|| usage["output_tokens"].as_u64());
            self.tokens = tokens.max(self.tokens);
            self.reported = usage["generation_tokens_per_second"].as_f64().or(self.reported);
        }
    }

    fn tok_s(&self) -> Option<f64> {
        if self.reported.is_some() {
            return self.reported;
        }
        let seconds = self.last?.duration_since(self.first?).as_secs_f64();
        // An engine sends a token to a piece; the first piece starts the clock.
        let written = self.tokens.unwrap_or(self.pieces).saturating_sub(1);
        (written > 0 && seconds > 0.05).then_some(written as f64 / seconds)
    }
}

/// A stream's entry in the log is brought up to date this often.
const LIVE_EVERY: std::time::Duration = std::time::Duration::from_millis(250);

/// Reads a reply as it passes and logs it when it ends or the agent hangs up.
struct Meter {
    id: u64,
    shown: Option<Instant>,
    speed: Speed,
    traffic: Arc<Traffic>,
    agent: &'static str,
    path: String,
    started: Instant,
    ok: bool,
    stream: bool,
    buffer: Vec<u8>,
    words: WordCounter,
    in_flight: Option<InFlight>,
}

impl Meter {
    fn new(traffic: Arc<Traffic>, agent: &'static str, path: String, started: Instant) -> Self {
        Self {
            id: traffic.next_id(),
            shown: None,
            speed: Speed::default(),
            traffic,
            agent,
            path,
            started,
            ok: false,
            stream: false,
            buffer: Vec::new(),
            words: WordCounter::default(),
            in_flight: None,
        }
    }

    fn see(&mut self, bytes: &[u8]) {
        if self.buffer.len() + bytes.len() > MAX_COUNTED_BYTES {
            return;
        }
        self.buffer.extend_from_slice(bytes);
        if !self.stream {
            return;
        }
        while let Some(end) = self.buffer.iter().position(|b| *b == b'\n') {
            let line: Vec<u8> = self.buffer.drain(..=end).collect();
            let data = line.strip_prefix(b"data:").map(<[u8]>::trim_ascii);
            if let Some(Ok(event)) = data.map(serde_json::from_slice::<Value>) {
                if written_text(&event, &mut self.words) {
                    self.speed.piece();
                }
                self.speed.usage(&event);
            }
        }
        if self.speed.pieces > 0 && self.shown.is_none_or(|at| at.elapsed() >= LIVE_EVERY) {
            self.shown = Some(Instant::now());
            self.traffic.record(self.entry(true));
        }
    }

    fn entry(&self, live: bool) -> LoggedRequest {
        LoggedRequest {
            id: self.id,
            at: now_millis(),
            agent: self.agent,
            path: self.path.clone(),
            words: self.words.count,
            ms: self.started.elapsed().as_millis() as u64,
            ok: self.ok,
            tok_s: self.speed.tok_s(),
            live,
        }
    }
}

impl Drop for Meter {
    fn drop(&mut self) {
        if !self.stream {
            if let Ok(reply) = serde_json::from_slice::<Value>(&self.buffer) {
                written_text(&reply, &mut self.words);
                self.speed.reported = reply["usage"]["generation_tokens_per_second"].as_f64();
            }
        }
        // Counting tokens writes nothing and would only clutter the log.
        if self.path.ends_with("/count_tokens") {
            return;
        }
        self.traffic.record(self.entry(false));
    }
}

enum ReplyBody {
    Full(Full<Bytes>),
    Counted { inner: Incoming, meter: Box<Meter> },
}

impl Body for ReplyBody {
    type Data = Bytes;
    type Error = hyper::Error;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, hyper::Error>>> {
        match self.get_mut() {
            Self::Full(body) => Pin::new(body).poll_frame(cx).map_err(|never| match never {}),
            Self::Counted { inner, meter } => {
                let polled = Pin::new(inner).poll_frame(cx);
                if let Poll::Ready(Some(Ok(frame))) = &polled {
                    if let Some(data) = frame.data_ref() {
                        meter.see(data);
                    }
                }
                polled
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An engine that records the model it was asked for and answers in one shape.
    async fn engine(content_type: &'static str, reply: &'static str) -> (String, Arc<Mutex<Vec<Value>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let seen: Arc<Mutex<Vec<Value>>> = Arc::default();
        let log = Arc::clone(&seen);
        tokio::spawn(async move {
            loop {
                let (stream, _) = listener.accept().await.unwrap();
                let log = Arc::clone(&log);
                tokio::spawn(async move {
                    let service = service_fn(move |request: Request<Incoming>| {
                        let log = Arc::clone(&log);
                        async move {
                            let auth = request.headers().get(header::AUTHORIZATION).cloned();
                            let body = request.into_body().collect().await.unwrap().to_bytes();
                            let mut body: Value = serde_json::from_slice(&body).unwrap();
                            body["auth"] = json!(auth.and_then(|a| a.to_str().ok().map(str::to_string)));
                            log.lock().unwrap().push(body);
                            let mut response = Response::new(Full::new(Bytes::from_static(reply.as_bytes())));
                            response
                                .headers_mut()
                                .insert(header::CONTENT_TYPE, header::HeaderValue::from_static(content_type));
                            Ok::<_, Infallible>(response)
                        }
                    });
                    let _ = hyper::server::conn::http1::Builder::new()
                        .serve_connection(TokioIo::new(stream), service)
                        .await;
                });
            }
        });
        (url, seen)
    }

    async fn gateway(base_url: String) -> Gateway {
        gateway_on(base_url, Arc::new(Mutex::new("picked".into()))).await
    }

    /// A gateway whose app is on whatever model `active` holds.
    async fn gateway_on(base_url: String, active: Arc<Mutex<String>>) -> Gateway {
        let gateway = Gateway::new(0);
        gateway
            .start(Arc::new(move || {
                let upstream = Upstream {
                    base_url: base_url.clone(),
                    api_key: "engine-key".into(),
                    model: active.lock().unwrap().clone(),
                    known: vec!["picked".into(), "also-here".into(), "next".into()],
                    custom_instructions: None,
                };
                Box::pin(async move { Ok(upstream) })
            }))
            .await
            .unwrap();
        gateway
    }

    async fn call(gateway: &Gateway, path: &str, body: Value, origin: Option<&str>) -> (StatusCode, String) {
        call_with(gateway, path, body, origin.map(|o| ("origin", o))).await
    }

    async fn call_with(
        gateway: &Gateway,
        path: &str,
        body: Value,
        extra: Option<(&'static str, &str)>,
    ) -> (StatusCode, String) {
        let client: Client<HttpConnector, Full<Bytes>> = Client::builder(TokioExecutor::new()).build_http();
        let mut request = Request::post(format!("{}{path}", gateway.base_url()))
            .header(header::USER_AGENT, "claude-cli/2.0")
            .header(header::AUTHORIZATION, "Bearer local");
        if let Some((name, value)) = extra {
            request = request.header(name, value);
        }
        let response = client
            .request(request.body(Full::new(Bytes::from(body.to_string()))).unwrap())
            .await
            .unwrap();
        let status = response.status();
        let body = response.into_body().collect().await.unwrap().to_bytes();
        (status, String::from_utf8(body.to_vec()).unwrap())
    }

    const SSE: &str = "event: content_block_delta\n\
data: {\"type\":\"content_block_delta\",\"delta\":{\"text\":\"Hello wor\"}}\n\n\
data: {\"type\":\"content_block_delta\",\"delta\":{\"text\":\"ld, friend\"}}\n\n\
data: {\"choices\":[{\"delta\":{\"content\":\" again\"}}]}\n\ndata: [DONE]\n\n";

    #[tokio::test]
    async fn streams_are_passed_through_with_our_model_and_key_and_counted() {
        let (url, seen) = engine("text/event-stream", SSE).await;
        let gateway = gateway(url).await;
        let (status, body) = call(&gateway, "/v1/messages", json!({ "model": "claude-haiku" }), None).await;
        assert_eq!((status, body.as_str()), (StatusCode::OK, SSE));
        call(&gateway, "/v1/messages", json!({ "model": "also-here" }), None).await;

        let seen = seen.lock().unwrap();
        assert_eq!(seen[0]["model"], "picked");
        assert_eq!(seen[0]["auth"], "Bearer engine-key");
        assert_eq!(seen[1]["model"], "also-here");
        let traffic = gateway.traffic();
        // "Hello world, friend again", twice.
        assert_eq!(traffic.local_words_written, 8);
        assert_eq!(traffic.external_words_sent, 0);
        assert_eq!(traffic.requests[0].agent, "Claude Code");
    }

    #[test]
    fn custom_instructions_join_the_end_of_an_agents_system_prompt() {
        let with = |path: &str, mut body: Value| {
            add_instructions(path, &mut body, "Be brief.");
            body
        };
        let block = tutor::custom_instructions_block("Be brief.");
        let (joined, user) = (format!("Own\n\n{block}"), json!({ "role": "user", "content": "hi" }));
        assert_eq!(with("/v1/messages", json!({ "system": "Own" }))["system"], joined);
        assert_eq!(with("/v1/messages", json!({}))["system"], block);
        let parts = with("/v1/messages", json!({ "system": [{ "type": "text", "text": "Own" }] }));
        assert_eq!(parts["system"][1], json!({ "type": "text", "text": block }));
        assert_eq!(with("/v1/responses", json!({ "instructions": null }))["instructions"], block);

        let own = json!({ "messages": [{ "role": "system", "content": "Own" }, user] });
        assert_eq!(with("/v1/chat/completions", own)["messages"][0]["content"], joined);
        let none = with("/v1/chat/completions", json!({ "messages": [user] }));
        assert_eq!(none["messages"], json!([{ "role": "system", "content": block }, user]));
        assert_eq!(with("/v1/embeddings", json!({ "input": "x" })), json!({ "input": "x" }));
    }

    #[tokio::test]
    async fn an_agent_set_up_before_a_switch_follows_the_app_to_the_new_model() {
        let (url, seen) = engine("application/json", "{}").await;
        let active = Arc::new(Mutex::new("picked".to_string()));
        let gateway = gateway_on(url, Arc::clone(&active)).await;
        call(&gateway, "/v1/messages", json!({ "model": "picked" }), None).await;
        *active.lock().unwrap() = "next".into();
        for asked in ["picked", "also-here", "claude-haiku"] {
            call(&gateway, "/v1/messages", json!({ "model": asked }), None).await;
        }
        let asked: Vec<Value> = seen.lock().unwrap().iter().map(|r| r["model"].clone()).collect();
        assert_eq!(asked, ["picked", "next", "also-here", "next"]);
    }

    #[tokio::test]
    async fn words_written_into_tool_calls_count_and_the_engines_speed_is_shown() {
        const TOOLS: &str = "data: {\"type\":\"content_block_delta\",\"delta\":{\"partial_json\":\"{\\\"cmd\\\": \"}}\n\n\
data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"function\":{\"arguments\":\" two\"}}]}}]}\n\n\
data: {\"type\":\"response.function_call_arguments.delta\",\"delta\":\" three\"}\n\n\
data: {\"choices\":[],\"usage\":{\"completion_tokens\":9,\"generation_tokens_per_second\":61.5}}\n\n";
        let (url, _) = engine("Text/Event-Stream; charset=utf-8", TOOLS).await;
        let gateway = gateway(url).await;
        call(&gateway, "/v1/chat/completions", json!({}), None).await;
        let traffic = gateway.traffic();
        assert_eq!((traffic.requests.len(), traffic.local_words_written), (1, 3));
        assert_eq!((traffic.requests[0].tok_s, traffic.requests[0].live), (Some(61.5), false));
    }

    #[tokio::test]
    async fn web_pages_and_engines_elsewhere_are_refused() {
        let (url, seen) = engine("application/json", "{}").await;
        let local = gateway(url).await;
        let (status, _) = call(&local, "/v1/chat/completions", json!({}), Some("https://evil.example")).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        for (site, expected) in [("cross-site", StatusCode::FORBIDDEN), ("Same-Origin", StatusCode::OK)] {
            let (status, _) = call_with(&local, "/v1/embeddings", json!({}), Some(("sec-fetch-site", site))).await;
            assert_eq!(status, expected, "{site}");
        }
        assert_eq!(seen.lock().unwrap().len(), 1);

        for elsewhere in ["https://api.example.com", "http://198.51.100.20:8000", "http://127.0.0.1.evil.example"] {
            let remote = gateway(elsewhere.into()).await;
            let (status, _) = call(&remote, "/v1/chat/completions", json!({}), None).await;
            assert_eq!(status, StatusCode::BAD_GATEWAY, "{elsewhere}");
        }
    }

    #[tokio::test]
    async fn mcp_offers_the_local_model_as_a_tool() {
        let (url, _) = engine("application/json", r#"{"choices":[{"message":{"content":"two words"}}]}"#).await;
        let gateway = gateway(url).await;
        let (_, list) = call(&gateway, "/mcp", json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }), None).await;
        assert!(list.contains("ask_local_model"), "{list}");
        let ask = json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/call",
            "params": { "name": "ask_local_model", "arguments": { "prompt": "hi" } } });
        let (_, answer) = call(&gateway, "/mcp", ask, None).await;
        assert!(answer.contains("two words"), "{answer}");
        assert_eq!(gateway.traffic().local_words_written, 2);
        let note = json!({ "jsonrpc": "2.0", "method": "notifications/initialized" });
        assert_eq!(call(&gateway, "/mcp", note, None).await, (StatusCode::ACCEPTED, String::new()));
        gateway.stop().await;
    }
}
