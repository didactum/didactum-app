use protocol::constants::limits;
use protocol::locale::{resolve_locale, Locale};
use protocol::types::{ChatMessage, ExplainerKind, ExplainerSummary, ToolCallRecord, TutorStreamEvent};
use serde_json::{json, Value};
use tokio::sync::mpsc;
use tracing::{debug, warn};
use uuid::Uuid;

use crate::client::{
    http_status_of, CancelToken, ChatCompletionMessage, InklingClient, MessageContent, StreamDelta,
    StreamTiming, StreamUsage, ToolDefinition,
};
use crate::error::TutorError;
use crate::media::{AttachmentKind, ProcessedAttachment};
use crate::prompt::build_system_prompt_for_turn_with_registry;
use crate::tools::{
    execute_load_skill_with_registry, parse_create_explainer_args_tallied, parse_create_flashcards_args,
    parse_create_quiz_args, parse_create_slideshow_args_tallied, parse_get_explainer_args,
    parse_link_concepts_args, parse_log_mastery_args, parse_organize_library_args,
    parse_patch_explainer_args_tallied, parse_save_learner_profile_args, parse_search_library_args,
    resolve_slide_patch, slide_patch_target, tutor_tool_definitions, InferenceSample,
    OrganizeLibraryResult, SanitizerTally, TurnFault, TutorHost, TOOL_CREATE_EXPLAINER,
    TOOL_CREATE_FLASHCARDS, TOOL_CREATE_QUIZ, TOOL_CREATE_SLIDESHOW, TOOL_GET_EXPLAINER,
    TOOL_LINK_CONCEPTS, TOOL_LOAD_SKILL, TOOL_LOG_MASTERY, TOOL_ORGANIZE_LIBRARY,
    TOOL_PATCH_EXPLAINER, TOOL_SAVE_LEARNER_PROFILE, TOOL_SEARCH_LIBRARY,
};

const MAX_GET_EXPLAINER_HTML_BYTES: usize = 64 * 1024;

/// Asked once when a reply stops at the token limit with nothing left to run.
const CONTINUE_NOTE: &str =
    "Your reply stopped at the token limit. Continue exactly where you stopped, concisely, and finish. Do not repeat what you already wrote.";
/// Appended to the learner's text when even the continuation hit the limit.
const TRUNCATED_NOTE: &str =
    "\n\n_(This answer hit the length limit and was cut short. Ask me to continue and I will pick up from here.)_";

#[derive(Debug, Clone)]
pub struct TurnRequest {
    pub conversation_id: String,
    pub history: Vec<ChatMessage>,
    pub user_text: String,
    pub attachments: Vec<ProcessedAttachment>,
    pub active_explainer: Option<ExplainerSummary>,
    pub cancel: CancelToken,
}

#[derive(Debug, Clone)]
pub struct TurnOutput {
    pub message_id: String,
    pub content: String,
    pub reasoning: Option<String>,
    pub tool_calls: Vec<ToolCallRecord>,
    pub turns_used: usize,
    pub updated_explainer_ids: Vec<String>,
}

pub struct TutorEngine {
    client: InklingClient,
    max_turns: usize,
    tools: Vec<ToolDefinition>,
}

impl TutorEngine {
    pub fn new(client: InklingClient) -> Self {
        Self {
            client,
            max_turns: limits::MAX_TOOL_TURNS,
            tools: tutor_tool_definitions(),
        }
    }

    pub fn with_max_turns(mut self, max_turns: usize) -> Self {
        self.max_turns = max_turns.max(1);
        self
    }

    pub fn client(&self) -> &InklingClient {
        &self.client
    }

    pub fn tools(&self) -> &[ToolDefinition] {
        &self.tools
    }

