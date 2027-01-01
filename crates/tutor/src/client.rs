use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use http::{header, Method, Request, StatusCode};
use http_body_util::{BodyExt, Full};
use hyper::body::Bytes;
use local_engine::http::OutboundClient;
use protocol::constants::local_engine_defaults;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use tokio::sync::Notify;

use crate::error::TutorError;

/// Cooperative cancellation token that immediately interrupts in-flight HTTP requests
/// and SSE streams.
#[derive(Debug, Clone, Default)]
pub struct CancelToken {
    flag: Arc<AtomicBool>,
    notify: Arc<Notify>,
}

impl CancelToken {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cancel(&self) {
        self.flag.store(true, Ordering::SeqCst);
        self.notify.notify_waiters();
    }

    pub fn is_cancelled(&self) -> bool {
        self.flag.load(Ordering::SeqCst)
    }

    /// Whether both handles share one underlying token (identity, not state).
    pub fn same_as(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.flag, &other.flag)
    }

    pub async fn cancelled(&self) {
        loop {
            if self.is_cancelled() {
                return;
            }
            let notified = self.notify.notified();
            if self.is_cancelled() {
                return;
            }
            notified.await;
        }
    }
}

/// How long a stream may stay quiet before the turn fails with [`TutorError::Timeout`].
///
/// The local engine sends a keepalive frame every 10 s by default, through model load, prefill and a
/// buffered tool call, so silence means a wedged server. Keepalives alone are not progress:
/// `stall` bounds an engine that hangs behind a live HTTP layer.
#[derive(Debug, Clone, Copy)]
pub struct StreamTimeouts {
    /// Longest silence before the model's first output: response headers, then each frame.
    pub first_byte: Duration,
    /// Longest silence between frames once output has started.
    pub idle: Duration,
    /// Longest time without model output, keepalives or not.
    pub stall: Duration,
}

impl Default for StreamTimeouts {
    fn default() -> Self {
        Self {
            // Past one keepalive.
            first_byte: Duration::from_secs(15),
            idle: Duration::from_secs(30),
            stall: Duration::from_secs(90),
        }
    }
}

impl StreamTimeouts {
    /// For work nobody waits at the screen for. A tool call is buffered behind keepalives while
    /// it is written, so a long lesson needs minutes without a frame of output.
    pub fn unattended() -> Self {
        Self { stall: Duration::from_secs(600), ..Self::default() }
    }

    /// For a server that sends no keepalives: loading a model and reading a long prompt are
    /// silent there.
    fn without_keepalives(self) -> Self {
        let quiet = Duration::from_secs(90);
        Self { first_byte: quiet, idle: quiet, stall: self.stall }
    }
}

/// Minimum `max_tokens` floor enforced for agentic turns with tool definitions so local models
/// (e.g. Qwen / Gemma) never truncate mid-`<tool_call>` XML/JSON.
pub const AGENT_MIN_MAX_TOKENS: u32 = 1536;

/// The scheduling header Didactum Engine and oMLX, a third-party server, both read. The name is
/// theirs: a server that does not know it answers every request at the same priority.
pub const PRIORITY_HEADER: &str = "x-omlx-priority";

#[derive(Debug, Clone)]
pub struct InklingClientConfig {
    pub base_url: String,
    pub api_key: String,
    pub model: String,
    pub max_tokens: u32,
    pub temperature: f32,
    pub affinity_key: Option<String>,
    /// Deep Reasoning. Off by default: a learner waiting on an answer gets the first
    /// token sooner when the model skips its thinking pass.
    pub thinking_enabled: bool,
    /// Engine scheduling priority (`"interactive"` for foreground chat, `"background"` for Sight).
    pub priority: String,
    /// Send engine-only extensions ([`PRIORITY_HEADER`], `x-affinity-key`, `chat_template_kwargs`).
    /// Off for Ollama, LM Studio, llama.cpp, MLX-LM and other OpenAI servers, which may reject them.
    pub local_engine_extensions: bool,
    pub timeouts: StreamTimeouts,
}

impl InklingClientConfig {
    pub fn new(
        base_url: impl Into<String>,
        api_key: impl Into<String>,
        model: impl Into<String>,
    ) -> Self {
        Self {
            base_url: base_url.into(),
            api_key: api_key.into(),
            model: model.into(),
            max_tokens: local_engine_defaults::DEFAULT_MAX_TOKENS.max(AGENT_MIN_MAX_TOKENS),
            temperature: local_engine_defaults::DEFAULT_TEMPERATURE,
            affinity_key: None,
            thinking_enabled: false,
            priority: "interactive".to_string(),
            local_engine_extensions: true,
            timeouts: StreamTimeouts::default(),
        }
    }

    pub fn with_thinking(mut self, enabled: bool) -> Self {
        self.thinking_enabled = enabled;
        self
    }

    /// Target a plain OpenAI-compatible server: no engine-only headers or body fields.
    pub fn generic_openai(mut self) -> Self {
        self.local_engine_extensions = false;
        self.timeouts = self.timeouts.without_keepalives();
        self
    }

    /// Nobody waits at the screen for this: see [`StreamTimeouts::unattended`].
    pub fn unattended(mut self) -> Self {
        self.timeouts.stall = StreamTimeouts::unattended().stall;
        self
    }

    pub fn with_priority(mut self, priority: impl Into<String>) -> Self {
        let trimmed = priority.into();
        if !trimmed.trim().is_empty() {
            self.priority = trimmed.trim().to_string();
        }
        self
    }

    pub fn with_affinity_key(mut self, key: impl Into<String>) -> Self {
        let trimmed = key.into();
        if !trimmed.trim().is_empty() {
            self.affinity_key = Some(trimmed);
        }
        self
    }

