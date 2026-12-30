//! Core unified `rmcp` MCP server (`DidactumMcpServer`) for Didactum Living Sheet v1.
//!
//! Implements:
//! - T5 sheet/memory tools (`express`, `find`, `look`, `read`, `record`) + typed control surface (`see`)
//! - `UNIFIED_INSTRUCTIONS` in `initialize` + compact internal `tier2_context` tail on responses
//! - `notifications/progress` per line during `express` when `_meta.progressToken` is supplied
//! - Full MCP Primitives: `resources/list`, `resources/templates/list`, `resources/read`,
//!   `resources/subscribe`, `resources/unsubscribe`, `prompts/list`, `prompts/get`

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, GetPromptRequestParams,
    GetPromptResponse, Implementation, ListPromptsResult, ListResourceTemplatesResult,
    ListResourcesResult, ListToolsResult, PaginatedRequestParams, ProgressNotificationParam,
    ReadResourceRequestParams, ReadResourceResponse, ReadResourceResult, Resource,
    ResourceContents, ResourceUpdatedNotificationParam, ServerCapabilities, ServerConfig,
    SubscribeRequestParams, Tool, UnsubscribeRequestParams,
};
use rmcp::service::RequestContext;
use rmcp::{ErrorData as McpError, RoleServer, ServerHandler};
use serde_json::{json, Value};
use stage::Senses;

use crate::argstream::parse_argstream_preview;
use crate::backend::{ExpressOutcome, InMemoryBackend, LookOutcome, SheetHostBackend};
use crate::commands::{is_command_tool, mutates};
use crate::control_surface::{ActArgs, SeeArgs, ShowArgs, WaitArgs};
use crate::pedagogy::UNIFIED_INSTRUCTIONS;
use crate::playbooks::find_unified;
use crate::primitives::{
    get_prompt, list_prompts, read_form_resource, render_sheet_preview_html, resource_templates,
    static_resources, study_uri_to_view, SHEET_PREVIEW_URI,
};
use crate::tools::{
    tools, ExpressArgs, FindArgs, LookArgs, ReadArgs, RecordArgs, IN_APP_TOOL_NAMES,
};

/// Unified Living Sheet v1 MCP server.
#[derive(Clone)]
pub struct DidactumMcpServer {
    backend: Arc<dyn SheetHostBackend>,
    subscriptions: Arc<Mutex<BTreeSet<String>>>,
    attach_tier2_tail: bool,
    in_app_tools: bool,
}

impl Default for DidactumMcpServer {
    fn default() -> Self {
        Self::new(Arc::new(InMemoryBackend::new()))
    }
}

impl DidactumMcpServer {
    pub fn new(backend: Arc<dyn SheetHostBackend>) -> Self {
        Self {
            backend,
            subscriptions: Arc::new(Mutex::new(BTreeSet::new())),
            attach_tier2_tail: true,
            in_app_tools: false,
        }
    }

    pub fn standalone_tutor() -> Self {
        Self::default()
    }

    pub fn with_tier2_tail(mut self, enabled: bool) -> Self {
        self.attach_tier2_tail = enabled;
        self
    }

    /// Restricts `tools/list` and tool execution to the in-app subset (`find`, `look`, `read`,
    /// `see`, `show`, `wait`) used by contained in-app Claude turns (`--in-app`).
    pub fn with_in_app_tools(mut self, enabled: bool) -> Self {
        self.in_app_tools = enabled;
        self
    }

    pub fn backend(&self) -> &Arc<dyn SheetHostBackend> {
        &self.backend
    }

    /// Returns the exact tool list visible on this server.
    pub fn visible_tools(&self) -> Vec<Tool> {
        let mut all = tools();
        all.retain(|t| !is_command_tool(&t.name) || self.backend.has_stage_commands());
        if self.in_app_tools {
            all.into_iter()
                .filter(|t| IN_APP_TOOL_NAMES.contains(&t.name.as_ref()))
                .collect()
        } else {
            all
        }
    }

    /// Returns currently subscribed resource URIs.
    pub fn subscribed_uris(&self) -> Vec<String> {
        self.subscriptions
            .lock()
            .expect("subscriptions poisoned")
            .iter()
            .cloned()
            .collect()
    }

    /// Non-committing `argstream` preview helper: parses an incomplete JSON tool call string
    /// cleanly without mutating backend state.
    pub fn preview_argstream(&self, partial_json: &str) -> crate::argstream::ArgStreamPreview {
        parse_argstream_preview(partial_json)
    }