    /// Execute one bounded autonomous tutor turn (up to `max_turns` tool-calling rounds),
    /// streaming `TutorStreamEvent`s as tokens and tool executions progress.
    pub async fn run_turn(
        &self,
        req: TurnRequest,
        host: &dyn TutorHost,
        event_tx: &mpsc::UnboundedSender<TutorStreamEvent>,
    ) -> Result<TurnOutput, TutorError> {
        let conv_id = req.conversation_id.clone();

        if req.cancel.is_cancelled() {
            let _ = event_tx.send(TutorStreamEvent::Error {
                conversation_id: conv_id,
                message: TutorError::Cancelled.to_string(),
            });
            return Err(TutorError::Cancelled);
        }

        let outline = match host.list_library_outline().await {
            Ok(o) => o,
            Err(err) => {
                let _ = event_tx.send(TutorStreamEvent::Error {
                    conversation_id: conv_id,
                    message: err.to_string(),
                });
                return Err(err);
            }
        };

        // A host without storage (or a failing read) means "no profile": the prompt copes.
        let profile = match host.get_learner_profile().await {
            Ok(profile) => profile,
            Err(err) => {
                warn!(conversation_id = %conv_id, error = %err, "could not load the learner profile");
                None
            }
        };
        // Quizzes and decks the tools compile speak the learner's language.
        let locale = resolve_locale(profile.as_ref().map_or("", |p| p.language.as_str()));
        // Skills the learner's message calls for join the end of the prompt: no extra round trip.
        let skills = host.skill_registry();
        let system_prompt = build_system_prompt_for_turn_with_registry(
            &outline,
            req.active_explainer.as_ref(),
            profile.as_ref(),
            &req.user_text,
            &skills,
        );
        let mut messages = Vec::with_capacity(req.history.len() + 4);
        messages.push(ChatCompletionMessage::system(system_prompt));

        for msg in &req.history {
            match msg.role.as_str() {
                "user" if !msg.content.trim().is_empty() => {
                    messages.push(ChatCompletionMessage::user_text(msg.content.clone()));
                }
                "assistant" if !msg.content.trim().is_empty() => {
                    messages.push(ChatCompletionMessage::assistant(
                        msg.content.clone(),
                        Vec::new(),
                    ));
                }
                _ => {}
            }
        }

        messages.push(build_user_message(&req.user_text, &req.attachments));

        let mut accumulated_text = String::new();
        let mut accumulated_reasoning = String::new();
        let mut all_tool_records = Vec::new();
        let mut updated_explainer_ids = Vec::new();
        let mut continued_after_length = false;

        for turn in 0..self.max_turns {
            if req.cancel.is_cancelled() {
                let _ = event_tx.send(TutorStreamEvent::Error {
                    conversation_id: conv_id,
                    message: TutorError::Cancelled.to_string(),
                });
                return Err(TutorError::Cancelled);
            }

            debug!(conversation_id = %conv_id, turn = turn + 1, "starting Inkling stream turn");

            let conv_for_cb = conv_id.clone();
            let resp = match self
                .client
                .stream_chat_completion(&messages, &self.tools, &req.cancel, |delta| match delta {
                    StreamDelta::Thinking(chunk) => {
                        let _ = event_tx.send(TutorStreamEvent::ThinkingDelta {
                            conversation_id: conv_for_cb.clone(),
                            delta: chunk,
                        });
                    }
                    StreamDelta::Text(chunk) => {
                        let _ = event_tx.send(TutorStreamEvent::TextDelta {
                            conversation_id: conv_for_cb.clone(),
                            delta: chunk,
                        });
                    }
                })
                .await
            {
                Ok(r) => r,
                Err(err) => {
                    if !matches!(err, TutorError::Cancelled) {
                        host.record_turn_fault(
                            TurnFault::Stream { http_status: http_status_of(&err) },
                            turn,
                        );
                    }
                    let _ = event_tx.send(TutorStreamEvent::Error {
                        conversation_id: conv_id,
                        message: err.to_string(),
                    });
                    return Err(err);
                }
            };

            host.record_inference(InferenceSample {
                usage: resp.usage.clone(),
                timing: resp.timing,
                finish_reason: resp.finish_reason.clone(),
                tool_calls: resp.tool_calls.len(),
            });

            if !resp.reasoning.is_empty() {
                if !accumulated_reasoning.is_empty() {
                    accumulated_reasoning.push('\n');
                }
                accumulated_reasoning.push_str(&resp.reasoning);
            }
            let turn_content = if !resp.tool_calls.is_empty()
                && looks_like_leaked_tool_fragment(&resp.content)
            {
                debug!(
                    conversation_id = %conv_id,
                    turn = turn + 1,
                    dropped_bytes = resp.content.len(),
                    "discarded leaked tool-call fragment from assistant turn text"
                );
                String::new()
            } else {
                resp.content
            };

            if !turn_content.is_empty() {
                if !accumulated_text.is_empty()
                    && !continued_after_length
                    && !accumulated_text.ends_with('\n')
                    && !turn_content.starts_with('\n')
                {
                    accumulated_text.push_str("\n\n");
                }
                accumulated_text.push_str(&turn_content);
            }

            let truncated = resp.finish_reason.as_deref() == Some("length");

            if resp.tool_calls.is_empty() && truncated && !continued_after_length {
                // Cut off mid-answer with nothing to run: ask once for the rest, and the
                // learner sees one continuous reply.
                continued_after_length = true;
                messages.push(ChatCompletionMessage::assistant(turn_content, Vec::new()));
                messages.push(ChatCompletionMessage::user_text(CONTINUE_NOTE.to_string()));
                continue;
            }

            if resp.tool_calls.is_empty() {
                if truncated {
                    accumulated_text.push_str(TRUNCATED_NOTE);
                    let _ = event_tx.send(TutorStreamEvent::TextDelta {
                        conversation_id: conv_id.clone(),
                        delta: TRUNCATED_NOTE.to_string(),
                    });
                }
                let message_id = Uuid::new_v4().to_string();
                let _ = event_tx.send(TutorStreamEvent::Done {
                    conversation_id: conv_id,
                    message_id: message_id.clone(),
                });
                return Ok(TurnOutput {
                    message_id,
                    content: accumulated_text,
                    reasoning: if accumulated_reasoning.is_empty() {
                        None
                    } else {
                        Some(accumulated_reasoning)
                    },
                    tool_calls: all_tool_records,
                    turns_used: turn + 1,
                    updated_explainer_ids,
                });
            }

            messages.push(ChatCompletionMessage::assistant(
                turn_content,
                resp.tool_calls.clone(),
            ));

            for tc in resp.tool_calls {
                if req.cancel.is_cancelled() {
                    let _ = event_tx.send(TutorStreamEvent::Error {
                        conversation_id: conv_id,
                        message: TutorError::Cancelled.to_string(),
                    });
                    return Err(TutorError::Cancelled);
                }

                let tool_name = tc.function.name.trim().to_string();
                let _ = event_tx.send(TutorStreamEvent::ToolStarted {
                    conversation_id: conv_id.clone(),
                    tool_id: tc.id.clone(),
                    name: tool_name.clone(),
                });

                let outcome = match parse_tool_arguments(&tc.function.arguments) {
                    Ok(args_val) => {
                        execute_tool(&tc.id, &tool_name, &args_val, host, locale).await
                    }
                    Err(parse_err) if truncated => {
                        warn!(conversation_id = %conv_id, tool = %tool_name, "tool call cut off by the token limit");
                        let msg = format!(
                            "Your '{tool_name}' call was cut off by the token limit, so its JSON is incomplete ({parse_err}). Nothing was saved. Retry with the same call but a shorter payload: less prose in the HTML, fewer or smaller sections, compact CSS and JS."
                        );
                        tool_error_outcome(&tc.id, &tool_name, &msg)
                    }
                    Err(parse_err) => {
                        host.record_turn_fault(TurnFault::MalformedToolJson, turn);
                        warn!(
                            conversation_id = %conv_id,
                            tool = %tool_name,
                            error = %parse_err,
                            "malformed tool call JSON; returning compact repair guidance"
                        );
                        let compact = json!({
                            "ok": false,
                            "error": format!(
                                "Malformed JSON arguments for tool '{tool_name}': {parse_err}. Please retry with a single valid JSON object matching the schema."
                            )
                        })
                        .to_string();
                        ToolOutcome {
                            compact_json: compact,
                            record: ToolCallRecord {
                                id: tc.id.clone(),
                                name: tool_name.clone(),
                                summary: format!("Invalid JSON arguments ({parse_err}); asked model to self-repair"),
                                explainer_id: None,
                                ok: false,
                            },
                            updated_explainer: None,
                            library_changed: false,
                        }
                    }
                };

                all_tool_records.push(outcome.record.clone());
                let _ = event_tx.send(TutorStreamEvent::ToolFinished {
                    conversation_id: conv_id.clone(),
                    record: outcome.record,
                });

                if let Some((explainer_id, slug, version)) = outcome.updated_explainer {
                    if !updated_explainer_ids.contains(&explainer_id) {
                        updated_explainer_ids.push(explainer_id.clone());
                    }
                    let _ = event_tx.send(TutorStreamEvent::ExplainerUpdated {
                        conversation_id: conv_id.clone(),
                        explainer_id,
                        slug,
                        version,
                    });
                }

                if outcome.library_changed {
                    let _ = event_tx.send(TutorStreamEvent::LibraryChanged {
                        conversation_id: conv_id.clone(),
                    });
                }

                messages.push(ChatCompletionMessage::tool_result(
                    tc.id,
                    tool_name,
                    outcome.compact_json,
                ));
            }
        }

        host.record_turn_fault(TurnFault::MaxTurns, self.max_turns);
        let err = TutorError::MaxTurnsExceeded(self.max_turns);
        let _ = event_tx.send(TutorStreamEvent::Error {
            conversation_id: conv_id,
            message: err.to_string(),
        });
        Err(err)
    }
}

struct ToolOutcome {
    compact_json: String,
    record: ToolCallRecord,
    updated_explainer: Option<(String, String, i64)>,
    library_changed: bool,
}

fn build_user_message(user_text: &str, attachments: &[ProcessedAttachment]) -> ChatCompletionMessage {
    let mut text = user_text.trim().to_string();
    let mut image_uris = Vec::new();

    for att in attachments {
        for uri in &att.image_data_uris {
            image_uris.push(uri.clone());
        }

        let kind_label = match att.kind {
            AttachmentKind::Image => "image",
            AttachmentKind::Pdf => "pdf",
            AttachmentKind::Text => "text",
        };

        if let Some(extracted) = &att.extracted_text {
            if !extracted.trim().is_empty() {
                if !text.is_empty() {
                    text.push_str("\n\n");
                }
                let page_attr = att
                    .page_count
                    .map(|p| format!(" pages=\"{p}\""))
                    .unwrap_or_default();
                text.push_str(&format!(
                    "<attachment filename=\"{}\" kind=\"{kind_label}\"{page_attr}>\n{}\n</attachment>",
                    att.filename,
                    extracted.trim()
                ));
            }
        } else if att.kind == AttachmentKind::Image {
            if !text.is_empty() {
                text.push_str("\n\n");
            }
            text.push_str(&format!(
                "[Attached image: {} ({} bytes)]",
                att.filename, att.byte_size
            ));
        }
    }

    if text.is_empty() && !image_uris.is_empty() {
        text = "Please analyze the attached study material.".to_string();
    }

    ChatCompletionMessage::user_multimodal(text, &image_uris)
}

fn parse_tool_arguments(raw: &str) -> Result<Value, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(Value::Object(serde_json::Map::new()));
    }

    let first_try = serde_json::from_str::<Value>(trimmed);
    let parsed = match first_try {
        Ok(val) => val,
        Err(first_err) => {
            if let Some(unfenced) = strip_json_code_fence(trimmed) {
                serde_json::from_str::<Value>(unfenced)
                    .map_err(|_| first_err.to_string())?
            } else {
                return Err(first_err.to_string());
            }
        }
    };

    if !parsed.is_object() {
        return Err("tool arguments must be a JSON object".to_string());
    }
    Ok(parsed)
}

fn strip_json_code_fence(input: &str) -> Option<&str> {
    let rest = input.strip_prefix("```")?;
    let after_lang = rest.find('\n').map(|idx| &rest[idx + 1..])?;
    let body = after_lang.trim_end().strip_suffix("```")?;
    Some(body.trim())
}

/// Run a parse that sanitizes model HTML, and hand the host what the sanitizer did.
fn tallied<T>(host: &dyn TutorHost, parse: impl FnOnce(&mut Option<SanitizerTally>) -> T) -> T {
    let mut tally = None;
    let parsed = parse(&mut tally);
    if let Some(tally) = tally {
        host.record_sanitizer(tally);
    }
    parsed
}