    pub fn completions_url(&self) -> String {
        let base = self.base_url.trim_end_matches('/');
        if base.ends_with("/v1") {
            format!("{base}/chat/completions")
        } else {
            format!("{base}/v1/chat/completions")
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub enum MessageContent {
    Text(String),
    Parts(Vec<ContentPart>),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ContentPart {
    Text { text: String },
    ImageUrl { image_url: ImageUrlPart },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImageUrlPart {
    pub url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FunctionCall {
    pub name: String,
    pub arguments: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AssistantToolCall {
    pub id: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub function: FunctionCall,
}

impl AssistantToolCall {
    pub fn function_call(
        id: impl Into<String>,
        name: impl Into<String>,
        arguments: impl Into<String>,
    ) -> Self {
        Self {
            id: id.into(),
            kind: "function".to_string(),
            function: FunctionCall {
                name: name.into(),
                arguments: arguments.into(),
            },
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatCompletionMessage {
    pub role: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content: Option<MessageContent>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<Vec<AssistantToolCall>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

impl ChatCompletionMessage {
    pub fn system(text: impl Into<String>) -> Self {
        Self {
            role: "system".to_string(),
            content: Some(MessageContent::Text(text.into())),
            tool_calls: None,
            tool_call_id: None,
            name: None,
        }
    }

    pub fn user_text(text: impl Into<String>) -> Self {
        Self {
            role: "user".to_string(),
            content: Some(MessageContent::Text(text.into())),
            tool_calls: None,
            tool_call_id: None,
            name: None,
        }
    }

    pub fn user_multimodal(text: impl Into<String>, image_data_uris: &[String]) -> Self {
        if image_data_uris.is_empty() {
            return Self::user_text(text);
        }
        let mut parts = Vec::with_capacity(image_data_uris.len() + 1);
        parts.push(ContentPart::Text { text: text.into() });
        for uri in image_data_uris {
            parts.push(ContentPart::ImageUrl {
                image_url: ImageUrlPart { url: uri.clone() },
            });
        }
        Self {
            role: "user".to_string(),
            content: Some(MessageContent::Parts(parts)),
            tool_calls: None,
            tool_call_id: None,
            name: None,
        }
    }

    pub fn assistant(content: String, tool_calls: Vec<AssistantToolCall>) -> Self {
        Self {
            role: "assistant".to_string(),
            content: if content.is_empty() && !tool_calls.is_empty() {
                None
            } else {
                Some(MessageContent::Text(content))
            },
            tool_calls: if tool_calls.is_empty() {
                None
            } else {
                Some(tool_calls)
            },
            tool_call_id: None,
            name: None,
        }
    }

    pub fn tool_result(
        tool_call_id: impl Into<String>,
        name: impl Into<String>,
        compact_json: impl Into<String>,
    ) -> Self {
        Self {
            role: "tool".to_string(),
            content: Some(MessageContent::Text(compact_json.into())),
            tool_calls: None,
            tool_call_id: Some(tool_call_id.into()),
            name: Some(name.into()),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolDefinition {
    #[serde(rename = "type")]
    pub kind: String,
    pub function: ToolFunctionDef,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ToolFunctionDef {
    pub name: String,
    pub description: String,
    pub parameters: Value,
    /// Optional cognitive parameter order for top-level `"properties"` keys (e.g.
    /// `title`/`summary`/`difficulty` before `html`/`cards`/`questions`/`slides`).
    /// Preserved deterministically on serialization for both cognitive generation quality
    /// and byte-identical KV prefix caching.
    #[serde(skip)]
    pub property_order: Vec<String>,
}

/// Helper serializer that renders a JSON `Value` deterministically while ordering keys inside
/// the top-level `"properties"` object according to `property_order`.
struct OrderedSchemaValue<'a> {
    value: &'a Value,
    property_order: &'a [String],
    at_schema_root: bool,
    is_top_properties: bool,
}

impl serde::Serialize for OrderedSchemaValue<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::{SerializeMap, SerializeSeq};
        match self.value {
            Value::Object(map) => {
                let mut keys: Vec<&String> = Vec::with_capacity(map.len());
                if self.is_top_properties && !self.property_order.is_empty() {
                    for pref in self.property_order {
                        if let Some((k, _)) = map.get_key_value(pref) {
                            keys.push(k);
                        }
                    }
                    let mut rest: Vec<&String> = map
                        .keys()
                        .filter(|k| !self.property_order.iter().any(|p| p == *k))
                        .collect();
                    rest.sort_unstable();
                    keys.extend(rest);
                } else {
                    keys.extend(map.keys());
                    keys.sort_unstable();
                }
                let mut ser_map = serializer.serialize_map(Some(keys.len()))?;
                for k in keys {
                    let child = OrderedSchemaValue {
                        value: &map[k],
                        property_order: self.property_order,
                        at_schema_root: false,
                        is_top_properties: self.at_schema_root && k == "properties",
                    };
                    ser_map.serialize_entry(k, &child)?;
                }
                ser_map.end()
            }
            Value::Array(items) => {
                let mut seq = serializer.serialize_seq(Some(items.len()))?;
                for item in items {
                    seq.serialize_element(&OrderedSchemaValue {
                        value: item,
                        property_order: self.property_order,
                        at_schema_root: false,
                        is_top_properties: false,
                    })?;
                }
                seq.end()
            }
            other => other.serialize(serializer),
        }
    }
}

impl serde::Serialize for ToolFunctionDef {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        let mut map = serializer.serialize_map(Some(3))?;
        map.serialize_entry("description", &self.description)?;
        map.serialize_entry("name", &self.name)?;
        map.serialize_entry(
            "parameters",
            &OrderedSchemaValue {
                value: &self.parameters,
                property_order: &self.property_order,
                at_schema_root: true,
                is_top_properties: false,
            },
        )?;
        map.end()
    }
}

impl ToolDefinition {
    pub fn function(
        name: impl Into<String>,
        description: impl Into<String>,
        parameters: Value,
    ) -> Self {
        Self::function_ordered(name, description, parameters, &[])
    }

    /// Defines a function tool whose `"properties"` serialize in the given cognitive `property_order`
    /// (putting planning fields like `title`/`summary`/`difficulty` before large payloads like
    /// `html`/`cards`/`questions`/`slides`) while remaining 100% deterministic for KV caching.
    pub fn function_ordered(
        name: impl Into<String>,
        description: impl Into<String>,
        parameters: Value,
        property_order: &[&str],
    ) -> Self {
        Self {
            kind: "function".to_string(),
            function: ToolFunctionDef {
                name: name.into(),
                description: description.into(),
                parameters: canonicalize_json(&parameters),
                property_order: property_order.iter().map(|s| (*s).to_string()).collect(),
            },
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StreamDelta {
    Thinking(String),
    Text(String),
    ToolCall {
        index: usize,
        name: String,
        arguments: String,
    },
}

#[derive(Debug, Clone)]
pub struct CompletionResponse {
    pub content: String,
    pub reasoning: String,
    pub tool_calls: Vec<AssistantToolCall>,
    pub finish_reason: Option<String>,
    /// Server-reported usage (the local engine sends it on a trailing chunk with `choices: []`).
    pub usage: Option<StreamUsage>,
    /// Client-side timings of this stream.
    pub timing: StreamTiming,
}

/// The `usage` object the local engine attaches to the last SSE chunk when `stream_options.include_usage`
/// is set. Every field is optional: older servers send only the token counts.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
pub struct StreamUsage {
    #[serde(default)]
    pub prompt_tokens: Option<u64>,
    #[serde(default)]
    pub completion_tokens: Option<u64>,
    #[serde(default)]
    pub prompt_tokens_details: Option<PromptTokensDetails>,
    /// Seconds the local engine spent loading the model for this request.
    #[serde(default)]
    pub model_load_duration: Option<f64>,
    /// Seconds to the first token, as the server measured it.
    #[serde(default)]
    pub time_to_first_token: Option<f64>,
    #[serde(default)]
    pub time_to_first_visible_token: Option<f64>,
    #[serde(default)]
    pub prompt_tokens_per_second: Option<f64>,
    #[serde(default)]
    pub generation_tokens_per_second: Option<f64>,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
pub struct PromptTokensDetails {
    #[serde(default)]
    pub cached_tokens: Option<u64>,
}

impl StreamUsage {
    pub fn cached_tokens(&self) -> Option<u64> {
        self.prompt_tokens_details.as_ref()?.cached_tokens
    }
}

/// Milliseconds from sending the request: first byte of any delta, first answer text, end.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StreamTiming {
    pub ttft_ms: Option<u64>,
    pub first_visible_ms: Option<u64>,
    pub total_ms: u64,
}

/// Recursively sort all JSON object keys to guarantee deterministic serialization
/// for maximum local-engine SSD KV prefix cache hits.
pub fn canonicalize_json(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut sorted: BTreeMap<&str, Value> = BTreeMap::new();
            for (k, v) in map {
                sorted.insert(k.as_str(), canonicalize_json(v));
            }
            let mut out = Map::with_capacity(sorted.len());
            for (k, v) in sorted {
                out.insert(k.to_string(), v);
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(items.iter().map(canonicalize_json).collect()),
        _ => value.clone(),
    }
}

/// Serialize a `serde_json::Value` with deterministic lexicographically sorted object keys.
pub fn to_canonical_json_string(value: &Value) -> Result<String, TutorError> {
    fn write_value(v: &Value, out: &mut String) -> Result<(), TutorError> {
        match v {
            Value::Object(map) => {
                let mut keys: Vec<&String> = map.keys().collect();
                keys.sort_unstable();
                out.push('{');
                for (idx, k) in keys.into_iter().enumerate() {
                    if idx > 0 {
                        out.push(',');
                    }
                    out.push_str(&serde_json::to_string(k)?);
                    out.push(':');
                    write_value(&map[k], out)?;
                }
                out.push('}');
            }
            Value::Array(items) => {
                out.push('[');
                for (idx, item) in items.iter().enumerate() {
                    if idx > 0 {
                        out.push(',');
                    }
                    write_value(item, out)?;
                }
                out.push(']');
            }
            _ => out.push_str(&serde_json::to_string(v)?),
        }
        Ok(())
    }

    let mut out = String::new();
    write_value(value, &mut out)?;
    Ok(out)
}

/// Canonicalizes a JSON Schema deterministically while preserving insertion order inside
/// `"properties"` objects so cognitive parameter ordering (e.g. `title`/`summary`/`difficulty`
/// before `html`/`cards`/`questions`/`slides`) survives into the model's Jinja tool prompt
/// without sacrificing byte-identical KV prefix caching.
pub fn canonicalize_schema_preserving_properties(value: &Value) -> Value {
    fn walk(v: &Value, preserve_keys: bool) -> Value {
        match v {
            Value::Object(map) => {
                if preserve_keys {
                    let mut out = Map::with_capacity(map.len());
                    for (k, val) in map {
                        out.insert(k.clone(), walk(val, false));
                    }
                    Value::Object(out)
                } else {
                    let mut keys: Vec<&String> = map.keys().collect();
                    keys.sort_unstable();
                    let mut out = Map::with_capacity(keys.len());
                    for k in keys {
                        let preserve_child = k == "properties";
                        out.insert(k.clone(), walk(&map[k], preserve_child));
                    }
                    Value::Object(out)
                }
            }
            Value::Array(items) => Value::Array(items.iter().map(|i| walk(i, false)).collect()),
            _ => v.clone(),
        }
    }
    walk(value, false)
}

/// Serialize a request body deterministically for KV prefix caching while honoring each tool's
/// cognitive `"properties"` ordering (`ToolFunctionDef::property_order`).
fn serialize_request_body_with_ordered_tools(
    payload: &Value,
    sorted_tools: &[ToolDefinition],
) -> Result<String, TutorError> {
    let mut base = to_canonical_json_string(payload)?;
    if sorted_tools.is_empty() {
        return Ok(base);
    }
    let tools_json = serde_json::to_string(sorted_tools)?;
    // Insert `"tool_choice":"auto","tools":[...]` in canonical alphabetical key position
    // (after `"temperature"` at the end of the root object since `"tool_choice"` and `"tools"`
    // sort after `"chat_template_kwargs"`, `"max_tokens"`, `"messages"`, `"model"`, `"stream"`,
    // `"stream_options"`, `"temperature"`).
    if base.ends_with('}') {
        base.pop();
        if base.len() > 1 {
            base.push(',');
        }
        base.push_str(r#""tool_choice":"auto","tools":"#);
        base.push_str(&tools_json);
        base.push('}');
    }
    Ok(base)
}

const HTTP_STATUS_PREFIX: &str = "The model server returned HTTP ";
const ERROR_BODY_READ_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_STREAM_ERROR_CHARS: usize = 500;
/// The one timeout that is not silence: keepalives arrived, output did not.
const STREAM_READ_ERROR: &str = "SSE stream read error";
const ENDED_EARLY: &str = "stream ended early";
const NO_PROGRESS: &str = "the model made no progress";

fn timed_out(what: &str, after: Duration) -> TutorError {
    TutorError::Timeout(format!("{what} for {} s", after.as_secs()))
}

/// How many times a request that failed this way, before showing anything, is worth sending
/// again. `0` for failures that would only repeat.
pub(crate) fn resend_limit(err: &TutorError) -> usize {
    match err {
        // Never reached the server, or the connection dropped under the reply.
        TutorError::Http(m) if m.starts_with("request to ") || m.starts_with(STREAM_READ_ERROR) => 4,
        TutorError::Protocol(m) if m == ENDED_EARLY => 4,
        // A wedged server has already cost the learner the full wait: try it once more.
        TutorError::Timeout(m) if !m.starts_with(NO_PROGRESS) => 1,
        _ => match http_status_of(err) {
            Some(500 | 502 | 503 | 504) => 4,
            // Out of memory: once, after making room.
            Some(507) => 1,
            _ => 0,
        },
    }
}

/// The status the local engine answered with, when `err` is a non-200 answer (not a transport failure).
pub fn http_status_of(err: &TutorError) -> Option<u16> {
    let TutorError::Http(message) = err else {
        return None;
    };
    message
        .strip_prefix(HTTP_STATUS_PREFIX)?
        .split(|c: char| !c.is_ascii_digit())
        .next()?
        .parse()
        .ok()
}

#[derive(Clone)]
pub struct InklingClient {
    config: InklingClientConfig,
    http: OutboundClient,
}

impl InklingClient {
    pub fn new(config: InklingClientConfig) -> Self {
        Self {
            config,
            http: OutboundClient::shared(),
        }
    }

    pub fn config(&self) -> &InklingClientConfig {
        &self.config
    }

    /// The same client aimed at a server that came back on a new port or key.
    pub fn with_endpoint(&self, base_url: String, api_key: String) -> Self {
        let mut client = self.clone();
        client.config.base_url = base_url;
        client.config.api_key = api_key;
        client
    }

    /// The same endpoint and connection pool with the thinking pass switched off.
    pub fn without_thinking(&self) -> Self {
        let mut client = self.clone();
        client.config.thinking_enabled = false;
        client
    }

    /// Build the canonical request body sent to `/v1/chat/completions`.
    pub fn build_request_body(
        &self,
        messages: &[ChatCompletionMessage],
        tools: &[ToolDefinition],
    ) -> Result<String, TutorError> {
        // Enforce the agent `max_tokens >= 1536` floor whenever tool definitions are present
        // so local models never truncate mid-`<tool_call>` XML/JSON.
        let effective_max_tokens = if !tools.is_empty() {
            self.config.max_tokens.max(AGENT_MIN_MAX_TOKENS)
        } else {
            self.config.max_tokens
        };
        // Keys are sorted on the way out (except schema `"properties"` which stay in fixed
        // cognitive order), so the prefix stays byte-identical turn to turn for local-engine KV cache.
        let mut payload = serde_json::json!({
            "max_tokens": effective_max_tokens,
            "messages": messages,
            "model": self.config.model,
            "stream": true,
            "stream_options": { "include_usage": true },
            "temperature": self.config.temperature,
        });

        if self.config.local_engine_extensions {
            if let Some(obj) = payload.as_object_mut() {
                obj.insert(
                    "chat_template_kwargs".to_string(),
                    serde_json::json!({ "enable_thinking": self.config.thinking_enabled }),
                );
            }
        }

        let mut sorted_tools = tools.to_vec();
        sorted_tools.sort_by(|a, b| a.function.name.cmp(&b.function.name));

        serialize_request_body_with_ordered_tools(&payload, &sorted_tools)
    }

    /// Stream an OpenAI-compatible SSE chat completion from the local engine.
    pub async fn stream_chat_completion<F>(
        &self,
        messages: &[ChatCompletionMessage],
        tools: &[ToolDefinition],
        cancel: &CancelToken,
        mut on_delta: F,
    ) -> Result<CompletionResponse, TutorError>
    where
        F: FnMut(StreamDelta),
    {
        if cancel.is_cancelled() {
            return Err(TutorError::Cancelled);
        }

        let body_json = self.build_request_body(messages, tools)?;
        let url = self.config.completions_url();
        let started = std::time::Instant::now();
        let mut builder = Request::builder()
            .method(Method::POST)
            .uri(&url)
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::ACCEPT, "text/event-stream");
        if self.config.local_engine_extensions {
            builder = builder.header(PRIORITY_HEADER, self.config.priority.as_str());
        }
        // A keyless server gets no Authorization at all: a made-up bearer is refused by one
        // that has a key, and tells the learner nothing about which key it wanted.
        let api_key = self.config.api_key.trim();
        if !api_key.is_empty() {
            builder = builder.header(header::AUTHORIZATION, format!("Bearer {api_key}"));
        }
        if let Some(affinity) = self.config.affinity_key.as_ref().filter(|_| self.config.local_engine_extensions) {
            builder = builder.header("x-affinity-key", affinity.as_str());
        }
        let req = builder
            .body(Full::new(Bytes::from(body_json)))
            .map_err(|e| TutorError::Http(format!("failed to build request: {e}")))?;

        let timeouts = self.config.timeouts;
        let mut last_output = tokio::time::Instant::now();
        let response = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(TutorError::Cancelled),
            () = tokio::time::sleep(timeouts.first_byte) => {
                return Err(timed_out("no response from the model server", timeouts.first_byte));
            }
            res = self.http.request(req) => {
                res.map_err(|e| TutorError::Http(format!("request to {url} failed: {e}")))?
            }
        };

        let status = response.status();
        let mut body = response.into_body();

        if status != StatusCode::OK {
            let mut err_buf = Vec::new();
            let deadline = tokio::time::Instant::now() + ERROR_BODY_READ_TIMEOUT;
            loop {
                let cancel_err_body = cancel.cancelled();
                let next_frame = tokio::select! {
                    biased;
                    () = cancel_err_body => return Err(TutorError::Cancelled),
                    () = tokio::time::sleep_until(deadline) => break,
                    frame = body.frame() => frame,
                };
                let Some(frame_res) = next_frame else {
                    break;
                };
                if let Ok(frame) = frame_res {
                    if let Some(chunk) = frame.data_ref() {
                        let remain = 8192usize.saturating_sub(err_buf.len());
                        if remain == 0 {
                            break;
                        }
                        let take = remain.min(chunk.len());
                        err_buf.extend_from_slice(&chunk[..take]);
                    }
                }
            }
            let detail = String::from_utf8_lossy(&err_buf);
            return Err(TutorError::Http(format!(
                "{HTTP_STATUS_PREFIX}{}: {}",
                status.as_u16(),
                detail.trim()
            )));
        }

        let mut acc = SseAccumulator::started_at(started);
        let mut line_buf = Vec::<u8>::with_capacity(4096);

        loop {
            let (quiet, what) = if acc.ttft_ms.is_none() {
                (timeouts.first_byte, "the model sent nothing")
            } else {
                (timeouts.idle, "the model stream went silent")
            };
            let quiet_at = tokio::time::Instant::now() + quiet;
            let stall_at = last_output + timeouts.stall;
            let next_frame = tokio::select! {
                biased;
                () = cancel.cancelled() => return Err(TutorError::Cancelled),
                () = tokio::time::sleep_until(quiet_at.min(stall_at)) => {
                    return Err(if stall_at < quiet_at {
                        timed_out(NO_PROGRESS, timeouts.stall)
                    } else {
                        timed_out(what, quiet)
                    });
                }
                frame = body.frame() => frame,
            };

            let Some(frame_res) = next_frame else {
                break;
            };

            let frame =
                frame_res.map_err(|e| TutorError::Http(format!("{STREAM_READ_ERROR}: {e}")))?;

            if let Some(chunk) = frame.data_ref() {
                line_buf.extend_from_slice(chunk);
                let outputs_before = acc.outputs;

                while let Some(nl_pos) = line_buf.iter().position(|&b| b == b'\n') {
                    let mut raw_line = line_buf.drain(..=nl_pos).collect::<Vec<u8>>();
                    if raw_line.last() == Some(&b'\n') {
                        raw_line.pop();
                    }
                    if raw_line.last() == Some(&b'\r') {
                        raw_line.pop();
                    }
                    let line = String::from_utf8_lossy(&raw_line);
                    if acc.feed_sse_line(&line, &mut on_delta)? {
                        acc.flush(&mut on_delta);
                        return Ok(acc.finish());
                    }
                }
                if acc.outputs != outputs_before {
                    last_output = tokio::time::Instant::now();
                }
            }
        }

        // EOF without `[DONE]`. Only a `finish_reason` proves the reply is whole.
        let mut done = false;

        if !line_buf.is_empty() {
            if line_buf.last() == Some(&b'\r') {
                line_buf.pop();
            }
            let line = String::from_utf8_lossy(&line_buf);
            done = acc.feed_sse_line(&line, &mut on_delta)?;
        }
        if !done && acc.finish_reason.is_none() {
            return Err(TutorError::Protocol(ENDED_EARLY.to_string()));
        }

        acc.flush(&mut on_delta);
        Ok(acc.finish())
    }
}

#[derive(Default)]
struct ToolCallBuilder {
    id: String,
    kind: String,
    name: String,
    arguments: String,
}

/// Splits inline `<think>...</think>` out of `delta.content` as the stream arrives, delegating
/// chunk-boundary buffering and stray close swallowing to `stage::TagRouter`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ThinkRouteKey {
    Think,
}

const THINK_ROUTES: &[stage::Route<ThinkRouteKey>] = &[stage::Route {
    key: ThinkRouteKey::Think,
    open: &["<think", "<thought", "<|thought|>"],
    close: &["</think>", "</thought>", "<|/thought|>"],
    stream: true,
    swallow_stray_close: true,
    nestable: false,
}];

struct ThinkSplitter {
    router: stage::TagRouter<ThinkRouteKey>,
}

impl Default for ThinkSplitter {
    fn default() -> Self {
        Self {
            router: stage::TagRouter::new(THINK_ROUTES),
        }
    }
}

impl ThinkSplitter {
    /// Feed one content chunk; returns `(is_thinking, text)` pieces in stream order.
    fn push(&mut self, chunk: &str) -> Vec<(bool, String)> {
        let mut pieces = Vec::new();
        self.router.push(chunk, &mut pieces);
        pieces
            .into_iter()
            .filter_map(|p| match p {
                stage::Piece::Text(t) => Some((false, t)),
                stage::Piece::Inner(ThinkRouteKey::Think, t) => Some((true, t)),
                stage::Piece::Open(..) | stage::Piece::Close(..) | stage::Piece::Unclosed(..) => None,
            })
            .collect()
    }

    /// The stream ended: flush whatever was held back without leaking raw tags.
    fn finish(&mut self) -> Vec<(bool, String)> {
        let router = std::mem::replace(&mut self.router, stage::TagRouter::new(THINK_ROUTES));
        let mut pieces = Vec::new();
        router.finish(&mut pieces);
        pieces
            .into_iter()
            .filter_map(|p| match p {
                stage::Piece::Text(t) => Some((false, t)),
                stage::Piece::Inner(ThinkRouteKey::Think, t) => Some((true, t)),
                stage::Piece::Open(..) | stage::Piece::Close(..) | stage::Piece::Unclosed(..) => None,
            })
            .collect()
    }
}

struct SseAccumulator {
    content: String,
    reasoning: String,
    tool_calls: BTreeMap<usize, ToolCallBuilder>,
    last_tool_index: usize,
    finish_reason: Option<String>,
    think: ThinkSplitter,
    usage: Option<StreamUsage>,
    started: std::time::Instant,
    ttft_ms: Option<u64>,
    first_visible_ms: Option<u64>,
    /// Deltas that carried model output (keepalive chunks do not).
    outputs: u64,
}

impl Default for SseAccumulator {
    fn default() -> Self {
        Self::started_at(std::time::Instant::now())
    }
}

impl SseAccumulator {
    fn started_at(started: std::time::Instant) -> Self {
        Self {
            content: String::new(),
            reasoning: String::new(),
            tool_calls: BTreeMap::new(),
            last_tool_index: 0,
            finish_reason: None,
            think: ThinkSplitter::default(),
            usage: None,
            started,
            ttft_ms: None,
            first_visible_ms: None,
            outputs: 0,
        }
    }

    fn elapsed_ms(&self) -> u64 {
        u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX)
    }

    /// Process a single SSE line. Returns `Ok(true)` on `[DONE]`.
    fn feed_sse_line<F>(&mut self, line: &str, on_delta: &mut F) -> Result<bool, TutorError>
    where
        F: FnMut(StreamDelta),
    {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with(':') {
            return Ok(false);
        }

        let Some(rest) = line.strip_prefix("data:") else {
            // Ignore `event:`, `id:`, `retry:` lines.
            return Ok(false);
        };
        let payload = rest.strip_prefix(' ').unwrap_or(rest).trim();
        if payload.is_empty() {
            return Ok(false);
        }
        if payload == "[DONE]" {
            return Ok(true);
        }

        let chunk: SseChunk = serde_json::from_str(payload)
            .map_err(|e| TutorError::Protocol(format!("malformed SSE JSON chunk: {e}: {payload}")))?;

        // The local engine reports a failed generation as an error chunk, then still sends `[DONE]`.
        if let Some(error) = chunk.error {
            let message = error
                .get("message")
                .unwrap_or(&error)
                .as_str()
                .map_or_else(|| error.to_string(), str::to_string);
            let message: String = message.chars().take(MAX_STREAM_ERROR_CHARS).collect();
            return Err(TutorError::Protocol(format!("model server error: {message}")));
        }

        // The local engine sends `usage` on its own trailing chunk whose `choices` is `[]`: take it before
        // the empty-choices early return below, or it is lost.
        if let Some(usage) = chunk.usage {
            self.usage = Some(usage);
        }

        let Some(choice) = chunk.choices.into_iter().next() else {
            return Ok(false);
        };

        if let Some(reason) = choice.finish_reason {
            if !reason.is_empty() {
                self.finish_reason = Some(reason);
            }
        }

        let Some(delta) = choice.delta else {
            return Ok(false);
        };

        let reasoning_piece = delta
            .reasoning_content
            .filter(|s| !s.is_empty())
            .or_else(|| delta.reasoning.filter(|s| !s.is_empty()));

        if reasoning_piece.is_some()
            || delta.content.as_deref().is_some_and(|c| !c.is_empty())
            || delta.tool_calls.as_ref().is_some_and(|t| !t.is_empty())
        {
            self.outputs += 1;
            if self.ttft_ms.is_none() {
                self.ttft_ms = Some(self.elapsed_ms());
            }
        }

        if let Some(thinking) = reasoning_piece {
            self.reasoning.push_str(&thinking);
            on_delta(StreamDelta::Thinking(thinking));
        }

        if let Some(text) = delta.content {
            for (thinking, piece) in self.think.push(&text) {
                self.emit(thinking, piece, on_delta);
            }
        }

        if let Some(tc_deltas) = delta.tool_calls {
            for tc in tc_deltas {
                let idx = tc.index.unwrap_or(self.last_tool_index);
                self.last_tool_index = idx;
                let entry = self.tool_calls.entry(idx).or_default();

                if let Some(id) = tc.id {
                    if !id.is_empty() {
                        entry.id = id;
                    }
                }
                if let Some(kind) = tc.kind {
                    if !kind.is_empty() {
                        entry.kind = kind;
                    }
                }
                if let Some(func) = tc.function {
                    let mut name_added = false;
                    let mut args_piece = String::new();
                    if let Some(name) = func.name {
                        if !name.is_empty() {
                            entry.name.push_str(&name);
                            name_added = true;
                        }
                    }
                    if let Some(args) = func.arguments {
                        if !args.is_empty() {
                            entry.arguments.push_str(&args);
                            args_piece = args;
                        }
                    }
                    if name_added || !args_piece.is_empty() {
                        on_delta(StreamDelta::ToolCall {
                            index: idx,
                            name: entry.name.clone(),
                            arguments: args_piece,
                        });
                    }
                }
            }
        }

        Ok(false)
    }

    fn emit<F>(&mut self, thinking: bool, piece: String, on_delta: &mut F)
    where
        F: FnMut(StreamDelta),
    {
        if thinking {
            self.reasoning.push_str(&piece);
            on_delta(StreamDelta::Thinking(piece));
        } else {
            if self.first_visible_ms.is_none() && !piece.trim().is_empty() {
                self.first_visible_ms = Some(self.elapsed_ms());
            }
            self.content.push_str(&piece);
            on_delta(StreamDelta::Text(piece));
        }
    }

    /// Release any text held back while it might have been half a `<think>` tag.
    fn flush<F>(&mut self, on_delta: &mut F)
    where
        F: FnMut(StreamDelta),
    {
        for (thinking, piece) in self.think.finish() {
            self.emit(thinking, piece, on_delta);
        }
    }

    fn finish(self) -> CompletionResponse {
        let timing = StreamTiming {
            ttft_ms: self.ttft_ms,
            first_visible_ms: self.first_visible_ms,
            total_ms: self.elapsed_ms(),
        };
        let tool_calls = self
            .tool_calls
            .into_iter()
            .filter(|(_, tc)| !tc.name.is_empty() || !tc.arguments.is_empty())
            .map(|(idx, tc)| AssistantToolCall {
                id: if tc.id.is_empty() {
                    format!("call_{idx}")
                } else {
                    tc.id
                },
                kind: if tc.kind.is_empty() {
                    "function".to_string()
                } else {
                    tc.kind
                },
                function: FunctionCall {
                    name: tc.name,
                    arguments: tc.arguments,
                },
            })
            .collect();

        CompletionResponse {
            content: self.content,
            reasoning: self.reasoning,
            tool_calls,
            finish_reason: self.finish_reason,
            usage: self.usage,
            timing,
        }
    }
}

#[derive(Debug, Deserialize)]
struct SseChunk {
    #[serde(default)]
    choices: Vec<SseChoice>,
    #[serde(default)]
    usage: Option<StreamUsage>,
    #[serde(default)]
    error: Option<Value>,
}

#[derive(Debug, Deserialize)]
struct SseChoice {
    delta: Option<SseDelta>,
    finish_reason: Option<String>,
}

#[derive(Debug, Deserialize)]
struct SseDelta {
    content: Option<String>,
    reasoning_content: Option<String>,
    reasoning: Option<String>,
    tool_calls: Option<Vec<SseToolCallDelta>>,
}

#[derive(Debug, Deserialize)]
struct SseToolCallDelta {
    index: Option<usize>,
    id: Option<String>,
    #[serde(rename = "type")]
    kind: Option<String>,
    function: Option<SseFunctionDelta>,
}

#[derive(Debug, Deserialize)]
struct SseFunctionDelta {
    name: Option<String>,
    arguments: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thinking_is_off_unless_deep_reasoning_is_chosen() {
        let body = |client: InklingClient| -> Value {
            serde_json::from_str(&client.build_request_body(&[], &[]).unwrap()).unwrap()
        };
        let quick = body(InklingClient::new(InklingClientConfig::new("http://127.0.0.1:1", "", "m")));
        assert_eq!(quick["chat_template_kwargs"], serde_json::json!({ "enable_thinking": false }));
        let deep = body(InklingClient::new(
            InklingClientConfig::new("http://127.0.0.1:1", "", "m").with_thinking(true),
        ));
        assert_eq!(deep["chat_template_kwargs"]["enable_thinking"], true);
        // The canonical body leads with the template switch, keys sorted.
        let raw = InklingClient::new(InklingClientConfig::new("http://127.0.0.1:1", "", "m"))
            .build_request_body(&[], &[])
            .unwrap();
        assert!(raw.starts_with(r#"{"chat_template_kwargs":{"enable_thinking":false},"max_tokens":"#), "{raw}");
    }

    #[test]
    fn agent_turns_enforce_1536_max_tokens_floor_and_preserve_cognitive_property_order() {
        let mut cfg = InklingClientConfig::new("http://127.0.0.1:1", "", "m");
        cfg.max_tokens = 512;
        let client = InklingClient::new(cfg);
        let tools = crate::tools::tutor_tool_definitions();

        // Plain non-tool calls keep caller's max_tokens, while agent tool turns clamp to >= 1536.
        let plain: Value = serde_json::from_str(&client.build_request_body(&[], &[]).unwrap()).unwrap();
        assert_eq!(plain["max_tokens"], 512);

        let agent_raw = client.build_request_body(&[], &tools).unwrap();
        let agent: Value = serde_json::from_str(&agent_raw).unwrap();
        assert_eq!(agent["max_tokens"], AGENT_MIN_MAX_TOKENS);
        assert!(agent["max_tokens"].as_u64().unwrap() >= 1536);

        // Cognitive parameter ordering survives into the serialized request body!
        let make_props = agent_raw
            .split("\"name\":\"make\"")
            .nth(1)
            .expect("make in request body");
        let kind_pos = make_props.find("\"kind\":{").expect("kind prop");
        let title_pos = make_props.find("\"title\":{").expect("title prop");
        let summary_pos = make_props.find("\"summary\":{").expect("summary prop");
        let html_pos = make_props.find("\"html\":{").expect("html prop");
        assert!(kind_pos < title_pos && title_pos < html_pos && summary_pos < html_pos);
    }

    #[test]
    fn canonical_json_sorts_nested_keys_deterministically() {
        let a = serde_json::json!({
            "z": 1,
            "a": { "d": true, "b": [ { "y": 2, "x": 1 } ] },
            "m": "ok"
        });
        let b = serde_json::json!({
            "m": "ok",
            "a": { "b": [ { "x": 1, "y": 2 } ], "d": true },
            "z": 1
        });
        let sa = to_canonical_json_string(&a).unwrap();
        let sb = to_canonical_json_string(&b).unwrap();
        assert_eq!(sa, sb);
        assert_eq!(sa, r#"{"a":{"b":[{"x":1,"y":2}],"d":true},"m":"ok","z":1}"#);
    }

    #[test]
    fn sse_accumulator_handles_keepalives_empty_deltas_and_multi_chunk_tool_calls() {
        let lines = [
            ": keepalive",
            "",
            r#"data: {"choices":[{"delta":{},"finish_reason":null}]}"#,
            r#"data: {"choices":[{"delta":{"reasoning_content":"Plan step 1. "},"finish_reason":null}]}"#,
            r#"data: {"choices":[{"delta":{"reasoning":"Plan step 2."},"finish_reason":null}]}"#,
            r#"data: {"choices":[{"delta":{"content":"Creating explainer..."},"finish_reason":null}]}"#,
            r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_1","type":"function","function":{"name":"make","arguments":"{\"title\":"}}]},"finish_reason":null}]}"#,
            r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"\"Waves\"}"}}]},"finish_reason":"tool_calls"}]}"#,
            "data: [DONE]",
        ];

        let mut acc = SseAccumulator::default();
        let mut deltas = Vec::new();
        let mut done = false;
        for line in lines {
            if acc.feed_sse_line(line, &mut |d| deltas.push(d)).unwrap() {
                done = true;
                break;
            }
        }
        assert!(done);
        let resp = acc.finish();
        assert_eq!(resp.reasoning, "Plan step 1. Plan step 2.");
        assert_eq!(resp.content, "Creating explainer...");
        assert_eq!(resp.finish_reason.as_deref(), Some("tool_calls"));
        assert_eq!(resp.tool_calls.len(), 1);
        assert_eq!(resp.tool_calls[0].id, "call_1");
        assert_eq!(resp.tool_calls[0].function.name, "make");
        assert_eq!(resp.tool_calls[0].function.arguments, r#"{"title":"Waves"}"#);
        assert_eq!(
            deltas,
            vec![
                StreamDelta::Thinking("Plan step 1. ".to_string()),
                StreamDelta::Thinking("Plan step 2.".to_string()),
                StreamDelta::Text("Creating explainer...".to_string()),
                StreamDelta::ToolCall {
                    index: 0,
                    name: "make".to_string(),
                    arguments: "{\"title\":".to_string(),
                },
                StreamDelta::ToolCall {
                    index: 0,
                    name: "make".to_string(),
                    arguments: "\"Waves\"}".to_string(),
                },
            ]
        );
    }

    #[test]
    fn usage_on_the_trailing_empty_choices_chunk_is_kept() {
        let lines = [
            r#"data: {"choices":[{"delta":{"content":"Hi"},"finish_reason":null}]}"#,
            r#"data: {"choices":[{"delta":{},"finish_reason":"stop"}]}"#,
            r#"data: {"choices":[],"usage":{"prompt_tokens":1200,"completion_tokens":40,"prompt_tokens_details":{"cached_tokens":900},"model_load_duration":0.0,"time_to_first_token":0.21,"time_to_first_visible_token":0.25,"prompt_tokens_per_second":5400.5,"generation_tokens_per_second":61.2}}"#,
            "data: [DONE]",
        ];
        let mut acc = SseAccumulator::default();
        for line in lines {
            if acc.feed_sse_line(line, &mut |_| {}).unwrap() {
                break;
            }
        }
        let resp = acc.finish();
        let usage = resp.usage.expect("usage from the choices-less chunk");
        assert_eq!((usage.prompt_tokens, usage.completion_tokens), (Some(1200), Some(40)));
        assert_eq!(usage.cached_tokens(), Some(900));
        assert_eq!(usage.generation_tokens_per_second, Some(61.2));
        assert_eq!(resp.finish_reason.as_deref(), Some("stop"));
        assert!(resp.timing.ttft_ms.is_some() && resp.timing.first_visible_ms.is_some());

        // The request asks for it, and the key order stays canonical for the KV prefix cache.
        let raw = InklingClient::new(InklingClientConfig::new("http://127.0.0.1:1", "", "m"))
            .build_request_body(&[], &[])
            .unwrap();
        assert!(raw.contains(r#""stream":true,"stream_options":{"include_usage":true},"temperature":"#), "{raw}");
    }

    /// Streams `chunks` through the accumulator as `delta.content` and returns (deltas, response).
    fn stream_content(chunks: &[&str]) -> (Vec<StreamDelta>, CompletionResponse) {
        let mut acc = SseAccumulator::default();
        let mut deltas = Vec::new();
        for chunk in chunks {
            let line = format!(
                "data: {}",
                serde_json::json!({"choices":[{"delta":{"content": chunk},"finish_reason":null}]})
            );
            acc.feed_sse_line(&line, &mut |d| deltas.push(d)).unwrap();
        }
        acc.flush(&mut |d| deltas.push(d));
        (deltas, acc.finish())
    }

    #[test]
    fn inline_think_tags_stream_as_thinking_and_never_leak_into_text() {
        // Tags cut at every awkward place, plus a stray close tag and a "<" that is just text.
        let (deltas, resp) = stream_content(&[
            "<thi", "nk>plan: 2 < 3, ", "so go</th", "ink>The answ", "er is 4. a <", "b",
        ]);
        assert_eq!(resp.reasoning, "plan: 2 < 3, so go");
        assert_eq!(resp.content, "The answer is 4. a <b");
        assert!(deltas.iter().all(|d| match d {
            StreamDelta::Thinking(t) | StreamDelta::Text(t) => !t.contains("think>") && !t.contains("<thi"),
            StreamDelta::ToolCall { .. } => true,
        }));

        // The template put `<think>` in the prompt: only the close tag arrives.
        let (_, resp) = stream_content(&["reasoning...</think>Answer."]);
        assert_eq!(resp.content, "reasoning...Answer.");
        assert!(!resp.content.contains("think>"));

        // A multibyte char right before a held-back "<" must not split.
        let (_, resp) = stream_content(&["日本<", "think>x</think>語"]);
        assert_eq!((resp.content.as_str(), resp.reasoning.as_str()), ("日本語", "x"));
    }

    async fn read_http_req(stream: &mut tokio::net::TcpStream) -> (String, Value) {
        use tokio::io::AsyncReadExt;
        let mut buf = Vec::new();
        let mut tmp = [0u8; 2048];
        let head_end = loop {
            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                break pos;
            }
            let n = stream.read(&mut tmp).await.unwrap_or(0);
            if n == 0 {
                return (String::new(), Value::Null);
            }
            buf.extend_from_slice(&tmp[..n]);
        };
        let head = String::from_utf8_lossy(&buf[..head_end]).into_owned();
        let content_len = head
            .lines()
            .find_map(|line| {
                let (k, v) = line.split_once(':')?;
                k.eq_ignore_ascii_case("content-length")
                    .then(|| v.trim().parse::<usize>().ok())
                    .flatten()
            })
            .unwrap_or(0);
        let mut body = buf[head_end + 4..].to_vec();
        while body.len() < content_len {
            let n = stream.read(&mut tmp).await.unwrap_or(0);
            if n == 0 {
                break;
            }
            body.extend_from_slice(&tmp[..n]);
        }
        body.truncate(content_len);
        let parsed = serde_json::from_slice(&body).unwrap_or(Value::Null);
        (head, parsed)
    }

    #[tokio::test]
    async fn stream_chat_completion_enforces_auth_headers_and_surfaces_http_status_codes() {
        use std::collections::VecDeque;
        use std::sync::Mutex;
        use tokio::io::AsyncWriteExt;
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let responses = Arc::new(Mutex::new(VecDeque::from([
            (401u16, r#"{"error":"bad key"}"#.to_string()),
            (404, r#"{"error":"model mismatch"}"#.to_string()),
            (503, r#"{"error":"loading model"}"#.to_string()),
            (507, r#"{"detail":"out of memory"}"#.to_string()),
            (
                200,
                concat!(
                    "data: {\"choices\":[{\"delta\":{\"content\":\"OK\"}}]}\n\n",
                    "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
                    "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":2}}\n\n",
                    "data: [DONE]\n\n"
                )
                .to_string(),
            ),
        ])));
        let seen_heads = Arc::new(Mutex::new(Vec::<(String, Value)>::new()));
        let resp_srv = Arc::clone(&responses);
        let heads_srv = Arc::clone(&seen_heads);
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let (head, body) = read_http_req(&mut stream).await;
                heads_srv.lock().unwrap().push((head, body));
                let (code, payload) = resp_srv
                    .lock()
                    .unwrap()
                    .pop_front()
                    .unwrap_or((500, "{}".into()));
                let ct = if code == 200 {
                    "text/event-stream"
                } else {
                    "application/json"
                };
                let resp = format!(
                    "HTTP/1.1 {code} Status\r\nContent-Type: {ct}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
                    payload.len()
                );
                let _ = stream.write_all(resp.as_bytes()).await;
            }
        });

        let cfg = InklingClientConfig::new(
            format!("http://{addr}/v1/"),
            "remote-key",
            "lmstudio-community/gemma-4-12B-it-MLX-4bit",
        )
        .with_priority("background")
        .with_affinity_key("session-7");
        let client = InklingClient::new(cfg);
        let msgs = [ChatCompletionMessage::user_text("hi")];
        let cancel = CancelToken::new();

        for (expected_code, snippet) in [
            (401, "bad key"),
            (404, "model mismatch"),
            (503, "loading model"),
            (507, "out of memory"),
        ] {
            let err = client
                .stream_chat_completion(&msgs, &[], &cancel, |_| {})
                .await
                .unwrap_err();
            assert_eq!(http_status_of(&err), Some(expected_code), "{err}");
            assert!(err.to_string().contains(snippet), "{err}");
        }

        let resp = client
            .stream_chat_completion(&msgs, &[], &cancel, |_| {})
            .await
            .unwrap();
        assert_eq!(resp.content, "OK");
        assert_eq!(resp.usage.and_then(|u| u.completion_tokens), Some(2));

        let heads = seen_heads.lock().unwrap();
        let (first_head, first_body) = &heads[0];
        let lower = first_head.to_ascii_lowercase();
        assert!(lower.contains("post /v1/chat/completions "), "{first_head}");
        assert!(lower.contains("authorization: bearer remote-key"), "{first_head}");
        assert!(lower.contains(&format!("{PRIORITY_HEADER}: background")), "{first_head}");
        assert!(lower.contains("x-affinity-key: session-7"), "{first_head}");
        assert_eq!(first_body["model"], "lmstudio-community/gemma-4-12B-it-MLX-4bit");
    }

    #[tokio::test]
    async fn generic_openai_server_never_sees_local_engine_only_fields() {
        use tokio::io::AsyncWriteExt;
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let (head, body) = read_http_req(&mut stream).await;
                let lower = head.to_ascii_lowercase();
                // A strict OpenAI server (Ollama, LM Studio, llama.cpp) refuses unknown fields.
                let rejected = lower.contains(PRIORITY_HEADER)
                    || lower.contains("x-affinity-key")
                    || body.get("chat_template_kwargs").is_some();
                let (code, payload) = if rejected {
                    (400, r#"{"error":"unknown field"}"#.to_string())
                } else {
                    (
                        200,
                        concat!(
                            "data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\n",
                            "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
                            "data: [DONE]\n\n"
                        )
                        .to_string(),
                    )
                };
                let resp = format!(
                    "HTTP/1.1 {code} X\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
                    payload.len()
                );
                let _ = stream.write_all(resp.as_bytes()).await;
            }
        });

        let msgs = [ChatCompletionMessage::user_text("hi")];
        let cancel = CancelToken::new();
        let make = |generic: bool| {
            let cfg = InklingClientConfig::new(format!("http://{addr}"), "", "llama3.2")
                .with_priority("background")
                .with_affinity_key("session-7");
            InklingClient::new(if generic { cfg.generic_openai() } else { cfg })
        };

        let err = make(false)
            .stream_chat_completion(&msgs, &[], &cancel, |_| {})
            .await
            .unwrap_err();
        assert_eq!(http_status_of(&err), Some(400), "{err}");
        let ok = make(true)
            .stream_chat_completion(&msgs, &[], &cancel, |_| {})
            .await
            .unwrap();
        assert_eq!(ok.content, "hi");
    }