    /// Direct programmatic tool execution (used by both `ServerHandler::call_tool` and tests).
    pub async fn execute_tool(
        &self,
        name: &str,
        arguments: Value,
    ) -> Result<CallToolResult, McpError> {
        self.execute_tool_with_context(name, arguments, None).await
    }

    async fn execute_tool_with_context(
        &self,
        name: &str,
        arguments: Value,
        ctx: Option<&RequestContext<RoleServer>>,
    ) -> Result<CallToolResult, McpError> {
        if self.in_app_tools && !IN_APP_TOOL_NAMES.contains(&name) {
            return Err(McpError::invalid_params(
                format!("tool '{name}' is not available in --in-app mode"),
                None,
            ));
        }
        let result = match name {
            "express" => self.handle_express(arguments, ctx).await?,
            "find" => self.handle_find(arguments).await?,
            "look" => self.handle_look(arguments).await?,
            "read" => self.handle_read(arguments).await?,
            "record" => self.handle_record(arguments).await?,
            "plan" => self.handle_plan(arguments).await?,
            "make" => self.handle_make(arguments).await?,
            "see" => self.handle_see(arguments).await?,
            "show" => self.handle_show(arguments).await?,
            "wait" => self.handle_wait(arguments).await?,
            "act" => self.handle_act(arguments).await?,
            command if is_command_tool(command) => self.handle_stage_command(command, arguments).await,
            other => {
                return Err(McpError::invalid_params(
                    format!("unknown tool '{other}'"),
                    None,
                ));
            }
        };

        // Notify subscribed MCP clients if this call mutated a sheet or study resource.
        if let Some(context) = ctx {
            self.flush_resource_notifications(name, &result, context).await;
        }

        Ok(result)
    }

    async fn handle_express(
        &self,
        arguments: Value,
        ctx: Option<&RequestContext<RoleServer>>,
    ) -> Result<CallToolResult, McpError> {
        let args: ExpressArgs = match serde_json::from_value(arguments) {
            Ok(a) => a,
            Err(e) => {
                return Ok(tool_error(
                    "INVALID_EXPRESS_ARGS",
                    format!(
                        "Repair: invalid `express` arguments ({e}). Expected optional `id`, `edit` (create|replace|append|remove), optional `form`, and `source`."
                    ),
                ));
            }
        };

        if let Err(hint) = args.validate() {
            return Ok(tool_error("VALIDATION_ERROR", hint));
        }

        // Emit `notifications/progress` per non-empty source line when client supplied a progressToken.
        if let Some(context) = ctx {
            if let Some(token) = context.meta.get_progress_token() {
                let lines: Vec<&str> = args
                    .source
                    .lines()
                    .map(str::trim)
                    .filter(|l| !l.is_empty() && !l.starts_with('#'))
                    .collect();
                let total = lines.len().max(1) as f64;
                for (idx, line) in lines.iter().enumerate() {
                    let preview_line: String = line.chars().take(60).collect();
                    let note = ProgressNotificationParam::new(token.clone(), (idx + 1) as f64)
                        .with_total(total)
                        .with_message(format!("line {}: {preview_line}", idx + 1));
                    let _ = context.peer.notify_progress(note).await;
                }
            }
        }

        match self.backend.express(args).await {
            Ok(outcome) => Ok(self.format_express_result(outcome).await),
            Err(err) => Ok(tool_error("EXPRESS_FAILED", err)),
        }
    }

    async fn handle_find(&self, arguments: Value) -> Result<CallToolResult, McpError> {
        let args: FindArgs = match serde_json::from_value(arguments) {
            Ok(a) => a,
            Err(e) => {
                return Ok(tool_error(
                    "INVALID_FIND_ARGS",
                    format!("Repair: `find` requires `need` (string). ({e})"),
                ));
            }
        };
        let raw_result = find_unified(&args.need, Senses::ALL);
        let mut text = raw_result.clone();
        self.append_tier2_tail(&mut text).await;
        let mut res = CallToolResult::success(vec![ContentBlock::text(text)]);
        res.structured_content = Some(json!({
            "need": args.need,
            "result": raw_result,
        }));
        Ok(res)
    }