async fn execute_tool(
    tool_id: &str,
    tool_name: &str,
    args: &Value,
    host: &dyn TutorHost,
    locale: Locale,
) -> ToolOutcome {
    match tool_name {
        TOOL_CREATE_EXPLAINER => match tallied(host, |t| parse_create_explainer_args_tallied(args, t)) {
            Ok((req, warnings)) => match host.create_explainer(req).await {
                Ok(res) => ToolOutcome {
                    compact_json: json!({
                        "ok": true,
                        "explainerId": res.explainer_id,
                        "slug": res.slug,
                        "title": res.title,
                        "version": res.version,
                        "subject": res.subject_name,
                        "topic": res.topic_name,
                        "sanitizerWarnings": warnings,
                    })
                    .to_string(),
                    record: ToolCallRecord {
                        id: tool_id.to_string(),
                        name: tool_name.to_string(),
                        summary: format!("Created explainer \"{}\" (v{})", res.title, res.version),
                        explainer_id: Some(res.explainer_id.clone()),
                        ok: true,
                    },
                    updated_explainer: Some((res.explainer_id, res.slug, res.version)),
                    library_changed: true,
                },
                Err(err) => tool_error_outcome(tool_id, tool_name, &err.to_string()),
            },
            Err(msg) => tool_error_outcome(tool_id, tool_name, &msg),
        },
        TOOL_PATCH_EXPLAINER => {
            // A slide-level patch splices one <didactum-slide> into the saved deck first.
            let spliced;
            let args = match slide_patch_target(args) {
                Some(id) => match host.get_explainer(&id).await {
                    Ok(current) => match resolve_slide_patch(args, &current.html) {
                        Ok(resolved) => {
                            spliced = resolved;
                            &spliced
                        }
                        Err(msg) => return tool_error_outcome(tool_id, tool_name, &msg),
                    },
                    Err(err) => return tool_error_outcome(tool_id, tool_name, &err.to_string()),
                },
                None => args,
            };
            match tallied(host, |t| parse_patch_explainer_args_tallied(args, t)) {
                Ok((req, warnings)) => match host.patch_explainer(req).await {
                    Ok(res) => ToolOutcome {
                        compact_json: json!({
                            "ok": true,
                            "explainerId": res.explainer_id,
                            "slug": res.slug,
                            "title": res.title,
                            "version": res.version,
                            "sanitizerWarnings": warnings,
                        })
                        .to_string(),
                        record: ToolCallRecord {
                            id: tool_id.to_string(),
                            name: tool_name.to_string(),
                            summary: format!("Updated explainer \"{}\" to v{}", res.title, res.version),
                            explainer_id: Some(res.explainer_id.clone()),
                            ok: true,
                        },
                        updated_explainer: Some((res.explainer_id, res.slug, res.version)),
                        library_changed: true,
                    },
                    Err(err) => tool_error_outcome(tool_id, tool_name, &err.to_string()),
                },
                Err(msg) => tool_error_outcome(tool_id, tool_name, &msg),
            }
        }
        TOOL_CREATE_SLIDESHOW => match tallied(host, |t| parse_create_slideshow_args_tallied(args, locale, t)) {
            Ok(build) => match host.create_explainer(build.request).await {
                Ok(res) => {
                    let count = build.slide_ids.len();
                    ToolOutcome {
                        compact_json: json!({
                            "ok": true,
                            "explainerId": res.explainer_id,
                            "slug": res.slug,
                            "title": res.title,
                            "version": res.version,
                            "subject": res.subject_name,
                            "topic": res.topic_name,
                            "slideIds": build.slide_ids,
                            "sanitizerWarnings": build.warnings,
                        })
                        .to_string(),
                        record: ToolCallRecord {
                            id: tool_id.to_string(),
                            name: tool_name.to_string(),
                            summary: format!("Created slideshow \"{}\" ({count} slides)", res.title),
                            explainer_id: Some(res.explainer_id.clone()),
                            ok: true,
                        },
                        updated_explainer: Some((res.explainer_id, res.slug, res.version)),
                        library_changed: true,
                    }
                }
                Err(err) => tool_error_outcome(tool_id, tool_name, &err.to_string()),
            },
            Err(msg) => tool_error_outcome(tool_id, tool_name, &msg),
        },
        TOOL_LOAD_SKILL => {
            let skills = host.skill_registry();
            match execute_load_skill_with_registry(args, &skills) {
                Ok(result) => {
                    let summary = match result.get("skill").and_then(Value::as_str) {
                        Some(id) => format!("Loaded skill \"{id}\""),
                        None => "Listed skills".to_string(),
                    };
                    ToolOutcome {
                        compact_json: result.to_string(),
                        record: ToolCallRecord {
                            id: tool_id.to_string(),
                            name: tool_name.to_string(),
                            summary,
                            explainer_id: None,
                            ok: true,
                        },
                        updated_explainer: None,
                        library_changed: false,
                    }
                }
                Err(msg) => tool_error_outcome(tool_id, tool_name, &msg),
            }
        }
        TOOL_CREATE_QUIZ => match parse_create_quiz_args(args, locale) {
            Ok(req) => {
                let q_count = req.questions.len();
                match host.create_quiz(req).await {
                    Ok(res) => ToolOutcome {
                        compact_json: json!({
                            "ok": true,
                            "explainerId": res.explainer_id,
                            "slug": res.slug,
                            "title": res.title,
                            "version": res.version,
                            "questionCount": q_count,
                        })
                        .to_string(),
                        record: ToolCallRecord {
                            id: tool_id.to_string(),
                            name: tool_name.to_string(),
                            summary: format!(
                                "Created quiz \"{}\" ({q_count} questions)",
                                res.title
                            ),
                            explainer_id: Some(res.explainer_id.clone()),
                            ok: true,
                        },
                        updated_explainer: Some((res.explainer_id, res.slug, res.version)),
                        library_changed: true,
                    },
                    Err(err) => tool_error_outcome(tool_id, tool_name, &err.to_string()),
                }
            }
            Err(msg) => tool_error_outcome(tool_id, tool_name, &msg),
        },
        TOOL_CREATE_FLASHCARDS => match parse_create_flashcards_args(args, locale) {
            Ok(req) => match host.create_flashcards(req).await {
                Ok(res) => {
                    let count = res.card_ids.len();
                    let updated = if res.deck_created {
                        res.slug.clone().map(|slug| {
                            (
                                res.explainer_id.clone(),
                                slug,
                                res.version.unwrap_or(1),
                            )
                        })
                    } else {
                        None
                    };
                    ToolOutcome {
                        compact_json: json!({
                            "ok": true,
                            "explainerId": res.explainer_id,
                            "slug": res.slug,
                            "version": res.version,
                            "cardCount": count,
                            "deckCreated": res.deck_created,
                        })
                        .to_string(),
                        record: ToolCallRecord {
                            id: tool_id.to_string(),
                            name: tool_name.to_string(),
                            summary: format!("Created {count} SM-2 flashcards"),
                            explainer_id: Some(res.explainer_id),
                            ok: true,
                        },
                        updated_explainer: updated,
                        library_changed: true,
                    }
                }
                Err(err) => tool_error_outcome(tool_id, tool_name, &err.to_string()),
            },
            Err(msg) => tool_error_outcome(tool_id, tool_name, &msg),
        },
        TOOL_ORGANIZE_LIBRARY => match parse_organize_library_args(args) {
            Ok(req) => {
                let requested_kind = req.kind;
                let requested_title = req.title.clone();
                match host.organize_library(req).await {
                    Ok(res) => {
                        let (summary, explainer_id, library_changed) =
                            summarize_organize_library_result(
                                &res,
                                requested_kind,
                                requested_title.as_deref(),
                            );
                        let mut payload = serde_json::to_value(&res).unwrap_or_else(|_| json!({}));
                        if let Some(obj) = payload.as_object_mut() {
                            obj.insert("ok".to_string(), Value::Bool(true));
                        }
                        ToolOutcome {
                            compact_json: payload.to_string(),
                            record: ToolCallRecord {
                                id: tool_id.to_string(),
                                name: tool_name.to_string(),
                                summary,
                                explainer_id,
                                ok: true,
                            },
                            updated_explainer: None,
                            library_changed,
                        }
                    }
                    Err(err) => tool_error_outcome(tool_id, tool_name, &err.to_string()),
                }
            }
            Err(msg) => tool_error_outcome(tool_id, tool_name, &msg),
        },
        TOOL_LINK_CONCEPTS => match parse_link_concepts_args(args) {
            Ok(req) => match host.link_concepts(req).await {
                Ok(res) => ToolOutcome {
                    compact_json: json!({
                        "ok": true,
                        "sourceId": res.source_id,
                        "targetId": res.target_id,
                        "relation": res.relation.as_str(),
                    })
                    .to_string(),
                    record: ToolCallRecord {
                        id: tool_id.to_string(),
                        name: tool_name.to_string(),
                        summary: format!(
                            "Linked {} --[{}]--> {}",
                            res.source_id,
                            res.relation.as_str(),
                            res.target_id
                        ),
                        explainer_id: Some(res.source_id),
                        ok: true,
                    },
                    updated_explainer: None,
                    library_changed: true,
                },
                Err(err) => tool_error_outcome(tool_id, tool_name, &err.to_string()),
            },
            Err(msg) => tool_error_outcome(tool_id, tool_name, &msg),
        },
        TOOL_SEARCH_LIBRARY => match parse_search_library_args(args) {
            Ok(query) => match host.search_library(query).await {
                Ok(hits) => {
                    let count = hits.len();
                    let compact_hits: Vec<Value> = hits
                        .into_iter()
                        .take(15)
                        .map(|h| {
                            json!({
                                "type": h.hit_type,
                                "id": h.id,
                                "explainerId": h.explainer_id,
                                "slug": h.slug,
                                "title": h.title,
                                "snippet": h.snippet,
                                "subject": h.subject_name,
                                "topic": h.topic_name,
                                "mastery": h.mastery_score,
                            })
                        })
                        .collect();
                    ToolOutcome {
                        compact_json: json!({
                            "ok": true,
                            "count": count,
                            "hits": compact_hits,
                        })
                        .to_string(),
                        record: ToolCallRecord {
                            id: tool_id.to_string(),
                            name: tool_name.to_string(),
                            summary: format!("Found {count} library result(s)"),
                            explainer_id: None,
                            ok: true,
                        },
                        updated_explainer: None,
                        library_changed: false,
                    }
                }
                Err(err) => tool_error_outcome(tool_id, tool_name, &err.to_string()),
            },
            Err(msg) => tool_error_outcome(tool_id, tool_name, &msg),
        },
        TOOL_GET_EXPLAINER => match parse_get_explainer_args(args) {
            Ok(id) => match host.get_explainer(&id).await {
                Ok(read_res) => {
                    let html = truncate_utf8(&read_res.html, MAX_GET_EXPLAINER_HTML_BYTES);
                    let links: Vec<Value> = read_res
                        .detail
                        .links
                        .iter()
                        .map(|l| {
                            json!({
                                "targetId": l.target_id,
                                "targetTitle": l.target_title,
                                "relation": l.relation.as_str(),
                            })
                        })
                        .collect();
                    ToolOutcome {
                        compact_json: json!({
                            "ok": true,
                            "explainerId": read_res.detail.summary.id,
                            "slug": read_res.detail.summary.slug,
                            "title": read_res.detail.summary.title,
                            "kind": read_res.detail.summary.kind.as_str(),
                            "difficulty": read_res.detail.summary.difficulty.as_str(),
                            "summary": read_res.detail.summary.summary,
                            "subject": read_res.detail.summary.subject_name,
                            "topic": read_res.detail.summary.topic_name,
                            "tags": read_res.detail.summary.tags,
                            "version": read_res.detail.summary.current_version,
                            "mastery": read_res.detail.summary.mastery_score,
                            "flashcardCount": read_res.detail.flashcards.len(),
                            "links": links,
                            "html": html,
                        })
                        .to_string(),
                        record: ToolCallRecord {
                            id: tool_id.to_string(),
                            name: tool_name.to_string(),
                            summary: format!(
                                "Inspected explainer \"{}\" (v{})",
                                read_res.detail.summary.title,
                                read_res.detail.summary.current_version
                            ),
                            explainer_id: Some(read_res.detail.summary.id),
                            ok: true,
                        },
                        updated_explainer: None,
                        library_changed: false,
                    }
                }
                Err(err) => tool_error_outcome(tool_id, tool_name, &err.to_string()),
            },
            Err(msg) => tool_error_outcome(tool_id, tool_name, &msg),
        },
        TOOL_SAVE_LEARNER_PROFILE => match parse_save_learner_profile_args(args) {
            Ok(req) => match host.save_learner_profile(req).await {
                Ok(profile) => ToolOutcome {
                    compact_json: json!({
                        "ok": true,
                        "profile": {
                            "who": profile.who,
                            "location": profile.location,
                            "useCase": profile.use_case,
                            "level": profile.level,
                            "answerLength": profile.answer_length,
                            "sources": profile.sources,
                            "hates": profile.hates,
                            "risk": profile.risk,
                            "language": profile.language,
                        },
                    })
                    .to_string(),
                    record: ToolCallRecord {
                        id: tool_id.to_string(),
                        name: tool_name.to_string(),
                        summary: format!("Saved learner profile ({}, {})", profile.who, profile.location),
                        explainer_id: None,
                        ok: true,
                    },
                    updated_explainer: None,
                    library_changed: false,
                },
                Err(err) => tool_error_outcome(tool_id, tool_name, &err),
            },
            Err(msg) => tool_error_outcome(tool_id, tool_name, &msg),
        },
        TOOL_LOG_MASTERY => match parse_log_mastery_args(args) {
            Ok(req) => match host.log_mastery(req).await {
                Ok(res) => ToolOutcome {
                    compact_json: json!({
                        "ok": true,
                        "explainerId": res.explainer_id,
                        "masteryScore": res.mastery_score,
                    })
                    .to_string(),
                    record: ToolCallRecord {
                        id: tool_id.to_string(),
                        name: tool_name.to_string(),
                        summary: format!(
                            "Logged mastery {:.0}%",
                            res.mastery_score * 100.0
                        ),
                        explainer_id: Some(res.explainer_id),
                        ok: true,
                    },
                    updated_explainer: None,
                    library_changed: true,
                },
                Err(err) => tool_error_outcome(tool_id, tool_name, &err.to_string()),
            },
            Err(msg) => tool_error_outcome(tool_id, tool_name, &msg),
        },
        unknown => tool_error_outcome(
            tool_id,
            tool_name,
            &format!("unknown tool '{unknown}'; choose one of the declared Didactum tools"),
        ),
    }
}

