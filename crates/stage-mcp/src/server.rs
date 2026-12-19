//! Core MCP server handler (`StageMcpServer`) serving the exact 3 fixed O(1) tools from
//! `stage::TOOLS_JSON`, the `ui://didactum/stage/live` MCP Apps resource, and optional loopback
//! live-app attach.

use std::sync::{Arc, Mutex};

use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, Implementation,
    ListResourcesResult, ListToolsResult, PaginatedRequestParams, ReadResourceRequestParams,
    ReadResourceResponse, ReadResourceResult, Resource, ResourceContents, ServerCapabilities,
    ServerConfig, Tool,
};
use rmcp::service::RequestContext;
use rmcp::{ErrorData as McpError, RoleServer, ServerHandler};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use stage::form::FormCard;
use stage::{
    registry, Finding, LookMode, Registry, Senses, Session, StageDelta, StageHost, StageRequest,
    StageResponse, Stages, PRIMER, TOOLS_JSON,
};

use crate::attach::{AttachClient, AttachError};
use crate::eyes::render_filmstrip_png_b64;
use crate::view::{render_live_html, LIVE_STAGE_URI};

const MAX_FIND_OTHER_MATCHES: usize = 4;
const MAX_FAMILY_FULL_CARDS: usize = 2;

/// Compact JSON payload returned by `stage_show`. Never contains raw `<svg>` or `<html>`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StageShowOutput {
    pub id: String,
    pub rev: u32,
    pub rendered_summary: String,
    pub audit_findings: Vec<Finding>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub better_form_hint: Option<String>,
}

/// Host used for standalone execution; collects deltas and delegates filmstrip rendering to the
/// feature-gated `eyes` hook.
#[derive(Default)]
struct StandaloneHost {
    deltas: Vec<StageDelta>,
}

impl StageHost for StandaloneHost {
    fn deliver(&mut self, delta: &StageDelta) {
        self.deltas.push(delta.clone());
    }

    fn senses(&self) -> Senses {
        Senses::ALL
    }

    fn film(&mut self, session: &Session, beat: Option<u32>) -> Option<String> {
        render_filmstrip_png_b64(session, beat)
    }
}

/// Standalone / attachable O(1) 3-tool MCP server for Didactum Stage.
#[derive(Clone, Default)]
pub struct StageMcpServer {
    /// Process-wide stages keyed by stage id so stages outlive stateless HTTP requests.
    stages: Arc<Mutex<Stages>>,
    /// Most recently shown stage id, served by `ui://didactum/stage/live`.
    latest_stage_id: Arc<Mutex<Option<String>>>,
    /// Optional loopback live-app attach client (`127.0.0.1` / `localhost` / `[::1]` only).
    attach: Option<Arc<AttachClient>>,
}

impl StageMcpServer {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_attach(client: AttachClient) -> Self {
        Self {
            stages: Arc::new(Mutex::new(Stages::default())),
            latest_stage_id: Arc::new(Mutex::new(None)),
            attach: Some(Arc::new(client)),
        }
    }

    pub fn from_attach_option(client: Option<AttachClient>) -> Self {
        match client {
            Some(c) => Self::with_attach(c),
            None => Self::new(),
        }
    }

    pub fn is_attached(&self) -> bool {
        self.attach.is_some()
    }