    async fn handle_look(&self, arguments: Value) -> Result<CallToolResult, McpError> {
        let args: LookArgs = match serde_json::from_value(arguments) {
            Ok(a) => a,
            Err(e) => {
                return Ok(tool_error(
                    "INVALID_LOOK_ARGS",
                    format!(
                        "Repair: `look` requires `sheet_id` (plus optional `mode`: summary|audit|filmstrip|onion|diff and optional `beat`). ({e})"
                    ),
                ));
            }
        };
        match self.backend.look(args).await {
            Ok(outcome) => Ok(self.format_look_result(outcome).await),
            Err(err) => Ok(tool_error("LOOK_FAILED", err)),
        }
    }

    async fn handle_read(&self, arguments: Value) -> Result<CallToolResult, McpError> {
        let args: ReadArgs = match serde_json::from_value(arguments) {
            Ok(a) => a,
            Err(e) => {
                return Ok(tool_error(
                    "INVALID_READ_ARGS",
                    format!(
                        "Repair: `read` requires `view` (search|explainer|due_cards|misconceptions|syllabus|stats|conversations|profile|retrievability|exam_readiness|attachment). ({e})"
                    ),
                ));
            }
        };
        if let Err(hint) = args.validate() {
            return Ok(tool_error("VALIDATION_ERROR", hint));
        }
        match self.backend.read(args).await {
            Ok(payload) => {
                let mut text = serde_json::to_string_pretty(&payload)
                    .unwrap_or_else(|_| payload.to_string());
                self.append_tier2_tail(&mut text).await;
                let mut res = CallToolResult::success(vec![ContentBlock::text(text)]);
                res.structured_content = Some(payload);
                Ok(res)
            }
            Err(err) => Ok(tool_error("READ_FAILED", err)),
        }
    }

    async fn handle_record(&self, arguments: Value) -> Result<CallToolResult, McpError> {
        // Explicit clear repair error if a model tries an opaque `payload` wrapper.
        if arguments.get("payload").is_some() {
            return Ok(tool_error(
                "OPAQUE_PAYLOAD_DISALLOWED",
                "Repair: `record` uses flat typed top-level fields (never a nested `payload` object). Pass `kind` plus the typed fields directly.",
            ));
        }

        let args: RecordArgs = match serde_json::from_value(arguments) {
            Ok(a) => a,
            Err(e) => {
                return Ok(tool_error(
                    "INVALID_RECORD_ARGS",
                    format!(
                        "Repair: invalid `record` arguments ({e}). Pass `kind` (mastery|patch|link|organize|profile) with flat typed fields. Artifacts are made with `make`."
                    ),
                ));
            }
        };
        if let Err(hint) = args.validate() {
            return Ok(tool_error("VALIDATION_ERROR", hint));
        }
        match self.backend.record(args).await {
            Ok(payload) => {
                let mut text = serde_json::to_string(&payload).unwrap_or_else(|_| "{}".into());
                self.append_tier2_tail(&mut text).await;
                let mut res = CallToolResult::success(vec![ContentBlock::text(text)]);
                res.structured_content = Some(payload);
                Ok(res)
            }
            Err(err) => Ok(tool_error("RECORD_FAILED", err)),
        }
    }

    async fn handle_plan(&self, arguments: Value) -> Result<CallToolResult, McpError> {
        match self.backend.plan(arguments).await {
            Ok(payload) => {
                let ok = payload.get("ok").and_then(Value::as_bool).unwrap_or(true);
                let mut text = serde_json::to_string(&payload).unwrap_or_else(|_| "{}".into());
                self.append_tier2_tail(&mut text).await;
                let mut res = if ok {
                    CallToolResult::success(vec![ContentBlock::text(text)])
                } else {
                    CallToolResult::error(vec![ContentBlock::text(text)])
                };
                res.structured_content = Some(payload);
                Ok(res)
            }
            Err(err) => Ok(tool_error("PLAN_FAILED", err)),
        }
    }

    async fn handle_make(&self, arguments: Value) -> Result<CallToolResult, McpError> {
        match self.backend.make(arguments).await {
            Ok(payload) => {
                let ok = payload.get("ok").and_then(Value::as_bool).unwrap_or(true);
                let mut text = serde_json::to_string(&payload).unwrap_or_else(|_| "{}".into());
                self.append_tier2_tail(&mut text).await;
                let mut res = if ok {
                    CallToolResult::success(vec![ContentBlock::text(text)])
                } else {
                    CallToolResult::error(vec![ContentBlock::text(text)])
                };
                res.structured_content = Some(payload);
                Ok(res)
            }
            Err(err) => Ok(tool_error("MAKE_FAILED", err)),
        }
    }