fn plural<'a>(count: usize, singular: &'a str, plural: &'a str) -> &'a str {
    if count == 1 {
        singular
    } else {
        plural
    }
}

fn summarize_organize_library_result(
    res: &OrganizeLibraryResult,
    requested_kind: Option<ExplainerKind>,
    requested_title: Option<&str>,
) -> (String, Option<String>, bool) {
    match res {
        OrganizeLibraryResult::List { subjects, items } => (
            format!(
                "Listed {} {} and {} {}",
                subjects.len(),
                plural(subjects.len(), "subject", "subjects"),
                items.len(),
                plural(items.len(), "item", "items")
            ),
            None,
            false,
        ),
        OrganizeLibraryResult::UpdateItem {
            explainer_id,
            title,
            kind,
            subject_name,
            topic_name,
            ..
        } => {
            let summary = if requested_kind.is_some() {
                format!("Reclassified '{}' as {}", title, kind.as_str())
            } else if requested_title.is_some() {
                format!("Renamed '{}' ({}/{})", title, subject_name.as_deref().unwrap_or("Unfiled"), topic_name.as_deref().unwrap_or("General"))
            } else {
                format!(
                    "Organized '{}' into {}/{}",
                    title,
                    subject_name.as_deref().unwrap_or("Unfiled"),
                    topic_name.as_deref().unwrap_or("General")
                )
            };
            (summary, Some(explainer_id.clone()), true)
        }
        OrganizeLibraryResult::DeleteItem {
            deleted_id,
            deleted_title,
        } => (
            format!("Deleted '{deleted_title}'"),
            Some(deleted_id.clone()),
            true,
        ),
        OrganizeLibraryResult::CreateSubject {
            subject_name,
            topic_name,
            ..
        } => {
            let summary = match topic_name {
                Some(topic) => format!("Created subject '{subject_name}' / '{topic}'"),
                None => format!("Created subject '{subject_name}'"),
            };
            (summary, None, true)
        }
        OrganizeLibraryResult::RenameSubject { old_name, name, .. } => (
            format!("Renamed subject '{old_name}' -> '{name}'"),
            None,
            true,
        ),
        OrganizeLibraryResult::DeleteSubject { name, .. } => {
            (format!("Deleted subject '{name}'"), None, true)
        }
        OrganizeLibraryResult::RenameTopic {
            subject_name,
            old_name,
            name,
            ..
        } => (
            format!("Renamed topic '{old_name}' -> '{name}' in '{subject_name}'"),
            None,
            true,
        ),
        OrganizeLibraryResult::DeleteTopic {
            subject_name, name, ..
        } => (
            format!("Deleted topic '{name}' from '{subject_name}'"),
            None,
            true,
        ),
    }
}