    #[tokio::test]
    async fn stream_chat_completion_handles_cancel_token_and_abrupt_stream_drops() {
        use tokio::io::AsyncWriteExt;
        use tokio::net::TcpListener;

        let msgs = [ChatCompletionMessage::user_text("stream")];

        // 1. Pre-cancelled token returns Cancelled without connecting.
        let pre = CancelToken::new();
        pre.cancel();
        let client = InklingClient::new(InklingClientConfig::new("http://127.0.0.1:1", "", "m"));
        assert!(matches!(
            client.stream_chat_completion(&msgs, &[], &pre, |_| {}).await,
            Err(TutorError::Cancelled)
        ));

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let release = Arc::new(Notify::new());
        let release_srv = Arc::clone(&release);
        tokio::spawn(async move {
            // Mode 0: send one chunked SSE delta, then stall until cancelled.
            if let Ok((mut stream, _)) = listener.accept().await {
                let _ = read_http_req(&mut stream).await;
                let _ = stream
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n")
                    .await;
                let chunk = "data: {\"choices\":[{\"delta\":{\"content\":\"half \"}}]}\n\n";
                let frame = format!("{:x}\r\n{chunk}\r\n", chunk.len());
                let _ = stream.write_all(frame.as_bytes()).await;
                let _ = stream.flush().await;
                release_srv.notified().await;
            }
            // Mode 1: send one chunked SSE delta, then drop socket without chunk terminator.
            if let Ok((mut stream, _)) = listener.accept().await {
                let _ = read_http_req(&mut stream).await;
                let _ = stream
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n")
                    .await;
                let chunk = "data: {\"choices\":[{\"delta\":{\"content\":\"cut\"}}]}\n\n";
                let frame = format!("{:x}\r\n{chunk}\r\n", chunk.len());
                let _ = stream.write_all(frame.as_bytes()).await;
                let _ = stream.flush().await;
                drop(stream);
            }
            // Mode 2: truncated SSE JSON line with Connection: close.
            if let Ok((mut stream, _)) = listener.accept().await {
                let _ = read_http_req(&mut stream).await;
                let body = "data: {\"choices\":[{\"delta\":";
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes()).await;
            }
        });