    async fn handle_see(&self, arguments: Value) -> Result<CallToolResult, McpError> {
        let args: SeeArgs = if arguments.is_null() {
            SeeArgs::default()
        } else {
            match serde_json::from_value(arguments) {
                Ok(a) => a,
                Err(e) => {
                    return Ok(tool_error(
                        "INVALID_SEE_ARGS",
                        format!(
                            "Repair: invalid `see` arguments ({e}). Expected optional `of` (stage|window|<ref>) and optional `image` (boolean)."
                        ),
                    ));
                }
            }
        };
        let want_image = args.image.unwrap_or(true);
        let payload_args = serde_json::to_value(&args).unwrap_or_else(|_| json!({}));
        match self.backend.control("see", payload_args).await {
            Ok(mut payload) => {
                let png_b64 = payload
                    .as_object_mut()
                    .and_then(|obj| obj.remove("image_png_b64"))
                    .and_then(|v| v.as_str().map(str::to_string));
                let has_image = want_image && png_b64.is_some();
                if let Some(obj) = payload.as_object_mut() {
                    obj.insert("has_image".to_string(), Value::Bool(has_image));
                }
                let mut text = payload
                    .get("text")
                    .and_then(Value::as_str)
                    .or_else(|| payload.get("state").and_then(Value::as_str))
                    .map(str::to_string)
                    .unwrap_or_else(|| {
                        serde_json::to_string_pretty(&payload)
                            .unwrap_or_else(|_| payload.to_string())
                    });
                self.append_tier2_tail(&mut text).await;
                let mut blocks = vec![ContentBlock::text(text)];
                if want_image {
                    if let Some(b64) = png_b64 {
                        blocks.push(ContentBlock::image(b64, "image/png"));
                    }
                }
                let mut res = CallToolResult::success(blocks);
                res.structured_content = Some(payload);
                Ok(res)
            }
            Err(err) => Ok(tool_error("CONTROL_SEE_FAILED", err)),
        }
    }

    async fn handle_show(&self, arguments: Value) -> Result<CallToolResult, McpError> {
        let args: ShowArgs = if arguments.is_null() {
            ShowArgs::default()
        } else {
            match serde_json::from_value(arguments) {
                Ok(a) => a,
                Err(e) => {
                    return Ok(tool_error(
                        "INVALID_SHOW_ARGS",
                        format!(
                            "Repair: invalid `show` arguments ({e}). Expected optional artifact, version, slide, view, point, conversation, or source."
                        ),
                    ));
                }
            }
        };
        let payload_args = serde_json::to_value(&args).unwrap_or_else(|_| json!({}));
        match self.backend.control("show", payload_args).await {
            Ok(payload) => {
                let text = payload
                    .get("text")
                    .and_then(Value::as_str)
                    .or_else(|| payload.get("state").and_then(Value::as_str))
                    .map(str::to_string)
                    .unwrap_or_else(|| {
                        serde_json::to_string_pretty(&payload)
                            .unwrap_or_else(|_| payload.to_string())
                    });
                let mut res = CallToolResult::success(vec![ContentBlock::text(text)]);
                res.structured_content = Some(payload);
                Ok(res)
            }
            Err(err) => Ok(tool_error("CONTROL_SHOW_FAILED", err)),
        }
    }

    async fn handle_wait(&self, arguments: Value) -> Result<CallToolResult, McpError> {
        let args: WaitArgs = match serde_json::from_value(arguments) {
            Ok(a) => a,
            Err(e) => {
                return Ok(tool_error(
                    "INVALID_WAIT_ARGS",
                    format!(
                        "Repair: invalid `wait` arguments ({e}). Expected `for` ('learner'|'turn'|'idle') plus optional `since` and `timeout_s` (<= 120)."
                    ),
                ));
            }
        };
        if !matches!(args.r#for.trim(), "learner" | "turn" | "idle") {
            return Ok(tool_error(
                "INVALID_WAIT_ARGS",
                "Repair: `wait` requires `for` to be 'learner', 'turn', or 'idle'.",
            ));
        }
        let payload_args = serde_json::to_value(&args).unwrap_or_else(|_| json!({}));
        match self.backend.control("wait", payload_args).await {
            Ok(payload) => {
                let text = payload
                    .get("text")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .unwrap_or_else(|| {
                        serde_json::to_string_pretty(&payload)
                            .unwrap_or_else(|_| payload.to_string())
                    });
                let mut res = CallToolResult::success(vec![ContentBlock::text(text)]);
                res.structured_content = Some(payload);
                Ok(res)
            }
            Err(err) => Ok(tool_error("CONTROL_WAIT_FAILED", err)),
        }
    }