fn tool_error_outcome(tool_id: &str, tool_name: &str, error_msg: &str) -> ToolOutcome {
    ToolOutcome {
        compact_json: json!({
            "ok": false,
            "error": error_msg,
        })
        .to_string(),
        record: ToolCallRecord {
            id: tool_id.to_string(),
            name: tool_name.to_string(),
            summary: format!("Tool error: {error_msg}"),
            explainer_id: None,
            ok: false,
        },
        updated_explainer: None,
        library_changed: false,
    }
}

fn truncate_utf8(input: &str, max_bytes: usize) -> String {
    if input.len() <= max_bytes {
        return input.to_string();
    }
    let mut end = max_bytes;
    while end > 0 && !input.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}<!-- truncated at {} bytes -->", &input[..end], end)
}

/// Detects leaked raw tool-call JSON / XML fragments that some local reasoning models (such as
/// Qwen4) emit inside `delta.content` on the same turn as structured `tool_calls`. Only invoked
/// when `resp.tool_calls` is non-empty, so ordinary final answers teaching JSON or code are
/// never filtered.
fn looks_like_leaked_tool_fragment(text: &str) -> bool {
    let t = text.trim();
    if t.is_empty() {
        return true;
    }
    if t.contains("<tool_call")
        || t.contains("</tool_call")
        || t.contains("<function=")
        || t.contains("</function>")
    {
        return true;
    }
    if t.ends_with("}]") || t.ends_with("\"}") || t.ends_with("}}") || t.ends_with("]}") {
        return true;
    }
    if (t.starts_with('{') || t.starts_with('[')) && t.contains("\":") {
        return true;
    }
    if t.contains("\", \"") && t.contains("\":") {
        return true;
    }
    false
}

/// Result returned by an external text-streaming engine (such as contained `agy` or `claude`) to
/// [`run_external_turn`].
#[derive(Debug, Clone, Default)]
pub struct ExternalTurnResult {
    pub usage: Option<StreamUsage>,
    pub timing: StreamTiming,
}

/// Live stream chunk emitted by an external CLI provider during
/// [`run_external_turn_with_callbacks`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExternalDelta {
    Text(String),
    Thinking(String),
}

const EXTERNAL_EXPLAINER_PROTOCOL_NOTE: &str = "\n\n## Text-Only Kiosk Mode Output Protocol\n\
You are running inside Didactum's Kiosk-safe text-only tutor runtime with NO host tools. \
NEVER call any host, shell, file, browser, or MCP tools.\n\
Answer directly in clear Markdown. Whenever you want to create and file an interactive lesson \
or explainer in the learner's library, include a JSON object inside `<explainer_json>...</explainer_json>` \
tags matching the `create_explainer` schema (`title`, `kind`, `difficulty`, `summary`, `subject`, `topic`, `tags`, `html`). \
Do not wrap `<explainer_json>` inside a code fence; Didactum will extract and render it on the canvas automatically.";

const EXPLAINER_OPEN_TAG: &str = "<explainer_json>";
const EXPLAINER_CLOSE_TAG: &str = "</explainer_json>";

/// Streaming filter that passes visible tutor prose straight through while capturing
/// `<explainer_json>...</explainer_json>` blocks without leaking raw JSON into chat bubbles.
#[derive(Debug, Default)]
pub struct ExplainerTagFilter {
    pending: String,
    in_block: bool,
    current_block: String,
    blocks: Vec<String>,
    visible: String,
}

impl ExplainerTagFilter {
    pub fn new() -> Self {
        Self::default()
    }

    /// Feeds the next streamed text chunk and invokes `emit` with any newly confirmed visible text.
    pub fn push(&mut self, chunk: &str, mut emit: impl FnMut(String)) {
        if chunk.is_empty() {
            return;
        }
        self.pending.push_str(chunk);

        loop {
            if !self.in_block {
                if let Some(idx) = self.pending.find(EXPLAINER_OPEN_TAG) {
                    if idx > 0 {
                        let visible_part = self.pending[..idx].to_string();
                        self.visible.push_str(&visible_part);
                        emit(visible_part);
                    }
                    self.pending.drain(..idx + EXPLAINER_OPEN_TAG.len());
                    self.in_block = true;
                    self.current_block.clear();
                    continue;
                }
                let keep = trailing_tag_prefix_len(&self.pending, EXPLAINER_OPEN_TAG);
                let flush_len = self.pending.len().saturating_sub(keep);
                if flush_len > 0 {
                    let visible_part = self.pending[..flush_len].to_string();
                    self.pending.drain(..flush_len);
                    self.visible.push_str(&visible_part);
                    emit(visible_part);
                }
                break;
            } else {
                if let Some(idx) = self.pending.find(EXPLAINER_CLOSE_TAG) {
                    self.current_block.push_str(&self.pending[..idx]);
                    let completed = std::mem::take(&mut self.current_block);
                    if !completed.trim().is_empty() {
                        self.blocks.push(completed);
                    }
                    self.pending.drain(..idx + EXPLAINER_CLOSE_TAG.len());
                    self.in_block = false;
                    continue;
                }
                let keep = trailing_tag_prefix_len(&self.pending, EXPLAINER_CLOSE_TAG);
                let consume_len = self.pending.len().saturating_sub(keep);
                if consume_len > 0 {
                    self.current_block.push_str(&self.pending[..consume_len]);
                    self.pending.drain(..consume_len);
                }
                break;
            }
        }
    }

    /// Flushes any trailing buffered visible text once the stream completes.
    pub fn finish(mut self, mut emit: impl FnMut(String)) -> (String, Vec<String>) {
        if !self.in_block && !self.pending.is_empty() {
            let tail = std::mem::take(&mut self.pending);
            self.visible.push_str(&tail);
            emit(tail);
        }
        (self.visible, self.blocks)
    }
}

fn trailing_tag_prefix_len(text: &str, tag: &str) -> usize {
    let max_check = text.len().min(tag.len().saturating_sub(1));
    for len in (1..=max_check).rev() {
        let start = text.len() - len;
        if text.is_char_boundary(start) && tag.starts_with(&text[start..]) {
            return len;
        }
    }
    0
}

fn build_external_prompt_parts(
    system_prompt: &str,
    history: &[ChatMessage],
    user_text: &str,
    attachments: &[ProcessedAttachment],
) -> (String, String) {
    let mut system_out = String::with_capacity(system_prompt.len() + 512);
    system_out.push_str(system_prompt);
    system_out.push_str(EXTERNAL_EXPLAINER_PROTOCOL_NOTE);

    let mut user_out = String::with_capacity(1024);

    let history_items: Vec<&ChatMessage> = history
        .iter()
        .filter(|m| matches!(m.role.as_str(), "user" | "assistant") && !m.content.trim().is_empty())
        .collect();

    if !history_items.is_empty() {
        user_out.push_str("\n\n## Conversation History\n");
        for msg in history_items {
            let role_label = if msg.role == "user" { "Learner" } else { "Tutor" };
            user_out.push_str(role_label);
            user_out.push_str(": ");
            user_out.push_str(msg.content.trim());
            user_out.push_str("\n\n");
        }
    }

    let user_msg = build_user_message(user_text, attachments);
    let user_body = match user_msg.content {
        Some(MessageContent::Text(t)) => t,
        Some(MessageContent::Parts(parts)) => parts
            .into_iter()
            .filter_map(|p| match p {
                crate::client::ContentPart::Text { text } => Some(text),
                crate::client::ContentPart::ImageUrl { .. } => None,
            })
            .collect::<Vec<_>>()
            .join("\n\n"),
        None => String::new(),
    };

    user_out.push_str("\n\n## Current Learner Message\n");
    user_out.push_str(user_body.trim());
    (system_out, user_out)
}