        let client = InklingClient::new(InklingClientConfig::new(
            format!("http://{addr}"),
            "",
            "m",
        ));

        // 2. Cooperative mid-stream cancel aborts immediately after first delta.
        let cancel = CancelToken::new();
        let cancel_trigger = cancel.clone();
        let res = client
            .stream_chat_completion(&msgs, &[], &cancel, |_| cancel_trigger.cancel())
            .await;
        assert!(matches!(res, Err(TutorError::Cancelled)), "{res:?}");
        release.notify_waiters();

        // 3. Abrupt TCP drop on chunked stream surfaces Http SSE stream read error.
        let drop_err = client
            .stream_chat_completion(&msgs, &[], &CancelToken::new(), |_| {})
            .await
            .unwrap_err();
        assert!(
            matches!(drop_err, TutorError::Http(ref m) if m.contains("SSE stream read error")),
            "{drop_err:?}"
        );

        // 4. Truncated SSE JSON line surfaces Protocol error.
        let proto_err = client
            .stream_chat_completion(&msgs, &[], &CancelToken::new(), |_| {})
            .await
            .unwrap_err();
        assert!(
            matches!(proto_err, TutorError::Protocol(ref m) if m.contains("malformed SSE JSON chunk")),
            "{proto_err:?}"
        );
    }

    #[tokio::test]
    async fn stream_chat_completion_initiates_tls_handshake_for_https_endpoints() {
        use tokio::io::AsyncReadExt;
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = tokio::sync::oneshot::channel::<Vec<u8>>();
        tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 64];
            let n = stream.read(&mut buf).await.unwrap_or(0);
            let _ = tx.send(buf[..n].to_vec());
        });

        let client = InklingClient::new(InklingClientConfig::new(
            format!("https://{addr}/v1"),
            "k",
            "m",
        ));
        let err = client
            .stream_chat_completion(
                &[ChatCompletionMessage::user_text("hi")],
                &[],
                &CancelToken::new(),
                |_| {},
            )
            .await
            .unwrap_err();

        let wire = rx.await.unwrap();
        assert!(
            wire.len() >= 2 && wire[0] == 0x16 && wire[1] == 0x03,
            "expected TLS ClientHello (0x16 0x03), got {wire:?}"
        );
        assert_eq!(resend_limit(&err), 4, "expected retryable Http error: {err:?}");
    }

    #[test]
    fn think_splitter_closes_on_first_close_tag_without_same_route_nesting() {
        let mut splitter = ThinkSplitter::default();
        let mut thinking = String::new();
        let mut visible = String::new();
        let input = "<think><think>plan</think>The answer is 4.";
        for (i, ch) in input.char_indices() {
            for (is_think, chunk) in splitter.push(&input[i..i + ch.len_utf8()]) {
                if is_think {
                    thinking.push_str(&chunk);
                } else {
                    visible.push_str(&chunk);
                }
            }
        }
        for (is_think, chunk) in splitter.finish() {
            if is_think {
                thinking.push_str(&chunk);
            } else {
                visible.push_str(&chunk);
            }
        }
        assert_eq!(thinking, "<think>plan");
        assert_eq!(visible, "The answer is 4.");
    }
}