    async fn handle_act(&self, arguments: Value) -> Result<CallToolResult, McpError> {
        let args: ActArgs = match serde_json::from_value(arguments) {
            Ok(a) => a,
            Err(e) => {
                return Ok(tool_error(
                    "INVALID_ACT_ARGS",
                    format!(
                        "Repair: invalid `act` arguments ({e}). Expected `do` (click|double|hover|type|key|scroll|drag|drop) and `on` (ref or 'x,y')."
                    ),
                ));
            }
        };
        if args.r#do.trim().is_empty() {
            return Ok(tool_error(
                "INVALID_ACT_ARGS",
                "Repair: `act` requires non-empty `do` (click|double|hover|type|key|scroll|drag|drop).",
            ));
        }
        let payload_args = serde_json::to_value(&args).unwrap_or_else(|_| json!({}));
        match self.backend.control("act", payload_args).await {
            Ok(payload) => {
                let mut text = payload
                    .get("text")
                    .and_then(Value::as_str)
                    .or_else(|| payload.get("state").and_then(Value::as_str))
                    .map(str::to_string)
                    .unwrap_or_else(|| {
                        serde_json::to_string_pretty(&payload)
                            .unwrap_or_else(|_| payload.to_string())
                    });
                self.append_tier2_tail(&mut text).await;
                let mut res = CallToolResult::success(vec![ContentBlock::text(text)]);
                res.structured_content = Some(payload);
                Ok(res)
            }
            Err(err) => Ok(tool_error("CONTROL_ACT_FAILED", err)),
        }
    }

    async fn handle_stage_command(&self, name: &str, arguments: Value) -> CallToolResult {
        let reply = match self.backend.stage_command(name, arguments).await {
            Ok(reply) => reply,
            Err(why) => return tool_error("STAGE_COMMAND_ERROR", why),
        };
        let mut text = reply.to_string();
        self.append_tier2_tail(&mut text).await;
        let blocks = vec![ContentBlock::text(text)];
        let mut res = if reply["ok"] == json!(false) { CallToolResult::error(blocks) } else { CallToolResult::success(blocks) };
        res.structured_content = Some(reply);
        res
    }

    async fn format_express_result(&self, outcome: ExpressOutcome) -> CallToolResult {
        let mut structured = json!({
            "ok": outcome.ok,
            "sheet_id": outcome.sheet_id,
            "rev": outcome.rev,
            "summary": outcome.summary,
            "forms_used": outcome.forms_used,
            "audit_findings": outcome.audit_findings,
        });
        if let Some(gate) = &outcome.waiting_gate {
            structured["waiting_gate"] = json!(gate);
        }
        if !outcome.learner_atoms.is_empty() {
            structured["learner_atoms"] = serde_json::to_value(&outcome.learner_atoms)
                .unwrap_or(Value::Array(Vec::new()));
        }

        let mut text = serde_json::to_string(&structured).unwrap_or_else(|_| "{}".into());
        if !outcome.learner_atoms.is_empty() {
            text.push('\n');
            for atom in &outcome.learner_atoms {
                text.push_str(&format!("{} {}\n", atom.kind, atom.summary));
            }
        }
        self.append_tier2_tail(&mut text).await;

        let mut res = if outcome.ok {
            CallToolResult::success(vec![ContentBlock::text(text)])
        } else {
            CallToolResult::error(vec![ContentBlock::text(text)])
        };
        res.structured_content = Some(structured);
        res
    }

    async fn format_look_result(&self, outcome: LookOutcome) -> CallToolResult {
        let has_filmstrip = outcome.filmstrip_png_b64.is_some();
        let mut text = outcome.text.clone();
        self.append_tier2_tail(&mut text).await;

        let mut blocks = vec![ContentBlock::text(text)];
        if let Some(png_b64) = outcome.filmstrip_png_b64 {
            blocks.push(ContentBlock::image(png_b64, "image/png"));
        }

        let structured = json!({
            "ok": outcome.ok,
            "sheet_id": outcome.sheet_id,
            "rev": outcome.rev,
            "mode": outcome.mode,
            "audit_findings": outcome.audit_findings,
            "has_filmstrip": has_filmstrip,
            "contrast_hint": outcome.contrast_hint,
            "overlap_pairs": outcome.overlap_pairs,
        });

        let mut res = if outcome.ok {
            CallToolResult::success(blocks)
        } else {
            CallToolResult::error(blocks)
        };
        res.structured_content = Some(structured);
        res
    }

    async fn append_tier2_tail(&self, text: &mut String) {
        if !self.attach_tier2_tail {
            return;
        }
        let ctx = self.backend.tier2_context().await;
        if let Some(tail) = ctx.format_tail() {
            if !text.ends_with('\n') {
                text.push('\n');
            }
            text.push('\n');
            text.push_str(&tail);
        }
    }

    async fn flush_resource_notifications(
        &self,
        tool_name: &str,
        result: &CallToolResult,
        ctx: &RequestContext<RoleServer>,
    ) {
        let subscribed: Vec<String> = self
            .subscriptions
            .lock()
            .expect("subscriptions poisoned")
            .iter()
            .cloned()
            .collect();
        if subscribed.is_empty() {
            return;
        }

        let mut candidates = Vec::new();
        if tool_name == "express" || mutates(tool_name) {
            if let Some(sid) = result
                .structured_content
                .as_ref()
                .and_then(|v| v.get("sheet_id"))
                .and_then(Value::as_str)
            {
                candidates.push(format!("didactum://sheet/{sid}/log"));
            }
            candidates.push(SHEET_PREVIEW_URI.to_string());
        } else if tool_name == "record" || tool_name == "make" {
            candidates.push("didactum://study/stats".to_string());
            candidates.push("didactum://study/due-cards".to_string());
            candidates.push("didactum://study/misconceptions".to_string());
            candidates.push("didactum://study/syllabus".to_string());
        }

        for uri in candidates {
            if subscribed.contains(&uri) {
                let _ = ctx
                    .peer
                    .notify_resource_updated(ResourceUpdatedNotificationParam::new(uri))
                    .await;
            }
        }
    }
}