/// Executes a tutor turn through an external text-streaming generator (such as Kiosk-safe `agy`),
/// reusing Didactum's syllabus outline, learner profile, locale, streaming `TutorStreamEvent`s,
/// `<explainer_json>` extraction + canonical syllabus snapping, and inference telemetry.
pub async fn run_external_turn<F, Fut>(
    req: TurnRequest,
    host: &dyn TutorHost,
    event_tx: &mpsc::UnboundedSender<TutorStreamEvent>,
    generate: F,
) -> Result<TurnOutput, TutorError>
where
    F: FnOnce(String, Box<dyn FnMut(String) + Send>) -> Fut,
    Fut: std::future::Future<Output = Result<ExternalTurnResult, TutorError>>,
{
    run_external_turn_with_system(req, host, event_tx, move |system_prompt, user_prompt, on_delta| {
        let combined = format!("{system_prompt}{user_prompt}");
        generate(combined, on_delta)
    })
    .await
}

/// Variant of [`run_external_turn`] that passes the tutor system prompt and user conversation
/// prompt separately for CLIs that accept `--system-prompt` (such as Claude Code).
pub async fn run_external_turn_with_system<F, Fut>(
    req: TurnRequest,
    host: &dyn TutorHost,
    event_tx: &mpsc::UnboundedSender<TutorStreamEvent>,
    generate: F,
) -> Result<TurnOutput, TutorError>
where
    F: FnOnce(String, String, Box<dyn FnMut(String) + Send>) -> Fut,
    Fut: std::future::Future<Output = Result<ExternalTurnResult, TutorError>>,
{
    run_external_turn_with_callbacks(
        req,
        host,
        event_tx,
        move |system_part, user_part, mut on_event| {
            let text_only: Box<dyn FnMut(String) + Send> = Box::new(move |chunk| {
                on_event(ExternalDelta::Text(chunk));
            });
            generate(system_part, user_part, text_only)
        },
    )
    .await
}