    /// Raw O(1) tools schema JSON from `stage::TOOLS_JSON`.
    pub fn tools_list_json() -> &'static str {
        TOOLS_JSON
    }

    /// Parsed `rmcp::model::Tool` definitions from `stage::TOOLS_JSON`.
    pub fn tools(&self) -> Vec<Tool> {
        serde_json::from_str::<Vec<Tool>>(TOOLS_JSON).expect("stage::TOOLS_JSON must be valid JSON")
    }

    /// Renders the self-contained HTML shell for `ui://didactum/stage/live` (or a specific stage id).
    pub fn read_live_stage_html(&self, requested_id: Option<&str>) -> String {
        let target_id = requested_id.map(str::to_string).or_else(|| {
            self.latest_stage_id
                .lock()
                .ok()
                .and_then(|guard| guard.clone())
        });
        let stages = self.stages.lock().expect("stages mutex poisoned");
        let session = target_id.as_deref().and_then(|id| stages.session(id));
        render_live_html(session)
    }

    /// Merged 1-round-trip search + syntax card + working example for `stage_find(need)`.
    pub fn find_forms(need: &str, caps: Senses) -> String {
        let reg = registry();
        let trimmed = need.trim();
        if trimmed.is_empty() {
            return format!(
                "Families of forms. Ask for a family, form id, or what you want to express.\n{}",
                reg.index(caps)
            );
        }

        let lower = trimmed.to_ascii_lowercase();

        // 1. Exact form id or unique short name (e.g. "arch.k8s", "k8s", "molecule").
        if let Some(form) = reg.get(&lower) {
            if form.card().senses.within(caps) {
                return Registry::card_text(form.card());
            }
        }

        // 2. Exact family match (e.g. "arch", "audio", "chem", "haptics").
        let family_cards: Vec<&FormCard> = reg
            .cards(caps)
            .filter(|c| c.family() == lower)
            .collect();
        if !family_cards.is_empty() {
            let mut out = String::new();
            for card in family_cards.iter().take(MAX_FAMILY_FULL_CARDS) {
                out.push_str(&Registry::card_text(card));
                out.push('\n');
            }
            if family_cards.len() > MAX_FAMILY_FULL_CARDS {
                out.push_str("More in family:\n");
                for card in family_cards
                    .iter()
                    .skip(MAX_FAMILY_FULL_CARDS)
                    .take(MAX_FIND_OTHER_MATCHES)
                {
                    out.push_str(&format!("{}: {}\n", card.id, card.when_to_use));
                }
            }
            return out.trim_end().to_string();
        }

        // 3. Free-text search: return full syntax card + working example for the best match
        //    in 1 round trip, plus compact summaries of up to 4 runner-ups.
        let query_words = tokenize(&lower);
        let mut hits: Vec<(usize, &FormCard)> = reg
            .cards(caps)
            .filter_map(|card| {
                let key_text = format!("{} {}", card.id, card.keywords.join(" ")).to_ascii_lowercase();
                let key_words = tokenize(&key_text);
                let prose_words = tokenize(&card.when_to_use.to_ascii_lowercase());
                let score: usize = query_words
                    .iter()
                    .map(|w| {
                        let exact_key = usize::from(key_words.contains(w));
                        let exact_prose = usize::from(prose_words.contains(w));
                        let stem_key = if exact_key == 0 {
                            usize::from(
                                key_words
                                    .iter()
                                    .any(|k| k.len() >= 3 && w.len() >= 3 && (w.starts_with(k) || k.starts_with(w))),
                            )
                        } else {
                            0
                        };
                        2 * exact_key + exact_prose + stem_key
                    })
                    .sum();
                (score > 0).then_some((score, card))
            })
            .collect();

        hits.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.id.cmp(b.1.id)));
        if hits.is_empty() {
            return format!(
                "Nothing matches \"{trimmed}\". Families:\n{}",
                reg.index(caps)
            );
        }

        let mut out = Registry::card_text(hits[0].1);
        if hits.len() > 1 {
            out.push_str("\nOther matches:\n");
            for (_, card) in hits.iter().skip(1).take(MAX_FIND_OTHER_MATCHES) {
                out.push_str(&format!("{}: {}\n", card.id, card.when_to_use));
            }
        }
        out.trim_end().to_string()
    }

    /// Executes one of the 3 fixed tools (`stage_show`, `stage_find`, `stage_look`).
    pub async fn execute_tool(&self, name: &str, arguments: Value) -> Result<CallToolResult, McpError> {
        let request = StageRequest::from_call(name, arguments)
            .map_err(|e| McpError::invalid_params(e, None))?;

        match &request {
            StageRequest::StageFind { need } => {
                let text = Self::find_forms(need, Senses::ALL);
                let mut res = CallToolResult::success(vec![ContentBlock::text(text.clone())]);
                res.structured_content = Some(json!({
                    "need": need,
                    "result": text,
                }));
                Ok(res)
            }
            StageRequest::StageShow { .. } => {
                let response = match &self.attach {
                    Some(client) => match client.send_stage_rpc(&request).await {
                        Ok(resp) => resp,
                        Err(err) => return Ok(attach_error_result(err)),
                    },
                    None => {
                        let mut host = StandaloneHost::default();
                        let resp = self
                            .stages
                            .lock()
                            .expect("stages mutex poisoned")
                            .handle(request, &mut host);
                        if let Some(id) = resp.stage_id.as_ref() {
                            if self
                                .stages
                                .lock()
                                .expect("stages mutex poisoned")
                                .session(id)
                                .is_some()
                            {
                                *self
                                    .latest_stage_id
                                    .lock()
                                    .expect("latest_stage_id mutex poisoned") = Some(id.clone());
                            }
                        }
                        resp
                    }
                };
                Ok(format_stage_show_result(response))
            }
            StageRequest::StageLook { mode, .. } => {
                let look_mode = *mode;
                let response = match &self.attach {
                    Some(client) => match client.send_stage_rpc(&request).await {
                        Ok(resp) => resp,
                        Err(err) => return Ok(attach_error_result(err)),
                    },
                    None => {
                        let mut host = StandaloneHost::default();
                        self.stages
                            .lock()
                            .expect("stages mutex poisoned")
                            .handle(request, &mut host)
                    }
                };
                Ok(format_stage_look_result(response, look_mode))
            }
        }
    }
}