impl ServerHandler for DidactumMcpServer {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(
            ServerCapabilities::builder()
                .enable_tools()
                .enable_resources()
                .enable_resources_subscribe()
                .enable_resources_list_changed()
                .enable_prompts()
                .build(),
        )
        .with_server_info(Implementation::new(
            "didactum-mcp",
            env!("CARGO_PKG_VERSION"),
        ))
        .with_instructions(UNIFIED_INSTRUCTIONS)
    }

    async fn list_tools(
        &self,
        _: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, McpError> {
        Ok(ListToolsResult::with_all_items(self.visible_tools()))
    }

    async fn call_tool(
        &self,
        call: CallToolRequestParams,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, McpError> {
        if let Some(info) = ctx.peer.peer_info() {
            let name = info.client_info.name.trim();
            if !name.is_empty() {
                self.backend.set_client_name(Some(name.to_string()));
            }
        }
        let arguments = call.arguments.map(Value::Object).unwrap_or_default();
        let result = self
            .execute_tool_with_context(&call.name, arguments, Some(&ctx))
            .await?;
        Ok(result.into())
    }

    async fn list_resources(
        &self,
        _: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> Result<ListResourcesResult, McpError> {
        let mut resources = static_resources();
        for sheet_id in self.backend.list_sheet_ids().await {
            resources.push(
                Resource::new(
                    format!("didactum://sheet/{sheet_id}/log"),
                    format!("sheet-{sheet_id}-log"),
                )
                .with_title(format!("Sheet {sheet_id} Log"))
                .with_description("Pre-reveal-safe delta log and text summary for this Living Sheet.")
                .with_mime_type("application/json"),
            );
        }
        Ok(ListResourcesResult::with_all_items(resources))
    }

    async fn list_resource_templates(
        &self,
        _: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> Result<ListResourceTemplatesResult, McpError> {
        Ok(ListResourceTemplatesResult::with_all_items(
            resource_templates(),
        ))
    }

    async fn read_resource(
        &self,
        request: ReadResourceRequestParams,
        _: RequestContext<RoleServer>,
    ) -> Result<ReadResourceResponse, McpError> {
        let uri = request.uri.as_str();

        // 1. `ui://didactum/sheet/preview` (with optional `?id=<sheet_id>`).
        if uri == SHEET_PREVIEW_URI || uri.starts_with(&format!("{SHEET_PREVIEW_URI}?")) {
            let requested_id = uri
                .strip_prefix(&format!("{SHEET_PREVIEW_URI}?"))
                .and_then(|q| q.split('&').find_map(|p| p.strip_prefix("id=")))
                .filter(|s| !s.is_empty());
            let snap = self.backend.sheet_snapshot(requested_id).await;
            let html = render_sheet_preview_html(snap.as_ref());
            let contents = ResourceContents::text(html, request.uri).with_mime_type("text/html");
            return Ok(ReadResourceResult::new(vec![contents]).into());
        }

        // 2. `didactum://sheet/{id}/log`.
        if let Some(rest) = uri.strip_prefix("didactum://sheet/") {
            if let Some(sheet_id) = rest.strip_suffix("/log").filter(|s| !s.is_empty()) {
                let snap = self
                    .backend
                    .sheet_snapshot(Some(sheet_id))
                    .await
                    .ok_or_else(|| {
                        McpError::resource_not_found(format!("sheet '{sheet_id}' not found"), None)
                    })?;
                let json_text = serde_json::to_string_pretty(&snap)
                    .unwrap_or_else(|_| "{}".to_string());
                let contents = ResourceContents::text(json_text, request.uri)
                    .with_mime_type("application/json");
                return Ok(ReadResourceResult::new(vec![contents]).into());
            }
        }

        // 3. `didactum://forms/{id}`.
        if let Some(form_id) = uri.strip_prefix("didactum://forms/").filter(|s| !s.is_empty()) {
            let text = read_form_resource(form_id)
                .map_err(|msg| McpError::resource_not_found(msg, None))?;
            let contents =
                ResourceContents::text(text, request.uri).with_mime_type("text/plain");
            return Ok(ReadResourceResult::new(vec![contents]).into());
        }

        // 4. `didactum://study/{stats,due-cards,misconceptions,syllabus,conversations}`.
        if let Some(view) = study_uri_to_view(uri) {
            let args = ReadArgs {
                view,
                query: None,
                id: None,
                subject: None,
                topic: None,
                due_only: None,
                limit: None,
            };
            let val = self
                .backend
                .read(args)
                .await
                .map_err(|msg| McpError::internal_error(msg, None))?;
            let json_text =
                serde_json::to_string_pretty(&val).unwrap_or_else(|_| val.to_string());
            let contents = ResourceContents::text(json_text, request.uri)
                .with_mime_type("application/json");
            return Ok(ReadResourceResult::new(vec![contents]).into());
        }

        Err(McpError::resource_not_found(
            format!("unknown resource '{uri}'"),
            None,
        ))
    }

    #[allow(deprecated)]
    async fn subscribe(
        &self,
        request: SubscribeRequestParams,
        _: RequestContext<RoleServer>,
    ) -> Result<(), McpError> {
        self.subscriptions
            .lock()
            .expect("subscriptions poisoned")
            .insert(request.uri);
        Ok(())
    }

    #[allow(deprecated)]
    async fn unsubscribe(
        &self,
        request: UnsubscribeRequestParams,
        _: RequestContext<RoleServer>,
    ) -> Result<(), McpError> {
        self.subscriptions
            .lock()
            .expect("subscriptions poisoned")
            .remove(&request.uri);
        Ok(())
    }

    async fn list_prompts(
        &self,
        _: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> Result<ListPromptsResult, McpError> {
        Ok(ListPromptsResult::with_all_items(list_prompts()))
    }

    async fn get_prompt(
        &self,
        request: GetPromptRequestParams,
        _: RequestContext<RoleServer>,
    ) -> Result<GetPromptResponse, McpError> {
        let result = get_prompt(&request.name, request.arguments.as_ref())
            .map_err(|msg| McpError::invalid_params(msg, None))?;
        Ok(result.into())
    }
}

fn tool_error(code: &str, message: impl Into<String>) -> CallToolResult {
    let msg = message.into();
    let payload = json!({
        "ok": false,
        "error": code,
        "message": msg,
    });
    let text = serde_json::to_string(&payload).unwrap_or(msg);
    let mut res = CallToolResult::error(vec![ContentBlock::text(text)]);
    res.structured_content = Some(payload);
    res
}