/// Executes a tutor turn through an external CLI provider that can stream BOTH live reasoning
/// (`ExternalDelta::Thinking`) and visible prose (`ExternalDelta::Text`), persisting accumulated
/// reasoning into [`TurnOutput::reasoning`] alongside extracted `<explainer_json>` artifacts.
pub async fn run_external_turn_with_callbacks<F, Fut>(
    req: TurnRequest,
    host: &dyn TutorHost,
    event_tx: &mpsc::UnboundedSender<TutorStreamEvent>,
    generate: F,
) -> Result<TurnOutput, TutorError>
where
    F: FnOnce(String, String, Box<dyn FnMut(ExternalDelta) + Send>) -> Fut,
    Fut: std::future::Future<Output = Result<ExternalTurnResult, TutorError>>,
{
    let conv_id = req.conversation_id.clone();

    if req.cancel.is_cancelled() {
        let _ = event_tx.send(TutorStreamEvent::Error {
            conversation_id: conv_id,
            message: TutorError::Cancelled.to_string(),
        });
        return Err(TutorError::Cancelled);
    }

    let outline = match host.list_library_outline().await {
        Ok(o) => o,
        Err(err) => {
            let _ = event_tx.send(TutorStreamEvent::Error {
                conversation_id: conv_id,
                message: err.to_string(),
            });
            return Err(err);
        }
    };

    let profile = match host.get_learner_profile().await {
        Ok(profile) => profile,
        Err(err) => {
            warn!(conversation_id = %conv_id, error = %err, "could not load the learner profile");
            None
        }
    };
    let locale = resolve_locale(profile.as_ref().map_or("", |p| p.language.as_str()));
    let skills = host.skill_registry();
    let system_prompt = build_system_prompt_for_turn_with_registry(
        &outline,
        req.active_explainer.as_ref(),
        profile.as_ref(),
        &req.user_text,
        &skills,
    );
    let (system_part, user_part) =
        build_external_prompt_parts(&system_prompt, &req.history, &req.user_text, &req.attachments);

    let filter = std::sync::Arc::new(std::sync::Mutex::new(ExplainerTagFilter::new()));
    let filter_cb = std::sync::Arc::clone(&filter);
    let reasoning = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
    let reasoning_cb = std::sync::Arc::clone(&reasoning);
    let tx_cb = event_tx.clone();
    let conv_cb = conv_id.clone();

    let on_event: Box<dyn FnMut(ExternalDelta) + Send> = Box::new(move |ev: ExternalDelta| match ev {
        ExternalDelta::Text(chunk) => {
            if let Ok(mut guard) = filter_cb.lock() {
                guard.push(&chunk, |visible| {
                    let _ = tx_cb.send(TutorStreamEvent::TextDelta {
                        conversation_id: conv_cb.clone(),
                        delta: visible,
                    });
                });
            }
        }
        ExternalDelta::Thinking(chunk) => {
            if chunk.is_empty() {
                return;
            }
            if let Ok(mut guard) = reasoning_cb.lock() {
                guard.push_str(&chunk);
            }
            let _ = tx_cb.send(TutorStreamEvent::ThinkingDelta {
                conversation_id: conv_cb.clone(),
                delta: chunk,
            });
        }
    });

    let ext_result = match generate(system_part, user_part, on_event).await {
        Ok(res) => res,
        Err(err) => {
            if !matches!(err, TutorError::Cancelled) {
                host.record_turn_fault(TurnFault::Stream { http_status: None }, 0);
            }
            let _ = event_tx.send(TutorStreamEvent::Error {
                conversation_id: conv_id,
                message: err.to_string(),
            });
            return Err(err);
        }
    };

    let (visible_text, explainer_blocks) = {
        let taken = match filter.lock() {
            Ok(mut guard) => std::mem::take(&mut *guard),
            Err(poisoned) => std::mem::take(&mut *poisoned.into_inner()),
        };
        let tx_flush = event_tx.clone();
        let conv_flush = conv_id.clone();
        taken.finish(|tail| {
            let _ = tx_flush.send(TutorStreamEvent::TextDelta {
                conversation_id: conv_flush.clone(),
                delta: tail,
            });
        })
    };

    let accumulated_reasoning = match reasoning.lock() {
        Ok(mut guard) => std::mem::take(&mut *guard),
        Err(poisoned) => std::mem::take(&mut *poisoned.into_inner()),
    };

    let mut all_tool_records = Vec::new();
    let mut updated_explainer_ids = Vec::new();

    for (idx, raw_block) in explainer_blocks.iter().enumerate() {
        let tool_id = format!("ext-explainer-{}", idx + 1);
        let _ = event_tx.send(TutorStreamEvent::ToolStarted {
            conversation_id: conv_id.clone(),
            tool_id: tool_id.clone(),
            name: TOOL_CREATE_EXPLAINER.to_string(),
        });

        let outcome = match parse_tool_arguments(raw_block) {
            Ok(args_val) => {
                execute_tool(&tool_id, TOOL_CREATE_EXPLAINER, &args_val, host, locale).await
            }
            Err(parse_err) => {
                host.record_turn_fault(TurnFault::MalformedToolJson, 0);
                tool_error_outcome(
                    &tool_id,
                    TOOL_CREATE_EXPLAINER,
                    &format!("Malformed explainer JSON: {parse_err}"),
                )
            }
        };

        all_tool_records.push(outcome.record.clone());
        let _ = event_tx.send(TutorStreamEvent::ToolFinished {
            conversation_id: conv_id.clone(),
            record: outcome.record,
        });

        if let Some((explainer_id, slug, version)) = outcome.updated_explainer {
            if !updated_explainer_ids.contains(&explainer_id) {
                updated_explainer_ids.push(explainer_id.clone());
            }
            let _ = event_tx.send(TutorStreamEvent::ExplainerUpdated {
                conversation_id: conv_id.clone(),
                explainer_id,
                slug,
                version,
            });
        }
        if outcome.library_changed {
            let _ = event_tx.send(TutorStreamEvent::LibraryChanged {
                conversation_id: conv_id.clone(),
            });
        }
    }

    host.record_inference(InferenceSample {
        usage: ext_result.usage,
        timing: ext_result.timing,
        finish_reason: Some("stop".to_string()),
        tool_calls: all_tool_records.len(),
    });

    let message_id = Uuid::new_v4().to_string();
    let _ = event_tx.send(TutorStreamEvent::Done {
        conversation_id: conv_id,
        message_id: message_id.clone(),
    });

    Ok(TurnOutput {
        message_id,
        content: visible_text.trim().to_string(),
        reasoning: if accumulated_reasoning.is_empty() {
            None
        } else {
            Some(accumulated_reasoning)
        },
        tool_calls: all_tool_records,
        turns_used: 1,
        updated_explainer_ids,
    })
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    use protocol::types::{SearchHit, SearchQuery};

    use super::*;
    use crate::client::InklingClientConfig;
    use crate::tools::*;

    /// Answers each request with the next `(content, finish_reason)`; returns the base URL and
    /// every request body seen.
    async fn serve(script: Vec<(&'static str, &'static str)>) -> (String, Arc<Mutex<Vec<String>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&seen);
        tokio::spawn(async move {
            for (content, reason) in script {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut raw = Vec::new();
                let mut chunk = [0u8; 4096];
                let body = loop {
                    let n = sock.read(&mut chunk).await.unwrap();
                    raw.extend_from_slice(&chunk[..n]);
                    let text = String::from_utf8_lossy(&raw).to_string();
                    if let Some((head, body)) = text.split_once("\r\n\r\n") {
                        let want: usize = head
                            .lines()
                            .find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse().unwrap()))
                            .unwrap_or(0);
                        if body.len() >= want {
                            break body.to_string();
                        }
                    }
                    assert!(n > 0, "client closed early");
                };
                log.lock().unwrap().push(body);
                let event = json!({"choices":[{"delta":{"content": content},"finish_reason": reason}]});
                let reply = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\ndata: {event}\n\ndata: [DONE]\n\n"
                );
                sock.write_all(reply.as_bytes()).await.unwrap();
            }
        });
        (url, seen)
    }

    struct Quiet;
    impl TutorHost for Quiet {
        fn list_library_outline(&self) -> BoxFuture<'_, Result<LibraryOutline, TutorError>> {
            Box::pin(async { Ok(LibraryOutline::default()) })
        }
        fn create_explainer(&self, _: CreateExplainerRequest) -> BoxFuture<'_, Result<ExplainerWriteResult, TutorError>> { unused() }
        fn patch_explainer(&self, _: PatchExplainerRequest) -> BoxFuture<'_, Result<ExplainerWriteResult, TutorError>> { unused() }
        fn create_quiz(&self, _: CreateQuizRequest) -> BoxFuture<'_, Result<ExplainerWriteResult, TutorError>> { unused() }
        fn create_flashcards(&self, _: CreateFlashcardsRequest) -> BoxFuture<'_, Result<FlashcardsWriteResult, TutorError>> { unused() }
        fn organize_library(&self, _: OrganizeLibraryRequest) -> BoxFuture<'_, Result<OrganizeLibraryResult, TutorError>> { unused() }
        fn link_concepts(&self, _: LinkConceptsRequest) -> BoxFuture<'_, Result<LinkConceptsResult, TutorError>> { unused() }
        fn search_library(&self, _: SearchQuery) -> BoxFuture<'_, Result<Vec<SearchHit>, TutorError>> { unused() }
        fn get_explainer(&self, _: &str) -> BoxFuture<'_, Result<ExplainerReadResult, TutorError>> { unused() }
        fn log_mastery(&self, _: LogMasteryRequest) -> BoxFuture<'_, Result<LogMasteryResult, TutorError>> { unused() }
    }
    fn unused<T: Send + 'static>() -> BoxFuture<'static, Result<T, TutorError>> {
        Box::pin(async { Err(TutorError::Host("unused in this test".into())) })
    }

    async fn run(script: Vec<(&'static str, &'static str)>) -> (TurnOutput, Vec<String>) {
        let (url, seen) = serve(script).await;
        let engine = TutorEngine::new(InklingClient::new(InklingClientConfig::new(url, "", "m")));
        let (tx, _rx) = mpsc::unbounded_channel();
        let out = engine
            .run_turn(
                TurnRequest {
                    conversation_id: "c".into(),
                    history: Vec::new(),
                    user_text: "explain".into(),
                    attachments: Vec::new(),
                    active_explainer: None,
                    cancel: CancelToken::new(),
                },
                &Quiet,
                &tx,
            )
            .await
            .unwrap();
        let bodies = seen.lock().unwrap().clone();
        (out, bodies)
    }

    #[tokio::test]
    async fn a_reply_cut_at_the_token_limit_is_continued_once_then_flagged() {
        let (out, bodies) = run(vec![("Part one. ", "length"), ("Part two.", "stop")]).await;
        assert_eq!(out.content, "Part one. Part two.");
        assert_eq!(out.turns_used, 2);
        assert!(bodies[1].contains("Continue exactly where you stopped"), "{}", bodies[1]);
        assert!(bodies[0].contains("[LEARNER PROFILE]"), "profile reaches the system prompt");

        let (out, _) = run(vec![("Part one. ", "length"), ("Part two, still long", "length")]).await;
        assert!(out.content.starts_with("Part one. Part two, still long"));
        assert!(out.content.ends_with("and I will pick up from here.)_"), "{}", out.content);
    }

    #[tokio::test]
    async fn save_learner_profile_reaches_the_host_and_reports_back_or_asks_for_the_missing_answers() {
        let ok = execute_tool(
            "t1",
            TOOL_SAVE_LEARNER_PROFILE,
            &json!({"who": "nurse", "location": "Dallas", "use_case": "boards"}),
            &Quiet,
            protocol::locale::DEFAULT_LOCALE,
        )
        .await;
        let v: Value = serde_json::from_str(&ok.compact_json).unwrap();
        assert_eq!((v["ok"].clone(), v["profile"]["location"].clone()), (json!(true), json!("Dallas")));
        assert!(ok.record.ok && !ok.library_changed);

        let missing = execute_tool("t2", TOOL_SAVE_LEARNER_PROFILE, &json!({"who": "nurse"}), &Quiet, protocol::locale::DEFAULT_LOCALE).await;
        assert!(!missing.record.ok);
        assert!(missing.compact_json.contains("location"), "{}", missing.compact_json);
    }

    #[tokio::test]
    async fn leaked_tool_call_json_fragment_on_tool_turn_is_dropped_before_final_answer() {
        assert!(looks_like_leaked_tool_fragment(
            r#"...more water (current) will flow.", "concept": "ohms-law-relationships"}]}]"#
        ));
        assert!(looks_like_leaked_tool_fragment(r#"<tool_call>{"name":"create_quiz"}</tool_call>"#));
        assert!(!looks_like_leaked_tool_fragment("Let me build an interactive Ohm's Law lesson."));

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            let events = [
                json!({
                    "choices": [{
                        "delta": {
                            "content": r#"...more water (current) will flow.", "concept": "ohms-law"}]}]"#,
                            "tool_calls": [{
                                "index": 0,
                                "id": "call_1",
                                "type": "function",
                                "function": {
                                    "name": TOOL_SAVE_LEARNER_PROFILE,
                                    "arguments": r#"{"who":"student","location":"Chicago","use_case":"physics"}"#
                                }
                            }]
                        },
                        "finish_reason": "tool_calls"
                    }]
                }),
                json!({
                    "choices": [{
                        "delta": { "content": "ANSWER: Voltage pushes current through resistance (I = V / R)." },
                        "finish_reason": "stop"
                    }]
                }),
            ];
            for event in events {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = [0u8; 4096];
                let _ = sock.read(&mut buf).await;
                let reply = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\ndata: {event}\n\ndata: [DONE]\n\n"
                );
                sock.write_all(reply.as_bytes()).await.unwrap();
            }
        });

        let engine = TutorEngine::new(InklingClient::new(InklingClientConfig::new(url, "", "qwen4")));
        let (tx, _rx) = mpsc::unbounded_channel();
        let out = engine
            .run_turn(
                TurnRequest {
                    conversation_id: "c-qwen4".into(),
                    history: Vec::new(),
                    user_text: "teach me ohm's law".into(),
                    attachments: Vec::new(),
                    active_explainer: None,
                    cancel: CancelToken::new(),
                },
                &Quiet,
                &tx,
            )
            .await
            .unwrap();
        assert_eq!(out.turns_used, 2);
        assert_eq!(out.content, "ANSWER: Voltage pushes current through resistance (I = V / R).");
    }

    #[test]
    fn explainer_tag_filter_handles_chunked_boundaries_without_leaking_json() {
        let mut filter = ExplainerTagFilter::new();
        let mut streamed = String::new();
        let chunks = [
            "Here is your lesson! ",
            "<explainer",
            "_json>{\"title\":\"Waves\",\"html\":\"<p>Hi</p>\"}",
            "</explainer_",
            "json> Hope that helps!",
        ];
        for c in chunks {
            filter.push(c, |v| streamed.push_str(&v));
        }
        let (visible, blocks) = filter.finish(|tail| streamed.push_str(&tail));
        assert_eq!(visible, "Here is your lesson!  Hope that helps!");
        assert_eq!(streamed, visible);
        assert_eq!(blocks, vec![r#"{"title":"Waves","html":"<p>Hi</p>"}"#]);
    }

    #[tokio::test]
    async fn external_turn_with_callbacks_streams_thinking_and_persists_reasoning() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let out = run_external_turn_with_callbacks(
            TurnRequest {
                conversation_id: "c-ext-think".into(),
                history: Vec::new(),
                user_text: "What is 6 * 7?".into(),
                attachments: Vec::new(),
                active_explainer: None,
                cancel: CancelToken::new(),
            },
            &Quiet,
            &tx,
            |_sys, _user, mut emit| async move {
                emit(ExternalDelta::Thinking("6 times 7 is ".into()));
                emit(ExternalDelta::Thinking("42.".into()));
                emit(ExternalDelta::Text("The answer is 42.".into()));
                Ok(ExternalTurnResult::default())
            },
        )
        .await
        .expect("external turn succeeds");

        assert_eq!(out.content, "The answer is 42.");
        assert_eq!(out.reasoning.as_deref(), Some("6 times 7 is 42."));

        let mut thinking = String::new();
        let mut text = String::new();
        while let Ok(ev) = rx.try_recv() {
            match ev {
                TutorStreamEvent::ThinkingDelta { delta, .. } => thinking.push_str(&delta),
                TutorStreamEvent::TextDelta { delta, .. } => text.push_str(&delta),
                _ => {}
            }
        }
        assert_eq!(thinking, "6 times 7 is 42.");
        assert_eq!(text, "The answer is 42.");
    }

    #[tokio::test]
    async fn organize_library_tool_formats_summaries_and_flags_library_changed_per_action() {
        struct OrgHost;
        impl TutorHost for OrgHost {
            fn list_library_outline(&self) -> BoxFuture<'_, Result<LibraryOutline, TutorError>> {
                Box::pin(async { Ok(LibraryOutline::default()) })
            }
            fn create_explainer(&self, _: CreateExplainerRequest) -> BoxFuture<'_, Result<ExplainerWriteResult, TutorError>> { unused() }
            fn patch_explainer(&self, _: PatchExplainerRequest) -> BoxFuture<'_, Result<ExplainerWriteResult, TutorError>> { unused() }
            fn create_quiz(&self, _: CreateQuizRequest) -> BoxFuture<'_, Result<ExplainerWriteResult, TutorError>> { unused() }
            fn create_flashcards(&self, _: CreateFlashcardsRequest) -> BoxFuture<'_, Result<FlashcardsWriteResult, TutorError>> { unused() }
            fn organize_library(&self, req: OrganizeLibraryRequest) -> BoxFuture<'_, Result<OrganizeLibraryResult, TutorError>> {
                Box::pin(async move {
                    Ok(match req.action {
                        OrganizeLibraryAction::List => OrganizeLibraryResult::List {
                            subjects: vec![LibrarySubjectEntry {
                                id: "s1".into(),
                                slug: "chemistry".into(),
                                name: "Chemistry".into(),
                                color: "#fff".into(),
                                icon: "flask".into(),
                                item_count: 1,
                                topics: vec![],
                            }],
                            items: vec![LibraryItemEntry {
                                id: "e1".into(),
                                slug: "stoichiometry".into(),
                                title: "Stoichiometry".into(),
                                kind: ExplainerKind::Explainer,
                                difficulty: protocol::types::Difficulty::Intermediate,
                                subject_name: Some("Chemistry".into()),
                                topic_name: None,
                                tags: vec![],
                                pinned: false,
                                mastery_score: 0.5,
                            }],
                        },
                        OrganizeLibraryAction::UpdateItem => OrganizeLibraryResult::UpdateItem {
                            explainer_id: req.explainer_id.unwrap(),
                            title: req.title.unwrap_or_else(|| "Stoichiometry".into()),
                            kind: req.kind.unwrap_or(ExplainerKind::Explainer),
                            difficulty: req.difficulty.unwrap_or(protocol::types::Difficulty::Intermediate),
                            subject_id: Some("s1".into()),
                            subject_name: req.subject_name,
                            topic_id: None,
                            topic_name: req.topic_name,
                            tags: req.tags.unwrap_or_default(),
                            pinned: req.pinned.unwrap_or(false),
                        },
                        OrganizeLibraryAction::DeleteItem => OrganizeLibraryResult::DeleteItem {
                            deleted_id: req.explainer_id.unwrap(),
                            deleted_title: "Old Draft".into(),
                        },
                        OrganizeLibraryAction::CreateSubject => OrganizeLibraryResult::CreateSubject {
                            subject_id: "s2".into(),
                            subject_name: req.subject_name.unwrap(),
                            topic_id: req.topic_name.as_ref().map(|_| "t2".into()),
                            topic_name: req.topic_name,
                        },
                        OrganizeLibraryAction::RenameSubject => OrganizeLibraryResult::RenameSubject {
                            subject_id: "s1".into(),
                            old_name: req.subject_name.unwrap(),
                            name: req.new_name.unwrap(),
                        },
                        OrganizeLibraryAction::DeleteSubject => OrganizeLibraryResult::DeleteSubject {
                            subject_id: "s1".into(),
                            name: req.subject_name.unwrap(),
                            deleted: true,
                        },
                        OrganizeLibraryAction::RenameTopic => OrganizeLibraryResult::RenameTopic {
                            topic_id: "t1".into(),
                            subject_id: "s1".into(),
                            subject_name: req.subject_name.unwrap_or_else(|| "Chemistry".into()),
                            old_name: req.topic_name.unwrap(),
                            name: req.new_name.unwrap(),
                        },
                        OrganizeLibraryAction::DeleteTopic => OrganizeLibraryResult::DeleteTopic {
                            topic_id: "t1".into(),
                            subject_id: "s1".into(),
                            subject_name: req.subject_name.unwrap_or_else(|| "Chemistry".into()),
                            name: req.topic_name.unwrap(),
                            deleted: true,
                        },
                    })
                })
            }
            fn link_concepts(&self, _: LinkConceptsRequest) -> BoxFuture<'_, Result<LinkConceptsResult, TutorError>> { unused() }
            fn search_library(&self, _: SearchQuery) -> BoxFuture<'_, Result<Vec<SearchHit>, TutorError>> { unused() }
            fn get_explainer(&self, _: &str) -> BoxFuture<'_, Result<ExplainerReadResult, TutorError>> { unused() }
            fn log_mastery(&self, _: LogMasteryRequest) -> BoxFuture<'_, Result<LogMasteryResult, TutorError>> { unused() }
        }

        let locale = protocol::locale::DEFAULT_LOCALE;
        let listed = execute_tool("t1", TOOL_ORGANIZE_LIBRARY, &json!({"action": "list"}), &OrgHost, locale).await;
        assert_eq!(listed.record.summary, "Listed 1 subject and 1 item");
        assert!(!listed.library_changed);
        let listed_json: Value = serde_json::from_str(&listed.compact_json).unwrap();
        assert_eq!((listed_json["ok"].clone(), listed_json["action"].clone()), (json!(true), json!("list")));

        let reclass = execute_tool("t2", TOOL_ORGANIZE_LIBRARY, &json!({"action": "update_item", "explainer_id": "e1", "kind": "lesson"}), &OrgHost, locale).await;
        assert_eq!(reclass.record.summary, "Reclassified 'Stoichiometry' as lesson");
        assert!(reclass.library_changed);

        let deleted = execute_tool("t3", TOOL_ORGANIZE_LIBRARY, &json!({"action": "delete_item", "explainer_id": "e1"}), &OrgHost, locale).await;
        assert_eq!(deleted.record.summary, "Deleted 'Old Draft'");
        assert!(deleted.library_changed);

        let renamed_sub = execute_tool("t4", TOOL_ORGANIZE_LIBRARY, &json!({"action": "rename_subject", "subject": "Chem", "new_name": "Chemistry"}), &OrgHost, locale).await;
        assert_eq!(renamed_sub.record.summary, "Renamed subject 'Chem' -> 'Chemistry'");
        assert!(renamed_sub.library_changed);
    }
}