impl ServerHandler for StageMcpServer {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(
            ServerCapabilities::builder()
                .enable_tools()
                .enable_resources()
                .build(),
        )
        .with_server_info(Implementation::new(
            "didactum-stage-mcp",
            env!("CARGO_PKG_VERSION"),
        ))
        .with_instructions(PRIMER)
    }

    async fn list_tools(
        &self,
        _: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, McpError> {
        Ok(ListToolsResult::with_all_items(self.tools()))
    }

    async fn call_tool(
        &self,
        call: CallToolRequestParams,
        _: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, McpError> {
        let arguments = call.arguments.map(Value::Object).unwrap_or_default();
        let result = self.execute_tool(&call.name, arguments).await?;
        Ok(result.into())
    }

    async fn list_resources(
        &self,
        _: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> Result<ListResourcesResult, McpError> {
        let live = Resource::new(LIVE_STAGE_URI, "didactum-stage-live")
            .with_title("Didactum Live Stage")
            .with_description(
                "Self-contained HTML shell for rendering Didactum Stage expressions live (zero external CDN URLs).",
            )
            .with_mime_type("text/html");
        Ok(ListResourcesResult::with_all_items(vec![live]))
    }

    async fn read_resource(
        &self,
        request: ReadResourceRequestParams,
        _: RequestContext<RoleServer>,
    ) -> Result<ReadResourceResponse, McpError> {
        let uri = request.uri.as_str();
        let stage_id = if uri == LIVE_STAGE_URI {
            None
        } else if let Some(query) = uri.strip_prefix(&format!("{LIVE_STAGE_URI}?")) {
            query
                .split('&')
                .find_map(|pair| pair.strip_prefix("id="))
                .filter(|id| !id.is_empty())
        } else {
            return Err(McpError::resource_not_found(
                format!("unknown resource '{uri}' (expected {LIVE_STAGE_URI})"),
                None,
            ));
        };

        let html = self.read_live_stage_html(stage_id);
        let contents = ResourceContents::text(html, request.uri).with_mime_type("text/html");
        Ok(ReadResourceResult::new(vec![contents]).into())
    }
}

fn format_stage_show_result(response: StageResponse) -> CallToolResult {
    let output = StageShowOutput {
        id: response.stage_id.unwrap_or_default(),
        rev: response.rev.unwrap_or(0),
        rendered_summary: response.text,
        audit_findings: response.fix,
        better_form_hint: response.better_form_hint,
    };
    let compact_json = serde_json::to_string(&output).unwrap_or_else(|_| "{}".into());
    let structured = serde_json::to_value(&output).ok();
    let mut res = if response.ok {
        CallToolResult::success(vec![ContentBlock::text(compact_json)])
    } else {
        CallToolResult::error(vec![ContentBlock::text(compact_json)])
    };
    res.structured_content = structured;
    res
}

fn format_stage_look_result(response: StageResponse, mode: LookMode) -> CallToolResult {
    let has_filmstrip = response.film_png.is_some();
    let mut blocks = vec![ContentBlock::text(response.text.clone())];
    if let Some(png_b64) = response.film_png {
        blocks.push(ContentBlock::image(png_b64, "image/png"));
    }
    let structured = json!({
        "stage_id": response.stage_id,
        "rev": response.rev,
        "mode": mode,
        "audit_findings": response.fix,
        "has_filmstrip": has_filmstrip,
    });
    let mut res = if response.ok {
        CallToolResult::success(blocks)
    } else {
        CallToolResult::error(blocks)
    };
    res.structured_content = Some(structured);
    res
}

fn attach_error_result(err: AttachError) -> CallToolResult {
    let code = match &err {
        AttachError::KioskRefused(_) => "KIOSK_FORBIDDEN",
        AttachError::Unauthorized(_) => "UNAUTHORIZED",
        AttachError::NonLoopbackUrl(_) => "NON_LOOPBACK_REFUSED",
        AttachError::Timeout(_) => "TIMEOUT",
        _ => "ATTACH_ERROR",
    };
    let payload = json!({
        "error": code,
        "message": err.to_string(),
    });
    let text = serde_json::to_string(&payload).unwrap_or_else(|_| err.to_string());
    let mut res = CallToolResult::error(vec![ContentBlock::text(text)]);
    res.structured_content = Some(payload);
    res
}

fn tokenize(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|w| w.len() >= 2)
        .map(str::to_string)
        .collect()
}
