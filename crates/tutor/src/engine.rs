use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use protocol::constants::limits;
use protocol::locale::{resolve_locale, Locale};
use protocol::text::{sentence_spans, truncate_utf8};
use protocol::types::{
    ArtifactOriginChat,
    ChatMessage, ExplainerKind, ExplainerSummary, ToolCallRecord, TrailEntry, TutorStreamEvent,
};
use serde_json::{json, Value};
use tokio::sync::mpsc;
use tracing::{debug, warn};
use uuid::Uuid;

use crate::answer_guard::{AnswerGuardContext, ExplainerKeyContext};
use crate::reply_json::strip_code_fence;
use crate::client::{
    http_status_of, resend_limit, CancelToken, ChatCompletionMessage, InklingClient,
    MessageContent, StreamDelta, StreamTiming, StreamUsage, ToolDefinition,
};
use crate::arc::Arc as LessonArc;
use crate::error::TutorError;
use crate::capabilities::Richness;
use crate::make::{execute_make, execute_plan, queue_make, ToolOutcome, TurnMade, BODY_FIELDS};
use crate::media::{AttachmentKind, ProcessedAttachment};
use crate::prompt::{
    build_system_prompt_for_turn_with_registry, build_tier2_context_tail, builds_tail, plain_system_prompt,
    push_custom_instructions, ChatStyle,
    push_explainer_outline_line,
};
use crate::tools::{
    may_draw, producer_kinds, producer_tool_definitions,
    execute_load_skill_with_registry, foreground_tool_definitions, inspect_attachment, parse_get_explainer_args, parse_read_conversation_args, parse_search_conversations_args,
    parse_link_concepts_args, parse_log_mastery_args, parse_organize_library_args,
    parse_save_learner_profile_args, parse_search_library_args, parse_show_args,
    repair_lesson_json,
    tutor_tool_definitions, InferenceSample, LibraryOutline, OrganizeLibraryResult,
    SaveStageSessionRequest, TurnFault, TutorHost, ExplainerReadResult, TOOL_CANCEL_BUILD, TOOL_GET_EXPLAINER, TOOL_INSPECT_ATTACHMENT,
    TOOL_LINK_CONCEPTS, TOOL_LOAD_SKILL, TOOL_LOG_MASTERY, TOOL_MAKE, TOOL_ORGANIZE_LIBRARY,
    TOOL_PLAN, TOOL_READ_CONVERSATION, TOOL_SAVE_LEARNER_PROFILE, TOOL_SEARCH_CONVERSATIONS,
    TOOL_SEARCH_LIBRARY, TOOL_SHOW,
};

pub(crate) const MAX_GET_EXPLAINER_HTML_BYTES: usize = 64 * 1024;

/// Characters of earlier conversation sent with a turn, roughly 16k tokens of English.
const HISTORY_CHAR_BUDGET: usize = 64_000;
/// Stands in as the first user turn when trimmed history would open on the assistant.
const OMITTED_HISTORY_NOTE: &str = "(Earlier messages are not shown.)";
/// Appended when a reply uses up its tool rounds.
const MAX_TURNS_NOTE: &str =
    "_(I reached my limit of steps for one reply, so I stopped here. Ask me to continue and I will pick up from here.)_";

/// Asked once when a reply stops at the token limit with nothing left to run.
const CONTINUE_NOTE: &str =
    "Your reply stopped at the token limit. Continue exactly where you stopped, concisely, and finish. Do not repeat what you already wrote.";
/// Follows the tool results when a second board in one reply is refused beside a tool call.
const NO_BOARD_NOTE: &str =
    "No board is on screen. Teach the point in chat and do not mention a board.";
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
    pub trail: Vec<TrailEntry>,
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

/// What the server needs before a request is sent again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecoveryCause {
    /// Not answering properly: wait until it can take a turn.
    Unready,
    /// HTTP 507: free memory held by other models first.
    OutOfMemory,
}

/// Waits for the model server to be able to take a request and returns its current base URL
/// and key, or `None` when it cannot be brought back.
pub type EndpointRecovery = Box<
    dyn Fn(RecoveryCause) -> Pin<Box<dyn Future<Output = Option<(String, String)>> + Send>>
        + Send
        + Sync,
>;

/// Pauses before each resend of a request that failed before showing anything.
pub(crate) const UNREADY_BACKOFF: [Duration; 4] = [
    Duration::from_millis(200),
    Duration::from_secs(1),
    Duration::from_secs(3),
    Duration::from_secs(8),
];

pub struct TutorEngine {
    client: InklingClient,
    recovery: Option<EndpointRecovery>,
    max_turns: usize,
    tools: Vec<ToolDefinition>,
    /// Chat only: no tutor persona, study tools, learner context or hint ladder.
    plain: bool,
}

impl TutorEngine {
    pub fn new(client: InklingClient) -> Self {
        Self {
            client,
            recovery: None,
            max_turns: limits::MAX_TOOL_TURNS,
            tools: tutor_tool_definitions(),
            plain: !protocol::product::has_mode("study"),
        }
    }

    /// Answer as a plain assistant, as builds without study mode do.
    pub fn plain_chat(mut self) -> Self {
        self.plain = true;
        self
    }

    pub fn with_max_turns(mut self, max_turns: usize) -> Self {
        self.max_turns = max_turns.max(1);
        self
    }

    /// Resend a request that failed before its first token once `recovery` has the server back.
    pub fn with_endpoint_recovery(mut self, recovery: EndpointRecovery) -> Self {
        self.recovery = Some(recovery);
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
        let style = host.chat_style();
        let plain_tools = producer_tool_definitions(&style.producers);
        // `<stage>` markup is the person's own text unless this chat may draw.
        let passes_markup = self.plain && !may_draw(&style.producers);
        let system_prompt = if self.plain {
            plain_system_prompt(&style)
        } else {
            let mut prompt = build_system_prompt_for_turn_with_registry(
                &outline,
                req.active_explainer.as_ref(),
                profile.as_ref(),
                &req.user_text,
                &skills,
            );
            push_custom_instructions(&mut prompt, &style);
            prompt
        };
        let mut history = history_turns(&req.history, HISTORY_CHAR_BUDGET);
        // A question that never got an answer joins this one, so roles keep alternating.
        let unanswered = history.pop_if(|(role, _)| *role == "user");
        let mut messages = Vec::with_capacity(history.len() + 4);
        messages.push(ChatCompletionMessage::system(system_prompt));
        for (role, text) in history {
            messages.push(if role == "user" {
                ChatCompletionMessage::user_text(text)
            } else {
                ChatCompletionMessage::assistant(text, Vec::new())
            });
        }

        let mut user_message = build_user_message(&req.user_text, &req.attachments);
        if let Some((_, earlier)) = unanswered {
            prepend_text(&mut user_message, &earlier);
        }
        let active_explainer_read = match req.active_explainer.as_ref() {
            Some(active) => host.get_explainer(&active.id).await.ok(),
            None => None,
        };
        let mut arc = if self.plain { None } else { host.load_arc().await };
        if !req.user_text.trim().is_empty() {
            if let Some(arc_ref) = arc.as_mut() {
                if arc_ref.note_learner_message() {
                    host.save_arc(arc_ref).await;
                }
            }
        }
        let mut turn_made = turn_state(&req);
        let foreground_tools = host.builds().map(|_| foreground_tool_definitions());
        let tools: &[ToolDefinition] = match foreground_tools.as_deref() {
            _ if self.plain => &plain_tools,
            Some(foreground) => foreground,
            None => &self.tools,
        };
        let active_prior_stage = prior_stage_from_read(active_explainer_read.as_ref());
        let recent_forms = extract_recent_forms(active_prior_stage.as_ref(), &req.history);
        let tier2_tail = build_tier2_context_tail(
            &outline,
            req.active_explainer.as_ref(),
            profile.as_ref(),
            &recent_forms,
            arc.as_ref(),
            &req.trail,
            open_origin(active_explainer_read.as_ref(), &conv_id),
        ) + &builds_block(host).await;
        if !self.plain {
            append_text(&mut user_message, &tier2_tail);
        }
        let guard_ctx = if self.plain {
            AnswerGuardContext::default()
        } else {
            AnswerGuardContext::extract(
            &req.user_text,
            &req.history,
            &req.attachments,
            ExplainerKeyContext {
                html: active_explainer_read.as_ref().map(|r| r.html.as_str()),
                flashcards: active_explainer_read
                    .as_ref()
                    .map(|r| r.detail.flashcards.as_slice())
                    .unwrap_or(&[]),
                active_misconceptions: &outline.active_misconceptions,
            },
        )
        };
        if let Some(cue) = guard_ctx.turn_ladder_cue() {
            append_text(&mut user_message, &cue);
        }
        messages.push(user_message);

        // If this (base_url, model) endpoint already told us it runs text-only (e.g. a cluster
        // text head), strip image_url parts up-front so we never waste a multi-MB upload + HTTP
        // 400 round-trip on subsequent turns.
        let mut endpoint_base_url = self.client.config().base_url.clone();
        let endpoint_model = self.client.config().model.clone();
        let mut retried_text_only_after_vision_400 = false;
        if is_known_text_only_endpoint(&endpoint_base_url, &endpoint_model)
            && messages_contain_image_url(&messages)
        {
            strip_image_urls_from_messages(&mut messages);
            retried_text_only_after_vision_400 = true;
        }

        let mut accumulated_text = String::new();
        let mut accumulated_reasoning = String::new();
        let mut all_tool_records = Vec::new();
        let mut updated_explainer_ids = Vec::new();
        let mut emitted_stage_ops = false;
        let mut continued_after_length = false;
        let mut retried_stage_truth = false;
        let (mut called_plan, mut queued_any) = (false, false);
        // The title and summary of the board this turn drew, for the brief of what follows it.
        let mut board_note = None;
        // An unplanned board on the Stage: its stage id. A later `make` takes it down.
        let mut interim_board: Option<String> = None;
        let mut pre_stage_retry_msg_len: Option<usize> = None;
        let mut client = self.client.clone();
        let mut retried_empty = false;
        let mut turns_used = 0;

        // One round beyond `max_turns` exists only to pay for the empty-reply retry.
        for turn in 0..=self.max_turns {
            if turn == self.max_turns && !retried_empty {
                break;
            }
            turns_used = turn + 1;
            if req.cancel.is_cancelled() {
                let _ = event_tx.send(TutorStreamEvent::Error {
                    conversation_id: conv_id,
                    message: TutorError::Cancelled.to_string(),
                });
                return Err(TutorError::Cancelled);
            }

            debug!(conversation_id = %conv_id, turn = turn + 1, "starting Inkling stream turn");

            // Once a `make` has gone through, the Stage belongs to what it builds.
            let made_already = all_tool_records.iter().any(is_made);
            let mut emitted_visible_this_attempt = false;
            let mut resends = 0;
            // A later round's text starts a new paragraph, live as it will be saved.
            let new_paragraph = !continued_after_length
                && !accumulated_text.is_empty()
                && !accumulated_text.ends_with('\n');
            let send_live = |streamed: &str, delta: &str| {
                if guard_ctx.is_active() {
                    return;
                }
                let gap = if new_paragraph && streamed.is_empty() && !delta.starts_with('\n') {
                    "\n\n"
                } else {
                    ""
                };
                let _ = event_tx.send(TutorStreamEvent::TextDelta {
                    conversation_id: conv_id.clone(),
                    delta: format!("{gap}{delta}"),
                });
            };
            let (attempt, streamed_visible, stage_capture) = loop {
                let conv_for_cb = conv_id.clone();
                let tx_for_stage = event_tx.clone();
                let conv_for_stage = conv_id.clone();
                let mut emitted_thinking = false;
                let mut stream_filter = ProtocolArtifactFilter { off: self.plain, ..ProtocolArtifactFilter::new() };
                let mut drafts = crate::sketch::DraftTracker::new();
                let mut stage_filter =
                    ExternalActionFilter::with_stage_id(format!("stage-{conv_id}-t{}", turn + 1))
                        .with_conversation(&conv_id)
                        .with_prior_stage(active_prior_stage.clone())
                        .pass_through(passes_markup);
                let mut visible_buf = String::new();
                let emitted_stage_this_attempt = std::sync::atomic::AtomicBool::new(false);
                let attempt = client
                    .stream_chat_completion(&messages, tools, &req.cancel, |delta| match delta {
                        StreamDelta::Thinking(chunk) => {
                            emitted_thinking = true;
                            let _ = event_tx.send(TutorStreamEvent::ThinkingDelta {
                                conversation_id: conv_for_cb.clone(),
                                delta: chunk,
                            });
                        }
                        StreamDelta::Text(chunk) => {
                            stage_filter.push_with_stage(
                                &chunk,
                                |visible| {
                                    let clean = stream_filter.push(&visible);
                                    if !clean.is_empty() {
                                        emitted_visible_this_attempt = true;
                                        send_live(&visible_buf, &clean);
                                        visible_buf.push_str(&clean);
                                    }
                                },
                                |stage_delta, bet_gate| {
                                    if made_already {
                                        return;
                                    }
                                    emitted_stage_this_attempt
                                        .store(true, std::sync::atomic::Ordering::Relaxed);
                                    emit_stage_delta(&tx_for_stage, &conv_for_stage, stage_delta, bet_gate);
                                },
                            );
                            for ev in stage_filter.take_drafts() {
                                let _ = event_tx.send(ev);
                            }
                        }
                        StreamDelta::ToolCall { index, name, arguments } => {
                            if let Some(ev) = drafts.push(
                                &conv_for_cb,
                                &format!("t{}-c{index}", turn + 1),
                                &name,
                                0,
                                &arguments,
                            ) {
                                let _ = event_tx.send(ev);
                            }
                        }
                    })
                    .await;
                if emitted_stage_this_attempt.load(std::sync::atomic::Ordering::Relaxed) {
                    emitted_visible_this_attempt = true;
                }
                let (tail_stage_err, stage_capture) = {
                    let tx_flush = event_tx.clone();
                    let conv_flush = conv_id.clone();
                    let mut flush_stage = |stage_delta: &stage::StageDelta, bet_gate: bool| {
                        if made_already {
                            return;
                        }
                        emitted_stage_this_attempt
                            .store(true, std::sync::atomic::Ordering::Relaxed);
                        emit_stage_delta(&tx_flush, &conv_flush, stage_delta, bet_gate);
                    };
                    if attempt.is_ok() {
                        let (_, _actions, capture) = stage_filter.finish_with_stage(
                            |visible| {
                                let clean = stream_filter.push(&visible);
                                if !clean.is_empty() {
                                    emitted_visible_this_attempt = true;
                                    send_live(&visible_buf, &clean);
                                    visible_buf.push_str(&clean);
                                }
                            },
                            &mut flush_stage,
                        );
                        (None, capture)
                    } else {
                        // On mid-block cancel or transport error, flush partial `<stage>` lines
                        // cleanly so already-emitted ops are preserved without leaking tags.
                        let capture = stage_filter.finish_stage_on_interrupt(&mut flush_stage);
                        (Some(()), capture)
                    }
                };
                if emitted_stage_this_attempt.load(std::sync::atomic::Ordering::Relaxed) {
                    emitted_visible_this_attempt = true;
                }
                let tail = stream_filter.finish();
                if tail_stage_err.is_none() && attempt.is_ok() && !tail.is_empty() {
                    emitted_visible_this_attempt = true;
                    send_live(&visible_buf, &tail);
                    visible_buf.push_str(&tail);
                }
                let Err(err) = &attempt else {
                    break (attempt, visible_buf, stage_capture);
                };
                if !retried_text_only_after_vision_400
                    && !emitted_visible_this_attempt
                    && messages_contain_image_url(&messages)
                    && is_image_rejection_http_400(err)
                {
                    retried_text_only_after_vision_400 = true;
                    if is_text_only_model_rejection(err) {
                        mark_text_only_endpoint(&endpoint_base_url, &endpoint_model);
                    }
                    let stripped = strip_image_urls_from_messages(&mut messages);
                    warn!(
                        conversation_id = %conv_id,
                        turn = turn + 1,
                        stripped_images = stripped,
                        error = %err,
                        "the model server rejected the image payload with HTTP 400; retrying once text-only"
                    );
                    continue;
                }
                let resend = match (&self.recovery, UNREADY_BACKOFF.get(resends)) {
                    (Some(recovery), Some(pause))
                        if resends < resend_limit(err)
                            && !emitted_thinking
                            && !emitted_visible_this_attempt =>
                    {
                        let cause = if http_status_of(err) == Some(507) {
                            RecoveryCause::OutOfMemory
                        } else {
                            RecoveryCause::Unready
                        };
                        warn!(conversation_id = %conv_id, error = %err, "model request failed before any output; recovering");
                        tokio::select! {
                            biased;
                            () = req.cancel.cancelled() => None,
                            endpoint = async {
                                tokio::time::sleep(*pause).await;
                                recovery(cause).await
                            } => endpoint,
                        }
                    }
                    _ => None,
                };
                let Some((base_url, api_key)) = resend else {
                    // Stop pressed while waiting is a stop, not the server's error.
                    break if req.cancel.is_cancelled() {
                        (Err(TutorError::Cancelled), visible_buf, stage_capture)
                    } else {
                        (attempt, visible_buf, stage_capture)
                    };
                };
                resends += 1;
                client = client.with_endpoint(base_url.clone(), api_key);
                endpoint_base_url = base_url;
            };

            // Pre-flight Class-B Truth Kernel gate on streamed `<stage>` block: reject broken
            // math lies, molecular formulas, unbalanced equations, or mismatched SI units with
            // line-numbered repair guidance instead of persisting them to the learner's sheet.
            let mut stage_truth_repair: Option<String> = None;
            let mut saved_stage: Option<(String, bool)> = None;
            let makes_now = attempt.as_ref().is_ok_and(|r| r.tool_calls.iter().any(|tc| {
                let name = tc.function.name.trim();
                name == TOOL_MAKE && parse_call_arguments(name, &tc.function.arguments).is_ok()
            }));
            if let Some(capture) = stage_capture {
                if made_already || makes_now {
                    emit_stage_dropped(event_tx, &conv_id, capture.session.stage_id());
                } else if !capture.truth_errors.is_empty() {
                    emit_stage_refused_clear(event_tx, &conv_id, capture.session.stage_id());
                    let details = capture
                        .truth_errors
                        .iter()
                        .map(|f| f.message.as_str())
                        .collect::<Vec<_>>()
                        .join("\n");
                    warn!(
                        conversation_id = %conv_id,
                        errors = capture.truth_errors.len(),
                        "Stage block failed Class-B truth verification; withholding persistence"
                    );
                    stage_truth_repair = Some(details);
                } else {
                    emitted_stage_ops = true;
                    board_note = Some(board_digest(&capture.session));
                    interim_board = Some(capture.session.stage_id().to_string());
                    saved_stage = persist_stage_capture(
                        host,
                        event_tx,
                        &conv_id,
                        capture,
                        locale.code,
                        &mut arc,
                    )
                    .await;
                    updated_explainer_ids.extend(saved_stage.iter().map(|(id, _)| id.clone()));
                }
            }

            let resp = match attempt {
                Ok(r) => r,
                Err(err) => {
                    if !matches!(err, TutorError::Cancelled) {
                        host.record_turn_fault(
                            TurnFault::Stream {
                                http_status: http_status_of(&err),
                            },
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
            let sanitized_content = if self.plain {
                streamed_visible.clone()
            } else {
                strip_protocol_artifacts(&streamed_visible)
            };
            let turn_content = if !passes_markup
                && !resp.tool_calls.is_empty()
                && looks_like_leaked_tool_fragment(&sanitized_content)
            {
                debug!(
                    conversation_id = %conv_id,
                    turn = turn + 1,
                    dropped_bytes = sanitized_content.len(),
                    "discarded leaked tool-call fragment from assistant turn text"
                );
                String::new()
            } else {
                sanitized_content
            };

            if stage_truth_repair.is_none() && !turn_content.is_empty() {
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

            // A refused clear wipes all live text. Send back what the reply keeps: everything but
            // the case below where a last refusal replaces it.
            let replaces_reply = resp.tool_calls.is_empty()
                && !(truncated && !continued_after_length)
                && (retried_stage_truth || turn + 1 >= self.max_turns);
            if stage_truth_repair.is_some()
                && !replaces_reply
                && !accumulated_text.is_empty()
                && !guard_ctx.is_active()
            {
                let _ = event_tx.send(TutorStreamEvent::TextDelta {
                    conversation_id: conv_id.clone(),
                    delta: accumulated_text.clone(),
                });
            }

            // Thinking only, or nothing at all: ask once more with thinking off.
            // A `<stage>`-only reply (zero chat prose, >0 stage ops) is a valid non-empty reply.
            // A queued build's card stands in for a reply that has nothing else to say.
            if resp.tool_calls.is_empty()
                && stage_truth_repair.is_none()
                && accumulated_text.trim().is_empty()
                && !emitted_stage_ops
                && !all_tool_records.iter().any(is_queued_make)
            {
                if !retried_empty {
                    retried_empty = true;
                    client = client.without_thinking();
                    warn!(conversation_id = %conv_id, turn = turn + 1, "empty reply; retrying with thinking off");
                    continue;
                }
                if all_tool_records.is_empty() {
                    host.record_turn_fault(TurnFault::Stream { http_status: None }, turn);
                    let _ = event_tx.send(TutorStreamEvent::Error {
                        conversation_id: conv_id,
                        message: TutorError::EmptyReply.to_string(),
                    });
                    return Err(TutorError::EmptyReply);
                }
                accumulated_text = tools_only_note(locale).to_string();
                if !guard_ctx.is_active() {
                    let _ = event_tx.send(TutorStreamEvent::TextDelta {
                        conversation_id: conv_id.clone(),
                        delta: accumulated_text.clone(),
                    });
                }
            }

            if resp.tool_calls.is_empty() && truncated && !continued_after_length {
                // Cut off mid-answer with nothing to run: ask once for the rest, and the
                // learner sees one continuous reply.
                continued_after_length = true;
                messages.push(ChatCompletionMessage::assistant(turn_content, Vec::new()));
                messages.push(ChatCompletionMessage::user_text(CONTINUE_NOTE.to_string()));
                continue;
            }

            if resp.tool_calls.is_empty() {
                let mut recovered_from_refused_board = false;
                if let Some(repair_errors) = stage_truth_repair {
                    if !retried_stage_truth && turn + 1 < self.max_turns {
                        retried_stage_truth = true;
                        pre_stage_retry_msg_len = Some(messages.len());
                        messages.push(ChatCompletionMessage::assistant(turn_content, Vec::new()));
                        messages.push(ChatCompletionMessage::user_text(stage_repair_request(&repair_errors)));
                        continue;
                    }
                    // Board refused twice (or out of retry turns): drop prior refused text and run
                    // the shared text-only recovery pass with no tools in the learner's language.
                    accumulated_text.clear();
                    if saved_stage.is_none()
                        && turn_made.new_artifacts == 0
                        && !req.cancel.is_cancelled()
                    {
                        let mut fb_messages = match pre_stage_retry_msg_len {
                            Some(n) if n <= messages.len() => messages[..n].to_vec(),
                            _ => messages.clone(),
                        };
                        let fb_client = client.clone();
                        let fb_cancel = req.cancel.clone();
                        let fb_conv_id = conv_id.clone();
                        let fb_tx = event_tx.clone();
                        accumulated_text = recover_after_refused_board(
                            host,
                            event_tx,
                            &conv_id,
                            locale,
                            &mut arc,
                            !guard_ctx.is_active(),
                            &mut accumulated_reasoning,
                            &mut turns_used,
                            "textonly",
                            move |instruction| async move {
                                if let Some(last) =
                                    fb_messages.last_mut().filter(|m| m.role == "user")
                                {
                                    append_text(last, &format!("\n\n{instruction}"));
                                } else {
                                    fb_messages.push(ChatCompletionMessage::user_text(instruction));
                                }
                                let mut raw_text = String::new();
                                let mut reasoning = String::new();
                                let res = fb_client
                                    .stream_chat_completion(
                                        &fb_messages,
                                        &[],
                                        &fb_cancel,
                                        |delta| match delta {
                                            StreamDelta::Text(chunk) => raw_text.push_str(&chunk),
                                            StreamDelta::Thinking(chunk) => {
                                                if !chunk.is_empty() {
                                                    reasoning.push_str(&chunk);
                                                    let _ = fb_tx.send(
                                                        TutorStreamEvent::ThinkingDelta {
                                                            conversation_id: fb_conv_id.clone(),
                                                            delta: chunk,
                                                        },
                                                    );
                                                }
                                            }
                                            StreamDelta::ToolCall { .. } => {}
                                        },
                                    )
                                    .await?;
                                Ok(TextOnlyRecoveryOutput {
                                    raw_text,
                                    reasoning: if reasoning.is_empty() {
                                        res.reasoning
                                    } else {
                                        reasoning
                                    },
                                    usage: res.usage,
                                    timing: res.timing,
                                })
                            },
                        )
                        .await?;
                        recovered_from_refused_board = true;
                    } else if !req.cancel.is_cancelled() {
                        // The turn already made something: say so rather than reply with nothing.
                        accumulated_text = tools_only_note(locale).to_string();
                        if !guard_ctx.is_active() {
                            let _ = event_tx.send(TutorStreamEvent::TextDelta {
                                conversation_id: conv_id.clone(),
                                delta: accumulated_text.clone(),
                            });
                        }
                    }
                }
                if truncated && !recovered_from_refused_board {
                    accumulated_text.push_str(TRUNCATED_NOTE);
                    if !guard_ctx.is_active() {
                        let _ = event_tx.send(TutorStreamEvent::TextDelta {
                            conversation_id: conv_id.clone(),
                            delta: TRUNCATED_NOTE.to_string(),
                        });
                    }
                }
                if accumulated_text.trim().is_empty() {
                    accumulated_text.clear();
                }
                if called_plan && !queued_any && !req.cancel.is_cancelled() {
                    ensure_plan_builds(host, event_tx, &conv_id, &mut arc, &mut turn_made, board_note.as_ref(), &mut all_tool_records).await;
                }
                if let Some(arc_ref) = arc.as_mut() {
                    if arc_ref.mark_closed_if_finished() {
                        host.save_arc(arc_ref).await;
                    }
                }
                let output = finalize_turn(
                    Uuid::new_v4().to_string(),
                    accumulated_text,
                    accumulated_reasoning,
                    all_tool_records,
                    turns_used,
                    updated_explainer_ids,
                );
                return Ok(deliver(&guard_ctx, host, event_tx, conv_id, output));
            }

            messages.push(ChatCompletionMessage::assistant(
                turn_content,
                resp.tool_calls.clone(),
            ));

            let mut queued_build = false;
            let mut wants_reply = false;
            for tc in resp.tool_calls {
                if req.cancel.is_cancelled() {
                    let _ = event_tx.send(TutorStreamEvent::Error {
                        conversation_id: conv_id,
                        message: TutorError::Cancelled.to_string(),
                    });
                    return Err(TutorError::Cancelled);
                }

                let tool_name = tc.function.name.trim().to_string();
                let parsed_call = parse_call_arguments(&tool_name, &tc.function.arguments);
                let kind = if tool_name == TOOL_MAKE {
                    parsed_call
                        .as_ref()
                        .ok()
                        .and_then(|v| v.get("kind").and_then(Value::as_str))
                        .map(str::to_string)
                } else {
                    None
                };
                let _ = event_tx.send(TutorStreamEvent::ToolStarted {
                    conversation_id: conv_id.clone(),
                    tool_id: tc.id.clone(),
                    name: tool_name.clone(),
                    kind,
                });

                let outcome = match parsed_call {
                    Ok(args_val) if self.plain && !plain_may_call(&style, &tool_name, &args_val) => {
                        tool_error_outcome(&tc.id, &tool_name, NOT_OFFERED)
                    }
                    Ok(args_val) => {
                        execute_tool(
                            &tc.id,
                            &tool_name,
                            &args_val,
                            host,
                            locale,
                            &req.attachments,
                            &mut arc,
                            &mut turn_made,
                        )
                        .await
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
                        tool_error_outcome(
                            &tc.id,
                            &tool_name,
                            &format!(
                                "Malformed JSON arguments for tool '{tool_name}': {parse_err}. Please retry with a single valid JSON object matching the schema."
                            ),
                        )
                    }
                };

                if tool_name == TOOL_PLAN && outcome.record.ok {
                    if let (Some((board_id, gated)), Some(arc_ref)) = (saved_stage.as_ref(), arc.as_mut()) {
                        if let Some(step_idx) = arc_ref.next_unmade() {
                            if arc_ref.steps[step_idx].kind == "board" {
                                arc_ref.mark_made_with_passive(step_idx, board_id, !gated);
                                host.save_arc(arc_ref).await;
                            }
                        }
                    }
                }

                publish_tool_outcome(event_tx, &conv_id, &outcome, &mut all_tool_records, &mut updated_explainer_ids);
                // The plan's own first board is a step of the lesson, not a stand-in for one.
                if saved_stage.as_ref().is_some_and(|(id, _)| arc.as_ref().is_some_and(|a| a.has_artifact(id))) {
                    interim_board = None;
                }
                if is_made(&outcome.record) {
                    if let Some(stage_id) = interim_board.take() {
                        emit_stage_dropped(event_tx, &conv_id, &stage_id);
                    }
                }
                called_plan |= tool_name == TOOL_PLAN && outcome.record.ok;
                queued_any |= is_queued_make(&outcome.record);
                if is_queued_make(&outcome.record) {
                    queued_build = true;
                } else if !(outcome.record.ok && matches!(tool_name.as_str(), TOOL_PLAN | TOOL_CANCEL_BUILD)) {
                    wants_reply = true;
                }

                messages.push(ChatCompletionMessage::tool_result(
                    tc.id,
                    tool_name,
                    outcome.compact_json,
                ));
            }

            // The builder has the work and the learner has their words: nothing is worth
            // another round.
            if queued_build
                && !wants_reply
                && stage_truth_repair.is_none()
                && !truncated
                && !accumulated_text.trim().is_empty()
            {
                if let Some(arc_ref) = arc.as_mut() {
                    if arc_ref.mark_closed_if_finished() {
                        host.save_arc(arc_ref).await;
                    }
                }
                let output = finalize_turn(
                    Uuid::new_v4().to_string(),
                    accumulated_text,
                    accumulated_reasoning,
                    all_tool_records,
                    turns_used,
                    updated_explainer_ids,
                );
                return Ok(deliver(&guard_ctx, host, event_tx, conv_id, output));
            }

            // A board refused beside tool calls: the tools ran, now ask again or go without it.
            if let Some(repair_errors) = stage_truth_repair {
                if !retried_stage_truth && turn + 1 < self.max_turns {
                    retried_stage_truth = true;
                    pre_stage_retry_msg_len = Some(messages.len());
                    messages.push(ChatCompletionMessage::user_text(stage_repair_request(&repair_errors)));
                } else {
                    messages.push(ChatCompletionMessage::user_text(NO_BOARD_NOTE.to_string()));
                }
            }
        }

        // Out of rounds: what was written and done is real, so keep it and say we stopped.
        host.record_turn_fault(TurnFault::MaxTurns, self.max_turns);
        let note = if accumulated_text.is_empty() {
            MAX_TURNS_NOTE.to_string()
        } else {
            format!("\n\n{MAX_TURNS_NOTE}")
        };
        accumulated_text.push_str(&note);
        if !guard_ctx.is_active() {
            let _ = event_tx.send(TutorStreamEvent::TextDelta {
                conversation_id: conv_id.clone(),
                delta: note,
            });
        }
        if called_plan && !queued_any && !req.cancel.is_cancelled() {
            ensure_plan_builds(host, event_tx, &conv_id, &mut arc, &mut turn_made, board_note.as_ref(), &mut all_tool_records).await;
        }
        let output = finalize_turn(
            Uuid::new_v4().to_string(),
            accumulated_text,
            accumulated_reasoning,
            all_tool_records,
            turns_used,
            updated_explainer_ids,
        );
        Ok(deliver(&guard_ctx, host, event_tx, conv_id, output))
    }
}

/// The open artifact's origin chat, paired with the chat being answered.
fn open_origin<'a>(
    read: Option<&'a ExplainerReadResult>,
    current_chat: &'a str,
) -> Option<(&'a ArtifactOriginChat, &'a str)> {
    read.and_then(|r| r.detail.origin_chat.as_ref()).map(|origin| (origin, current_chat))
}

/// What the tools need to know about the turn that calls them.
fn turn_state(req: &TurnRequest) -> TurnMade {
    TurnMade {
        user_text: req.user_text.clone(),
        open_explainer_id: req.active_explainer.as_ref().map(|e| e.id.clone()),
        ..TurnMade::new()
    }
}

/// `[BUILDS]` for this turn's Tier-2 tail, or nothing.
async fn builds_block(host: &dyn TutorHost) -> String {
    match host.builds() {
        Some(queue) => builds_tail(&queue.open_and_untold().await),
        None => String::new(),
    }
}

/// A `make` the builder took: it succeeded and nothing is saved yet.
fn is_queued_make(record: &ToolCallRecord) -> bool {
    record.name == TOOL_MAKE && record.ok && record.explainer_id.is_none()
}

/// A `make` that went through, queued or saved.
fn is_made(record: &ToolCallRecord) -> bool {
    record.name == TOOL_MAKE && record.ok
}

/// Guard the finished reply and announce it.
fn deliver(
    guard_ctx: &AnswerGuardContext,
    host: &dyn TutorHost,
    event_tx: &mpsc::UnboundedSender<TutorStreamEvent>,
    conv_id: String,
    mut output: TurnOutput,
) -> TurnOutput {
    apply_post_stream_guard(guard_ctx, host, event_tx, &conv_id, &mut output);
    let _ = event_tx.send(TutorStreamEvent::Done {
        conversation_id: conv_id,
        message_id: output.message_id.clone(),
    });
    output
}

/// A planned lesson starts building in the turn that planned it, whether or not the model asked.
async fn ensure_plan_builds(
    host: &dyn TutorHost,
    event_tx: &mpsc::UnboundedSender<TutorStreamEvent>,
    conv_id: &str,
    arc: &mut Option<LessonArc>,
    turn: &mut TurnMade,
    board: Option<&(String, String)>,
    all_tool_records: &mut Vec<ToolCallRecord>,
) {
    let Some(queue) = host.builds() else { return };
    let Some(lesson) = arc.as_ref().filter(|a| !a.paused) else { return };
    // The first step a build can write. Only boards, which the reply draws itself, may precede it.
    let Some((idx, step)) = lesson
        .steps
        .iter()
        .enumerate()
        .find(|(_, s)| s.kind != "board" && s.artifact_id.is_none() && s.done.is_none())
    else {
        return;
    };
    if step.build_id.is_some() {
        return;
    }
    let mut brief = format!("Lesson goal: {}. This step is to {}: {}.", lesson.goal, step.purpose, step.title);
    if let Some((title, summary)) = board {
        brief.push_str(&format!(
            " They just met the idea on a board, \u{201c}{title}\u{201d}: {summary}. Build on it rather than repeat it."
        ));
    }
    let args = json!({ "kind": step.kind, "title": step.title, "brief": brief, "step": idx + 1 });
    let mut outcome = queue_make(host, queue, &args, arc.as_mut(), turn).await;
    if outcome.record.ok {
        outcome.record.id = format!("auto-make-{}", Uuid::new_v4());
        // A queued build touches no explainer yet.
        publish_tool_outcome(event_tx, conv_id, &outcome, all_tool_records, &mut Vec::new());
    } else {
        debug!(conversation_id = %conv_id, "planned step not queued: {}", outcome.compact_json);
    }
}

fn board_digest(session: &stage::Session) -> (String, String) {
    let title = stage_session_title(session);
    let summary = stage_session_summary(session, &title);
    (title, summary)
}

/// The one place a finished tool call is published: its record, the explainer it touched and
/// any library change reach the learner's stream, and the turn's running tallies.
fn publish_tool_outcome(
    event_tx: &mpsc::UnboundedSender<TutorStreamEvent>,
    conv_id: &str,
    outcome: &ToolOutcome,
    all_tool_records: &mut Vec<ToolCallRecord>,
    updated_explainer_ids: &mut Vec<String>,
) {
    all_tool_records.push(outcome.record.clone());
    let _ = event_tx.send(TutorStreamEvent::ToolFinished {
        conversation_id: conv_id.to_string(),
        record: outcome.record.clone(),
    });
    if let Some((explainer_id, slug, version)) = outcome.updated_explainer.clone() {
        if !updated_explainer_ids.contains(&explainer_id) {
            updated_explainer_ids.push(explainer_id.clone());
        }
        let _ = event_tx.send(TutorStreamEvent::ExplainerUpdated {
            conversation_id: conv_id.to_string(),
            explainer_id,
            slug,
            version,
        });
    }
    if outcome.library_changed {
        let _ = event_tx.send(TutorStreamEvent::LibraryChanged {
            conversation_id: conv_id.to_string(),
        });
    }
}

/// The one turn finalizer: claims of saved work the tools did not do are stripped from the text.
fn finalize_turn(
    message_id: String,
    content: String,
    reasoning: String,
    tool_calls: Vec<ToolCallRecord>,
    turns_used: usize,
    updated_explainer_ids: Vec<String>,
) -> TurnOutput {
    TurnOutput {
        message_id,
        content: without_false_claims(content, &tool_calls),
        reasoning: (!reasoning.is_empty()).then_some(reasoning),
        tool_calls,
        turns_used,
        updated_explainer_ids,
    }
}

/// Runs the post-stream answer guard when active, records `app.guard` telemetry on rewrite,
/// and emits the guarded reply text as `TextDelta` before `Done`.
fn apply_post_stream_guard(
    guard_ctx: &AnswerGuardContext,
    host: &dyn TutorHost,
    event_tx: &mpsc::UnboundedSender<TutorStreamEvent>,
    conv_id: &str,
    output: &mut TurnOutput,
) {
    if !guard_ctx.is_active() {
        return;
    }
    let checked = guard_ctx.check_and_rewrite(&output.content);
    if let Some(ev) = checked.event {
        host.record_guard(ev);
    }
    output.content = checked.text;
    if !output.content.is_empty() {
        let _ = event_tx.send(TutorStreamEvent::TextDelta {
            conversation_id: conv_id.to_string(),
            delta: output.content.clone(),
        });
    }
}

static TEXT_ONLY_ENDPOINTS: std::sync::OnceLock<std::sync::Mutex<std::collections::HashSet<(String, String)>>> =
    std::sync::OnceLock::new();

fn text_only_endpoints_store() -> &'static std::sync::Mutex<std::collections::HashSet<(String, String)>> {
    TEXT_ONLY_ENDPOINTS.get_or_init(|| std::sync::Mutex::new(std::collections::HashSet::new()))
}

fn endpoint_key(base_url: &str, model: &str) -> (String, String) {
    (
        base_url.trim().trim_end_matches('/').to_string(),
        model.trim().to_string(),
    )
}

pub fn is_known_text_only_endpoint(base_url: &str, model: &str) -> bool {
    text_only_endpoints_store()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .contains(&endpoint_key(base_url, model))
}

pub fn mark_text_only_endpoint(base_url: &str, model: &str) {
    let mut guard = text_only_endpoints_store()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if guard.len() >= 16 {
        guard.clear();
    }
    guard.insert(endpoint_key(base_url, model));
}

pub fn clear_text_only_endpoints() {
    text_only_endpoints_store()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
}

/// Returns `true` when the rejection specifically indicates the endpoint/model is text-only
/// (as opposed to one corrupt image attachment), making it safe to cache across turns.
pub(crate) fn is_text_only_model_rejection(err: &TutorError) -> bool {
    let TutorError::Http(message) = err else {
        return false;
    };
    let lower = message.to_ascii_lowercase();
    [
        "image, video and audio input are not supported",
        "text model only",
        "does not support image",
        "not a vlm",
        "vision is not supported",
        "multimodal input is not supported",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

/// Returns `true` when the local engine rejected a request with HTTP 400/422 due to an undecodable image
/// payload or a model/cluster endpoint that does not support vision/multimodal inputs.
pub fn is_image_rejection_http_400(err: &TutorError) -> bool {
    if !matches!(http_status_of(err), Some(400 | 422)) {
        return false;
    }
    let TutorError::Http(message) = err else {
        return false;
    };
    let lower = message.to_ascii_lowercase();
    [
        "image_url",
        "decodable image",
        "image, video and audio input are not supported",
        "text model only",
        "does not support image",
        "image input",
        "not a vlm",
        "unsupported content",
        "multimodal",
        "vision",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

const PROTOCOL_ARTIFACT_PREFIX: &str = "[System:";
const PROTOCOL_ARTIFACT_MAX_LEN: usize = 128;

fn is_protocol_artifact_bracket(tag: &str) -> bool {
    let lower = tag.to_ascii_lowercase();
    lower.starts_with("[system:")
        && lower.ends_with(']')
        && (lower.contains("empty message content")
            || lower.contains("sanitised to satisfy protocol")
            || lower.contains("sanitized to satisfy protocol"))
}

const MODEL_CONTROL_TOKENS: &[&str] = &["<|im_end|>", "<|endoftext|>", "<end_of_turn>"];

/// Strips leaked model/protocol placeholder lines such as
/// `[System: Empty message content sanitised to satisfy protocol]` and stray EOS/chat-template
/// control tokens (`<|im_end|>`, `<|endoftext|>`, `<end_of_turn>`) from assistant text while
/// leaving genuine bracketed learner/tutor prose intact.
pub fn strip_protocol_artifacts(text: &str) -> String {
    let mut cleaned_tokens = text.to_string();
    for tok in MODEL_CONTROL_TOKENS {
        if cleaned_tokens.contains(tok) {
            cleaned_tokens = cleaned_tokens.replace(tok, "");
        }
    }
    if !cleaned_tokens.contains('[') {
        return cleaned_tokens;
    }
    let mut out = String::with_capacity(cleaned_tokens.len());
    let mut rest = cleaned_tokens.as_str();
    let mut stripped_any = false;
    while let Some(open) = rest.find('[') {
        out.push_str(&rest[..open]);
        let after_open = &rest[open..];
        let search_limit = after_open
            .char_indices()
            .take_while(|(idx, _)| *idx < PROTOCOL_ARTIFACT_MAX_LEN)
            .last()
            .map(|(idx, ch)| idx + ch.len_utf8())
            .unwrap_or(after_open.len());
        if let Some(close_rel) = after_open[..search_limit].find(']') {
            let candidate = &after_open[..=close_rel];
            if is_protocol_artifact_bracket(candidate) {
                stripped_any = true;
                rest = &after_open[close_rel + 1..];
                // Trim immediate trailing whitespace/newlines left behind by the removed placeholder.
                rest = rest.trim_start_matches([' ', '\t', '\r', '\n']);
                continue;
            }
        }
        out.push('[');
        rest = &after_open[1..];
    }
    out.push_str(rest);
    if stripped_any {
        out.trim_matches(['\r', '\n']).to_string()
    } else {
        out
    }
}

/// Streaming filter that suppresses `[System: Empty message content sanitised to satisfy protocol]`
/// tokens before they reach the learner's UI while passing all normal text through with zero
/// added latency.
struct ProtocolArtifactFilter {
    /// Everything passes: in a plain chat, markup is something the person asked for.
    off: bool,
    pending: String,
    swallowing_trailing_ws: bool,
}

impl ProtocolArtifactFilter {
    fn new() -> Self {
        Self {
            off: false,
            pending: String::new(),
            swallowing_trailing_ws: false,
        }
    }

    fn push(&mut self, chunk: &str) -> String {
        if self.off {
            return chunk.to_string();
        }
        if chunk.is_empty() {
            return String::new();
        }
        let mut out = String::new();
        if self.pending.is_empty() && !self.swallowing_trailing_ws && !chunk.contains('[') {
            return chunk.to_string();
        }
        self.pending.push_str(chunk);
        loop {
            if self.swallowing_trailing_ws {
                let trimmed = self.pending.trim_start_matches([' ', '\t', '\r', '\n']);
                if trimmed.is_empty() {
                    self.pending.clear();
                    break;
                }
                let consumed = self.pending.len() - trimmed.len();
                self.pending.drain(..consumed);
                self.swallowing_trailing_ws = false;
            }

            let Some(open) = self.pending.find('[') else {
                out.push_str(&self.pending);
                self.pending.clear();
                break;
            };
            if open > 0 {
                out.push_str(&self.pending[..open]);
                self.pending.drain(..open);
            }

            // Now `self.pending` starts with `[`. Check if it can still match `[System:...`.
            let prefix_len = self.pending.len().min(PROTOCOL_ARTIFACT_PREFIX.len());
            if !self.pending[..prefix_len]
                .eq_ignore_ascii_case(&PROTOCOL_ARTIFACT_PREFIX[..prefix_len])
            {
                out.push('[');
                self.pending.drain(..1);
                continue;
            }

            if let Some(close) = self.pending.find(']') {
                let candidate = &self.pending[..=close];
                if is_protocol_artifact_bracket(candidate) {
                    self.pending.drain(..=close);
                    self.swallowing_trailing_ws = true;
                    continue;
                }
                out.push_str(candidate);
                self.pending.drain(..=close);
                continue;
            }

            if self.pending.len() >= PROTOCOL_ARTIFACT_MAX_LEN || self.pending.contains('\n') {
                out.push_str(&self.pending);
                self.pending.clear();
            }
            break;
        }
        out
    }

    fn finish(mut self) -> String {
        if self.pending.is_empty() {
            return String::new();
        }
        let tail = std::mem::take(&mut self.pending);
        strip_protocol_artifacts(&tail)
    }
}

pub(crate) fn messages_contain_image_url(messages: &[ChatCompletionMessage]) -> bool {
    messages.iter().any(|m| match &m.content {
        Some(MessageContent::Parts(parts)) => parts
            .iter()
            .any(|p| matches!(p, crate::client::ContentPart::ImageUrl { .. })),
        _ => false,
    })
}

pub(crate) fn strip_image_urls_from_messages(messages: &mut [ChatCompletionMessage]) -> usize {
    let mut total_stripped = 0usize;
    for msg in messages.iter_mut() {
        let has_image = matches!(
            &msg.content,
            Some(MessageContent::Parts(parts))
                if parts
                    .iter()
                    .any(|p| matches!(p, crate::client::ContentPart::ImageUrl { .. }))
        );
        if !has_image {
            continue;
        }
        if let Some(MessageContent::Parts(parts)) = msg.content.take() {
            let mut text_segments = Vec::new();
            for part in parts {
                match part {
                    crate::client::ContentPart::Text { text } => {
                        if !text.trim().is_empty() {
                            text_segments.push(text);
                        }
                    }
                    crate::client::ContentPart::ImageUrl { .. } => {
                        total_stripped += 1;
                    }
                }
            }
            let combined = if text_segments.is_empty() {
                "[Attached image omitted because this model endpoint does not support image input.]"
                    .to_string()
            } else {
                text_segments.join("\n\n")
            };
            msg.content = Some(MessageContent::Text(combined));
        }
    }
    total_stripped
}

/// Earlier turns as `(role, text)`: the newest ones that fit `budget` characters, with
/// consecutive same-role turns merged and a user turn first, as strict-alternation chat
/// templates (Gemma) require.
fn history_turns(history: &[ChatMessage], budget: usize) -> Vec<(&'static str, String)> {
    let mut turns: Vec<(&'static str, String)> = history
        .iter()
        .filter_map(|msg| {
            let (role, text) = match msg.role.as_str() {
                "user" => ("user", msg.content.clone()),
                "assistant" => ("assistant", assistant_history_text(msg)),
                _ => return None,
            };
            (!text.trim().is_empty()).then_some((role, text))
        })
        .collect();

    // Cut in steps of a quarter budget, so the prefix the local engine has cached survives several turns.
    let total: usize = turns.iter().map(|(_, text)| text.chars().count()).sum();
    let step = (budget / 4).max(1);
    let target = total.saturating_sub(budget).div_ceil(step) * step;
    let (mut start, mut dropped) = (0, 0);
    while start + 1 < turns.len() && dropped < target {
        dropped += turns[start].1.chars().count();
        start += 1;
    }
    turns.drain(..start);
    // A newest turn larger than the whole budget keeps its end.
    if let [(_, text)] = turns.as_mut_slice() {
        if let Some((cut, ch)) = text.char_indices().rev().nth(budget) {
            text.drain(..cut + ch.len_utf8());
        }
    }

    let mut merged: Vec<(&'static str, String)> = Vec::with_capacity(turns.len() + 1);
    if turns.first().is_some_and(|(role, _)| *role == "assistant") {
        merged.push(("user", OMITTED_HISTORY_NOTE.to_string()));
    }
    for (role, text) in turns {
        match merged.last_mut() {
            Some((last_role, last_text)) if *last_role == role => {
                last_text.push_str("\n\n");
                last_text.push_str(&text);
            }
            _ => merged.push((role, text)),
        }
    }
    merged
}

/// Put `later` after a user message's text, keeping any images.
pub(crate) fn append_text(message: &mut ChatCompletionMessage, later: &str) {
    let text = match &mut message.content {
        Some(MessageContent::Text(text)) => Some(text),
        Some(MessageContent::Parts(parts)) => parts.iter_mut().find_map(|part| match part {
            crate::client::ContentPart::Text { text } => Some(text),
            crate::client::ContentPart::ImageUrl { .. } => None,
        }),
        None => None,
    };
    if let Some(text) = text {
        if !text.is_empty() {
            text.push_str("\n\n");
        }
        text.push_str(later);
    }
}

/// Put `earlier` ahead of a user message's text, keeping any images.
fn prepend_text(message: &mut ChatCompletionMessage, earlier: &str) {
    let text = match &mut message.content {
        Some(MessageContent::Text(text)) => Some(text),
        Some(MessageContent::Parts(parts)) => parts.iter_mut().find_map(|part| match part {
            crate::client::ContentPart::Text { text } => Some(text),
            crate::client::ContentPart::ImageUrl { .. } => None,
        }),
        None => None,
    };
    if let Some(text) = text {
        *text = format!("{earlier}\n\n{text}");
    }
}

pub(crate) fn build_user_message(user_text: &str, attachments: &[ProcessedAttachment]) -> ChatCompletionMessage {
    let mut text = user_text.trim().to_string();
    let mut image_uris = Vec::new();

    for att in attachments {
        for uri in &att.image_data_uris {
            let trimmed = uri.trim();
            if crate::media::is_valid_image_data_uri(trimmed) {
                image_uris.push(trimmed.to_string());
            } else {
                warn!(
                    filename = %att.filename,
                    uri_len = uri.len(),
                    "dropping empty or malformed image_data_uri before serializing user message"
                );
            }
        }

        let kind_label = match att.kind {
            AttachmentKind::Image => "image",
            AttachmentKind::Pdf => "pdf",
            AttachmentKind::Pptx => "pptx",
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
        Err(first_err) => serde_json::from_str::<Value>(strip_code_fence(trimmed))
            .map_err(|_| first_err.to_string())?,
    };

    if !parsed.is_object() {
        return Err("tool arguments must be a JSON object".to_string());
    }
    Ok(parsed)
}

fn is_lesson_write(name: &str) -> bool {
    name == TOOL_MAKE
}

/// [`parse_tool_arguments`], repairing a malformed lesson payload before giving up on it.
pub(crate) fn parse_call_arguments(tool_name: &str, raw: &str) -> Result<Value, String> {
    parse_tool_arguments(raw).or_else(|err| {
        if !is_lesson_write(tool_name) {
            return Err(err);
        }
        parse_tool_arguments(&repair_lesson_json(raw)).map_err(|_| err)
    })
}

/// Which study artifact a tool writes, if any. A later success of the same family is a retry
/// that worked. The chat pane applies the same rule.
fn artifact_family(tool_name: &str, kind: Option<&str>) -> Option<&'static str> {
    if tool_name != TOOL_MAKE {
        return None;
    }
    match kind.map(str::trim).map(str::to_ascii_lowercase).as_deref() {
        Some("quiz") => Some("quiz"),
        Some("flashcards") => Some("flashcards"),
        Some("test") => Some("test"),
        Some("notebook") => Some("notebook"),
        Some("slideshow") => Some("slideshow"),
        Some("cheatsheet") => Some("cheatsheet"),
        Some("explainer") => Some("explainer"),
        _ => Some("lesson"),
    }
}

fn record_artifact_family(record: &ToolCallRecord) -> Option<&'static str> {
    if record.name != TOOL_MAKE {
        return None;
    }
    let lower = record.summary.to_ascii_lowercase();
    for kind in [
        "quiz",
        "flashcards",
        "test",
        "notebook",
        "slideshow",
        "cheatsheet",
        "explainer",
        "lesson",
    ] {
        if lower.contains(kind) {
            return artifact_family(&record.name, Some(kind));
        }
    }
    artifact_family(&record.name, None)
}

fn has_unsaved_artifact(records: &[ToolCallRecord]) -> bool {
    records.iter().enumerate().any(|(at, failed)| {
        let Some(family) = record_artifact_family(failed) else {
            return false;
        };
        !failed.ok
            && !records[at + 1..]
                .iter()
                .any(|r| r.ok && record_artifact_family(r) == Some(family))
    })
}

/// Drop sentences announcing a canvas build when nothing was saved. External engines write
/// their prose before the tool runs, so the claim cannot be prevented, only removed.
fn without_false_claims(text: String, records: &[ToolCallRecord]) -> String {
    let unsaved = has_unsaved_artifact(records);
    // Only queued so far: nothing is on the canvas yet either.
    let only_queued = records.iter().any(|r| r.build.is_some())
        && !records.iter().any(|r| r.ok && r.explainer_id.is_some());
    if !unsaved && !only_queued {
        return text;
    }
    let mut kept = String::with_capacity(text.len());
    let mut fenced = false;
    for line in text.split_inclusive('\n') {
        if line.trim_start().starts_with("```") {
            fenced = !fenced;
        }
        if fenced {
            kept.push_str(line);
            continue;
        }
        for sentence in sentence_spans(line) {
            if !claims_a_build(sentence) {
                kept.push_str(sentence);
            }
        }
    }
    let kept = kept.trim();
    // A queued reply that was all claim is better than an empty one.
    if kept.is_empty() && !unsaved {
        return text;
    }
    kept.to_string()
}

fn claims_a_build(sentence: &str) -> bool {
    let s = sentence.to_lowercase().replace('’', "'");
    let s = s.trim_start_matches(|c: char| !c.is_alphanumeric());
    const OPENERS: &[&str] = &["built ", "created ", "here's your interactive", "here is your interactive"];
    const ANYWHERE: &[&str] = &[
        "on the canvas", "on your canvas", "to your library", "in your library", "i built", "i've built",
        "i have built", "i created", "i've created", "i have created", "i made you", "i've made",
        "i put together", "i've put together", "i've added",
    ];
    OPENERS.iter().any(|p| s.starts_with(p)) || ANYWHERE.iter().any(|p| s.contains(p))
}

/// What a past reply says to the model, including that a build in it never landed.
pub(crate) fn assistant_history_text(msg: &ChatMessage) -> String {
    let mut text = strip_protocol_artifacts(&msg.content);
    if has_unsaved_artifact(&msg.tool_calls) {
        if !text.is_empty() {
            text.push_str("\n\n");
        }
        text.push_str("(The canvas build in this reply failed. Nothing was saved.)");
    }
    // Never depends on how the build ended, so old turns stay byte-identical for the KV cache.
    for record in msg.tool_calls.iter().filter(|r| r.build.is_some()) {
        if !text.is_empty() {
            text.push_str("\n\n");
        }
        text.push_str(&format!("(You had \u{201c}{}\u{201d} built.)", record.summary));
    }
    text
}

/// A lookup that saved nothing and changed nothing.
fn read_only_outcome(tool_id: &str, tool_name: &str, summary: String, result: Value) -> ToolOutcome {
    ToolOutcome {
        compact_json: result.to_string(),
        record: ToolCallRecord {
            id: tool_id.to_string(),
            name: tool_name.to_string(),
            summary,
            explainer_id: None,
            ok: true,
            build: None,
        },
        updated_explainer: None,
        library_changed: false,
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn execute_tool(
    tool_id: &str,
    tool_name: &str,
    args: &Value,
    host: &dyn TutorHost,
    locale: Locale,
    attachments: &[ProcessedAttachment],
    arc: &mut Option<LessonArc>,
    turn: &mut TurnMade,
) -> ToolOutcome {
    match tool_name {
        TOOL_INSPECT_ATTACHMENT => match inspect_attachment(attachments, args) {
            Ok(result) => ToolOutcome {
                compact_json: result.to_string(),
                record: ToolCallRecord {
                    id: tool_id.to_string(),
                    name: tool_name.to_string(),
                    summary: format!(
                        "Read {}",
                        result.get("filename").and_then(Value::as_str).unwrap_or("attachment")
                    ),
                    explainer_id: None,
                    ok: true,
                    build: None,
                },
                updated_explainer: None,
                library_changed: false,
            },
            Err(msg) => tool_error_outcome(tool_id, tool_name, &msg),
        },
        TOOL_MAKE => {
            // A call that carries its body is already written: save it now. A brief goes to
            // the builder.
            let brief_only = BODY_FIELDS.iter().all(|f| args.get(*f).is_none_or(Value::is_null));
            let mut outcome = match host.builds() {
                Some(queue) if brief_only => queue_make(host, queue, args, arc.as_mut(), turn).await,
                _ => execute_make(host, args, locale, arc.as_mut(), turn).await,
            };
            outcome.record.id = tool_id.to_string();
            outcome
        }
        TOOL_CANCEL_BUILD => {
            let id = args.get("build").and_then(Value::as_str).map(str::trim).unwrap_or_default();
            let cancelled = match host.builds() {
                Some(queue) => queue.cancel(id).await,
                None => Err("Nothing is being built.".to_string()),
            };
            match cancelled {
                Ok(title) => ToolOutcome {
                    compact_json: json!({ "ok": true, "status": "cancelled", "title": title }).to_string(),
                    record: ToolCallRecord {
                        id: tool_id.to_string(),
                        name: tool_name.to_string(),
                        summary: format!("Cancelled \"{title}\""),
                        explainer_id: None,
                        ok: true,
                        build: None,
                    },
                    updated_explainer: None,
                    library_changed: false,
                },
                Err(msg) => tool_error_outcome(tool_id, tool_name, &msg),
            }
        }
        TOOL_PLAN => {
            let mut outcome = execute_plan(host, args).await;
            outcome.record.id = tool_id.to_string();
            if outcome.record.ok {
                if let Ok(new_arc) = LessonArc::from_plan(args, arc.as_ref()) {
                    *arc = Some(new_arc);
                }
            }
            outcome
        }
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
                            build: None,
                        },
                        updated_explainer: None,
                        library_changed: false,
                    }
                }
                Err(msg) => tool_error_outcome(tool_id, tool_name, &msg),
            }
        }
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
                                build: None,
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
                        build: None,
                    },
                    updated_explainer: None,
                    library_changed: true,
                },
                Err(err) => tool_error_outcome(tool_id, tool_name, &err.to_string()),
            },
            Err(msg) => tool_error_outcome(tool_id, tool_name, &msg),
        },
        TOOL_SHOW => match parse_show_args(args) {
            Ok(req) => {
                let summary = if let Some(ref art) = req.artifact {
                    format!("Showed \"{art}\"")
                } else if let Some(slide) = req.slide {
                    format!("Turned to slide {slide}")
                } else if let Some(ref point) = req.point {
                    format!("Pointed at \"{point}\"")
                } else if let Some(ref view) = req.view {
                    format!("Switched to {view}")
                } else {
                    "Updated stage".to_string()
                };
                match host.show(req).await {
                    Ok(res) => ToolOutcome {
                        compact_json: json!({
                            "ok": true,
                            "state": res.state,
                            "outcome": res.outcome,
                        })
                        .to_string(),
                        record: ToolCallRecord {
                            id: tool_id.to_string(),
                            name: tool_name.to_string(),
                            summary,
                            explainer_id: None,
                            ok: true,
                            build: None,
                        },
                        updated_explainer: None,
                        library_changed: false,
                    },
                    Err(msg) => tool_error_outcome(tool_id, tool_name, &msg),
                }
            }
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
                            build: None,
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
                    let html = truncate_html(&read_res.html, MAX_GET_EXPLAINER_HTML_BYTES);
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
                            build: None,
                        },
                        updated_explainer: None,
                        library_changed: false,
                    }
                }
                Err(err) => tool_error_outcome(tool_id, tool_name, &err.to_string()),
            },
            Err(msg) => tool_error_outcome(tool_id, tool_name, &msg),
        },
        TOOL_READ_CONVERSATION => match parse_read_conversation_args(args) {
            Ok((conversation_id, around, window)) => {
                match host.read_conversation(&conversation_id, around.as_deref(), window).await {
                    Ok(chat) => read_only_outcome(
                        tool_id,
                        tool_name,
                        format!("Read earlier chat \"{}\"", chat.title),
                        json!({ "ok": true, "chat": chat }),
                    ),
                    Err(err) => tool_error_outcome(tool_id, tool_name, &err.to_string()),
                }
            }
            Err(msg) => tool_error_outcome(tool_id, tool_name, &msg),
        },
        TOOL_SEARCH_CONVERSATIONS => match parse_search_conversations_args(args) {
            Ok((query, explainer_id, limit)) => {
                match host
                    .search_conversations(query.as_deref(), explainer_id.as_deref(), limit)
                    .await
                {
                    Ok(chats) => read_only_outcome(
                        tool_id,
                        tool_name,
                        format!("Found {} earlier chat(s)", chats.len()),
                        json!({ "ok": true, "count": chats.len(), "chats": chats }),
                    ),
                    Err(err) => tool_error_outcome(tool_id, tool_name, &err.to_string()),
                }
            }
            Err(msg) => tool_error_outcome(tool_id, tool_name, &msg),
        },
        TOOL_SAVE_LEARNER_PROFILE => match parse_save_learner_profile_args(args) {
            Ok(req) => {
                let exam_date = req.exam_date.clone();
                let exam_changed = exam_date.is_some();
                match host.save_learner_profile(req).await {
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
                            "examDate": exam_date,
                        })
                        .to_string(),
                        record: ToolCallRecord {
                            id: tool_id.to_string(),
                            name: tool_name.to_string(),
                            summary: match exam_date.as_deref() {
                                Some("") => "Cleared exam target date".to_string(),
                                Some(d) => format!("Saved exam target date ({d})"),
                                None => format!("Saved learner profile ({})", profile.who),
                            },
                            explainer_id: None,
                            ok: true,
                            build: None,
                        },
                        updated_explainer: None,
                        library_changed: exam_changed,
                    },
                    Err(err) => tool_error_outcome(tool_id, tool_name, &err),
                }
            }
            Err(msg) => tool_error_outcome(tool_id, tool_name, &msg),
        },
        TOOL_LOG_MASTERY => match parse_log_mastery_args(args) {
            Ok(req) => match host.log_mastery(req).await {
                Ok(res) => ToolOutcome {
                    compact_json: json!({
                        "ok": true,
                        "explainerId": res.explainer_id,
                        "masteryScore": res.mastery_score,
                        "misconceptionsRecorded": res.misconceptions_recorded,
                        "misconceptionsResolved": res.misconceptions_resolved,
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
                        build: None,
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

/// The detail goes to the model and the log. The record the learner's screen reads carries none.
pub(crate) fn tool_error_outcome(tool_id: &str, tool_name: &str, error_msg: &str) -> ToolOutcome {
    warn!(tool = %tool_name, error = %error_msg, "tool call failed");
    let mut result = json!({ "ok": false, "error": error_msg });
    if artifact_family(tool_name, None).is_some() {
        result["canvas"] = json!("unchanged: nothing was saved. Do not tell the learner it was built unless a retry returns ok.");
    }
    ToolOutcome {
        compact_json: result.to_string(),
        record: ToolCallRecord {
            id: tool_id.to_string(),
            name: tool_name.to_string(),
            summary: "Not saved".to_string(),
            explainer_id: None,
            ok: false,
            build: None,
        },
        updated_explainer: None,
        library_changed: false,
    }
}

pub(crate) fn truncate_html(input: &str, max_bytes: usize) -> String {
    let input = crate::sanitizer::without_compiled_stages(input);
    let input = input.as_str();
    let kept = truncate_utf8(input, max_bytes);
    if kept.len() == input.len() {
        return input.to_string();
    }
    format!("{kept}<!-- truncated at {} bytes -->", kept.len())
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
    Draft {
        key: String,
        tool: Option<String>,
        chunk: String,
    },
}

const EXTERNAL_EXPLAINER_PROTOCOL_NOTE: &str = "\n\n\
HOW YOU ACT HERE\n\
You run inside Didactum's tutor runtime. Host shell, filesystem, browser and MCP tools are off: never call one (except `read_file` on a staged attachment path listed under Current Learner Message).\n\
Didactum's own tools are live. Call one by writing a tag in your reply:\n\
<didactum_tool>{\"name\":\"<tool>\",\"arguments\":{...}}</didactum_tool>\n\
- Tags run in the order written, after your reply ends. For a lesson: `plan` first, then the step's artifact.\n\
- A board is a <stage> block, as described above. Every other artifact is `make`.\n\
- Never wrap a tag in a code fence. Inside JSON strings escape every double quote, backslash and newline.\n\
- No tool result comes back in this turn. Never say something was built or saved; say what the learner can do with it. The `kit` and `packs` playbooks are printed below, so do not call `load_skill`. The library is under Current Library Context: use its exact ids.\n\
\n\
TOOLS (JSON Schema)\n";

fn external_protocol_note(mcp_tools: &[&str]) -> String {
    if mcp_tools.is_empty() {
        return EXTERNAL_EXPLAINER_PROTOCOL_NOTE.to_string();
    }
    let list = mcp_tools.join(", ");
    EXTERNAL_EXPLAINER_PROTOCOL_NOTE.replace(
        "Host shell, filesystem, browser and MCP tools are off: never call one (except `read_file` on a staged attachment path listed under Current Learner Message).",
        &format!(
            "Host shell, filesystem and browser tools are off: never call one. Your only live Didactum MCP tools are: {list} (never call any other MCP tool; use <didactum_tool> tags and <stage> blocks below to plan and make artifacts)."
        ),
    )
}

/// Normalized visual attachment image extracted from [`ProcessedAttachment::image_data_uris`] for
/// multimodal external CLI providers (`claude` stream-json image blocks, `agy` isolated attachment
/// staging).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExternalImage {
    pub filename: String,
    pub media_type: String,
    pub base64_data: String,
}

/// Extracts all valid normalized base64 images (photos, converted HEICs, rendered scanned PDF
/// pages) from `attachments` so external CLI backends can inspect them visually alongside OCR.
pub fn extract_external_images(attachments: &[ProcessedAttachment]) -> Vec<ExternalImage> {
    let mut out = Vec::new();
    for att in attachments {
        let total = att.image_data_uris.len();
        for (idx, uri) in att.image_data_uris.iter().enumerate() {
            let trimmed = uri.trim();
            if !crate::media::is_valid_image_data_uri(trimmed) {
                continue;
            }
            let Some(rest) = trimmed.strip_prefix("data:") else {
                continue;
            };
            let Some((media_type, b64)) = rest.split_once(";base64,") else {
                continue;
            };
            let label = if total > 1 {
                format!("{} (page {})", att.filename, idx + 1)
            } else {
                att.filename.clone()
            };
            out.push(ExternalImage {
                filename: label,
                media_type: media_type.trim().to_string(),
                base64_data: b64.trim().to_string(),
            });
        }
    }
    out
}

const DIDACTUM_TOOL_OPEN_TAG: &str = "<didactum_tool>";
const DIDACTUM_TOOL_CLOSE_TAG: &str = "</didactum_tool>";

const TRUNCATED_TOOL_BLOCK_NOTE: &str =
    "_(A Didactum library action was cut off before finishing, so that change was not applied. Ask me to retry and I will complete it.)_";

/// A structured Didactum action extracted from an external CLI response stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExternalAction {
    /// `<didactum_tool>{"name":"...","arguments":{...}}</didactum_tool>` payload routed through `execute_tool`.
    DidactumTool(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ExternalRouteKey {
    DidactumTool,
    Stage,
}

const EXTERNAL_ROUTES: &[stage::Route<ExternalRouteKey>] = &[
    stage::Route {
        key: ExternalRouteKey::DidactumTool,
        open: &["<didactum_tool"],
        close: &[DIDACTUM_TOOL_CLOSE_TAG],
        stream: false,
        swallow_stray_close: false,
        nestable: false,
    },
    stage::Route {
        key: ExternalRouteKey::Stage,
        open: &["<stage"],
        close: &["</stage>"],
        stream: true,
        swallow_stray_close: true,
        nestable: false,
    },
];

/// Finished `<stage>` session data ready for single-file `explainers/<id>/v<n>/index.html` storage.
pub(crate) struct StageCapture {
    pub edit_target: Option<String>,
    pub session: stage::Session,
    pub seeded_from_prior: bool,
    pub truth_errors: Vec<stage::Finding>,
}

/// Extracts recent `@form` identifiers from the active prior stage and recent history so Tier 2
/// can nudge the tutor to vary forms across boards.
fn extract_recent_forms(
    active_prior_stage: Option<&(String, String, String)>,
    history: &[ChatMessage],
) -> Vec<String> {
    let mut forms = Vec::new();
    let mut push_from_text = |text: &str| {
        for line in text.lines() {
            let trimmed = line.trim();
            if let Some(rest) = trimmed.strip_prefix('@') {
                let tok = rest.split_whitespace().next().unwrap_or("");
                if !tok.is_empty()
                    && !tok.eq_ignore_ascii_case("end")
                    && !tok.eq_ignore_ascii_case("form")
                    && stage::registry().get(tok).is_some()
                    && !forms.iter().any(|f: &String| f == tok)
                {
                    forms.push(tok.to_string());
                }
            }
        }
    };
    if let Some((_, _, src)) = active_prior_stage {
        push_from_text(src);
    }
    for msg in history.iter().rev().take(6) {
        if msg.role == "assistant" {
            push_from_text(&msg.content);
        }
    }
    forms.truncate(6);
    forms
}

/// Expand adjacent single-letter variables (`ab` -> `a*b`) inside a math segment.
fn expand_math_segment(segment: &str, single_vars: &std::collections::BTreeSet<char>) -> String {
    let base = segment.replace("\\cdot", "*").replace("\\times", "*");
    if single_vars.len() < 2 {
        return base;
    }
    let mut expanded = String::with_capacity(base.len() + 4);
    let chars: Vec<char> = base.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i].is_ascii_alphabetic() {
            let start = i;
            while i < chars.len() && chars[i].is_ascii_alphabetic() {
                i += 1;
            }
            let word: String = chars[start..i].iter().collect();
            let next_is_call = chars.get(i) == Some(&'(');
            let is_builtin = matches!(
                word.as_str(),
                "sin" | "cos" | "tan" | "log" | "ln" | "exp" | "abs" | "sqrt" | "pi"
            );
            if !next_is_call
                && !is_builtin
                && word.len() >= 2
                && word.chars().all(|c| single_vars.contains(&c))
            {
                for (idx, c) in word.chars().enumerate() {
                    if idx > 0 {
                        expanded.push('*');
                    }
                    expanded.push(c);
                }
            } else {
                expanded.push_str(&word);
            }
        } else {
            expanded.push(chars[i]);
            i += 1;
        }
    }
    expanded
}

/// Normalizes simple LaTeX math notation inside a quoted `write`/`step` line while preserving
/// `$...$` delimiters so `truth::cas` can decide annotated lines on their `$...$` span.
fn normalize_stage_math_line(raw: &str, single_vars: &std::collections::BTreeSet<char>) -> String {
    let Some(q1) = raw.find('"') else {
        return raw.replace("\\cdot", "*").replace("\\times", "*");
    };
    let Some(rel_q2) = raw[q1 + 1..].find('"') else {
        return raw.replace("\\cdot", "*").replace("\\times", "*");
    };
    let q2 = q1 + 1 + rel_q2;
    let body = &raw[q1 + 1..q2];
    let normalized = if body.contains('$') {
        let mut out = String::with_capacity(body.len() + 4);
        let bytes = body.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'$' {
                let dlen = if i + 1 < bytes.len() && bytes[i + 1] == b'$' { 2 } else { 1 };
                let start = i + dlen;
                let mut j = start;
                let mut end = None;
                while j + dlen <= bytes.len() {
                    if (dlen == 2 && bytes[j] == b'$' && bytes[j + 1] == b'$')
                        || (dlen == 1 && bytes[j] == b'$')
                    {
                        end = Some(j);
                        break;
                    }
                    j += 1;
                }
                if let Some(e) = end {
                    out.push_str(&body[i..start]);
                    out.push_str(&expand_math_segment(&body[start..e], single_vars));
                    out.push_str(&body[e..e + dlen]);
                    i = e + dlen;
                    continue;
                }
            }
            let ch = body[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
        out
    } else {
        expand_math_segment(body, single_vars)
    };
    format!("{}\"{normalized}\"{}", &raw[..q1], &raw[q2 + 1..])
}

fn collect_single_letter_vars_in(text: &str, out: &mut std::collections::BTreeSet<char>) {
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i].is_ascii_alphabetic() {
            let start = i;
            while i < chars.len() && chars[i].is_ascii_alphabetic() {
                i += 1;
            }
            if i - start == 1 {
                out.insert(chars[start]);
            }
        } else {
            i += 1;
        }
    }
}

fn collect_single_letter_vars(raw: &str, out: &mut std::collections::BTreeSet<char>) {
    if let Some(q1) = raw.find('"') {
        if let Some(rel_q2) = raw[q1 + 1..].find('"') {
            let body = &raw[q1 + 1..q1 + 1 + rel_q2];
            if body.contains('$') {
                let bytes = body.as_bytes();
                let mut i = 0;
                while i < bytes.len() {
                    if bytes[i] == b'$' {
                        let dlen = if i + 1 < bytes.len() && bytes[i + 1] == b'$' { 2 } else { 1 };
                        let start = i + dlen;
                        let mut j = start;
                        let mut end = None;
                        while j + dlen <= bytes.len() {
                            if (dlen == 2 && bytes[j] == b'$' && bytes[j + 1] == b'$')
                                || (dlen == 1 && bytes[j] == b'$')
                            {
                                end = Some(j);
                                break;
                            }
                            j += 1;
                        }
                        if let Some(e) = end {
                            collect_single_letter_vars_in(&body[start..e], out);
                            i = e + dlen;
                            continue;
                        }
                    }
                    i += 1;
                }
            } else {
                collect_single_letter_vars_in(body, out);
            }
        }
    }
}

/// Pre-flight Class-B Truth Kernel verification for Stage/Sheet scripts (`crates/truth`).
///
/// Validates:
/// - `mark <id> lie` math proof chains (`truth::verify_math_lie` via `verify_batch`)
/// - Molecular formula vs SMILES / element validity (`truth::verify_formula_match`, `truth::is_valid_element`)
/// - Chemical reaction stoichiometry (`truth::verify_equation_balance`)
/// - SI unit dimensional consistency & conversions (`truth::verify_equation_units`)
/// - Explicit `eq`/`assert`/`verify`/`conserve`/`bet` claims
///
/// Returns 1-indexed line-numbered repair errors before broken claims reach the learner.
pub fn verify_stage_truth(source: &str) -> Vec<stage::Finding> {
    let raw_lines: Vec<&str> = source.lines().collect();
    let has_lie_directive = raw_lines.iter().any(|l| {
        let t = l.trim();
        t.starts_with("mark ") && t.split_whitespace().any(|w| w.eq_ignore_ascii_case("lie"))
    });

    let mut findings = Vec::new();
    let mut normalized_lines: Vec<String> = Vec::with_capacity(raw_lines.len());
    let mut active_form: Option<String> = None;
    let mut single_vars = std::collections::BTreeSet::new();

    for (idx, &raw) in raw_lines.iter().enumerate() {
        let line_no = idx + 1;
        let trimmed = raw.trim();

        if let Some(rest) = trimmed.strip_prefix('@') {
            let tok = rest.split_whitespace().next().unwrap_or("");
            if tok.eq_ignore_ascii_case("end") {
                active_form = None;
            } else if !tok.is_empty() && !tok.eq_ignore_ascii_case("board") {
                active_form = Some(tok.to_ascii_lowercase());
            }
            normalized_lines.push(String::new());
            continue;
        }

        if let Some(form) = active_form.as_deref() {
            if form == "chem.molecule" {
                let parts: Vec<&str> = trimmed.split_whitespace().collect();
                if parts.first().is_some_and(|w| w.eq_ignore_ascii_case("atom")) && parts.len() >= 3
                {
                    let elem = parts[2];
                    if !truth::is_valid_element(elem) {
                        findings.push(stage::Finding {
                            severity: stage::Severity::Error,
                            line: line_no as u32,
                            message: format!(
                                "Line {line_no}: unknown chemical element `{elem}` in `@chem.molecule`. Repair: use a valid IUPAC element symbol."
                            ),
                        });
                    }
                    normalized_lines.push(String::new());
                    continue;
                }
                let first_lower = parts
                    .first()
                    .map(|s| s.to_ascii_lowercase())
                    .unwrap_or_default();
                if matches!(first_lower.as_str(), "formula" | "mol" | "molecule" | "smiles") {
                    normalized_lines.push(raw.to_string());
                    continue;
                }
            }
            normalized_lines.push(String::new());
            continue;
        }

        let verb = trimmed
            .split_whitespace()
            .next()
            .unwrap_or("")
            .to_ascii_lowercase();
        if truth::classify_line(raw) != truth::TruthClass::ClassB {
            if has_lie_directive && matches!(verb.as_str(), "write" | "step" | "put") {
                normalized_lines.push(raw.to_string());
            } else {
                normalized_lines.push(String::new());
            }
            continue;
        }
        let should_verify = match verb.as_str() {
            "write" | "step" | "mark" => has_lie_directive,
            "eq" | "assert" | "verify" | "check" | "chem" | "rxn" | "reaction" | "balance"
            | "formula" | "mol" | "molecule" | "smiles" | "unit" | "units" | "dim" | "convert"
            | "conserve" | "conservation" | "bet" | "compute" | "readout" | "steepest" => true,
            _ => false,
        };
        if should_verify {
            if matches!(verb.as_str(), "write" | "step") {
                collect_single_letter_vars(raw, &mut single_vars);
                normalized_lines.push(normalize_stage_math_line(raw, &single_vars));
            } else {
                normalized_lines.push(raw.to_string());
            }
        } else {
            normalized_lines.push(String::new());
        }
    }

    let refs: Vec<&str> = normalized_lines.iter().map(String::as_str).collect();
    let report = truth::verify_batch(&refs);
    for verdict in report.refutations {
        if let truth::TruthVerdict::Refuted {
            line,
            reason,
            expected,
            got,
            fix_hint,
        } = verdict
        {
            findings.push(stage::Finding {
                severity: stage::Severity::Error,
                line: line as u32,
                message: format!(
                    "Line {line}: {reason} (expected {expected}, got {got}). Repair: {fix_hint}"
                ),
            });
        }
    }

    findings
}

fn stage_repair_request(errors: &str) -> String {
    format!(
        "Your <stage> script failed Truth Kernel Class-B verification and was NOT shown to the learner:\n{errors}\n\nFix the cited line(s) and emit a corrected <stage> block."
    )
}

fn prior_stage_from_read(
    read: Option<&crate::tools::ExplainerReadResult>,
) -> Option<(String, String, String)> {
    let read = read?;
    let src = stage::page::extract_stage_source(&read.html)?;
    Some((
        read.detail.summary.id.clone(),
        read.detail.summary.slug.clone(),
        src,
    ))
}

fn parse_stage_attrs(attrs: &str) -> (Option<String>, Option<String>) {
    let mut edit_target = None;
    let mut explicit_id = None;
    for raw_tok in attrs.split_whitespace() {
        let tok = raw_tok.trim();
        if let Some(val) = tok
            .strip_prefix("edit:")
            .or_else(|| tok.strip_prefix("edit="))
        {
            let clean = val.trim_matches(['"', '\'']);
            if !clean.is_empty() {
                edit_target = Some(clean.to_string());
                if explicit_id.is_none() {
                    explicit_id = Some(clean.to_string());
                }
            }
        } else if let Some(val) = tok.strip_prefix("id=").or_else(|| tok.strip_prefix("id:")) {
            let clean = val.trim_matches(['"', '\'']);
            if !clean.is_empty() {
                explicit_id = Some(clean.to_string());
            }
        }
    }
    (edit_target, explicit_id)
}

fn session_has_bet_gate(session: &stage::Session) -> bool {
    session
        .scene()
        .iter()
        .any(|(_, op)| matches!(op, stage::Op::Gate { .. } | stage::Op::Mark { hidden: true, .. }))
}

pub(crate) fn stage_session_title(session: &stage::Session) -> String {
    session
        .scene()
        .iter()
        .rev()
        .find_map(|(_, op)| match op {
            stage::Op::Scene { title } if !title.trim().is_empty() => Some(title.trim().to_string()),
            _ => None,
        })
        .unwrap_or_else(|| "Live Stage".to_string())
}

fn emit_stage_delta(
    event_tx: &mpsc::UnboundedSender<TutorStreamEvent>,
    conv_id: &str,
    delta: &stage::StageDelta,
    bet_gate: bool,
) {
    if let Ok(json_delta) = serde_json::to_value(delta) {
        let _ = event_tx.send(TutorStreamEvent::StageOps {
            conversation_id: conv_id.to_string(),
            delta: json_delta,
            bet_gate,
        });
    }
}

/// Strips only inline `[phrase]{anchor}` timing markers while preserving ordinary brackets like `[0, 1]`.
fn strip_stage_say_markers(text: &str) -> String {
    let mut clean = String::with_capacity(text.len());
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'[' {
            if let Some(rel_close) = text[i + 1..].find(']') {
                let phrase_end = i + 1 + rel_close;
                let phrase = &text[i + 1..phrase_end];
                if !phrase.contains('[') && text[phrase_end + 1..].starts_with('{') {
                    if let Some(rel_brace) = text[phrase_end + 2..].find('}') {
                        clean.push_str(phrase);
                        i = phrase_end + 2 + rel_brace + 1;
                        continue;
                    }
                }
            }
        }
        let ch = text[i..].chars().next().unwrap();
        clean.push(ch);
        i += ch.len_utf8();
    }
    clean
}

fn stage_session_summary(session: &stage::Session, title: &str) -> String {
    let mut parts: Vec<String> = Vec::new();
    for (_, op) in session.scene() {
        let candidate = match op {
            stage::Op::Say { text, .. } => strip_stage_say_markers(text),
            stage::Op::Text { text, .. } => text.clone(),
            stage::Op::Put { label, .. } => label.clone(),
            _ => continue,
        };
        let trimmed = candidate.trim();
        if trimmed.is_empty() || trimmed.eq_ignore_ascii_case(title) {
            continue;
        }
        if !parts.iter().any(|p| p.eq_ignore_ascii_case(trimmed)) {
            parts.push(trimmed.to_string());
        }
        if parts.len() >= 4 {
            break;
        }
    }
    if parts.is_empty() {
        return format!("Interactive board: {title}");
    }
    let joined = parts.join(" · ");
    if joined.chars().count() > 140 {
        let mut s: String = joined.chars().take(139).collect();
        s.push('…');
        s
    } else {
        joined
    }
}

async fn persist_stage_capture(
    host: &dyn TutorHost,
    event_tx: &mpsc::UnboundedSender<TutorStreamEvent>,
    conv_id: &str,
    mut capture: StageCapture,
    lang: &str,
    arc: &mut Option<LessonArc>,
) -> Option<(String, bool)> {
    if capture.session.log().is_empty() {
        return None;
    }
    // If `<stage edit:ID>` targeted a saved stage that wasn't already preloaded, merge the
    // prior source ahead of the changed lines so edits patch rather than wipe the lesson.
    // If the target exists in the library but is NOT a stage lesson (e.g. a Study Kit), clear
    // `edit_target` so we create a new stage lesson instead of overwriting/renaming the kit.
    if !capture.seeded_from_prior {
        if let Some(target) = capture.edit_target.as_deref() {
            if let Ok(existing) = host.get_explainer(target).await {
                if let Some(prior_src) = stage::page::extract_stage_source(&existing.html) {
                    let mut merged = stage::Session::new(capture.session.stage_id());
                    let _ = merged.feed(&prior_src);
                    let _ = merged.finish();
                    let _ = merged.feed(capture.session.source());
                    let _ = merged.finish();
                    capture.session = merged;
                } else {
                    capture.edit_target = None;
                }
            }
        }
    }
    // A board that waits on a gate or a hidden lie is finished by the learner, not by chat.
    let gated = session_has_bet_gate(&capture.session);
    // Another try at the board they have not answered is its next version, not a second one.
    if capture.edit_target.is_none() && gated {
        capture.edit_target = arc.as_ref().and_then(|a| {
            a.steps
                .iter()
                .find(|s| s.kind == "board" && s.done.is_none() && !s.passive)
                .and_then(|s| s.artifact_id.clone())
        });
    }
    let title = stage_session_title(&capture.session);
    let dir = resolve_locale(lang).dir();
    let html = stage::page::stage_html(&capture.session, &title, lang, dir);
    let summary = stage_session_summary(&capture.session, &title);
    // A new version of a saved board never stands for another step of the plan.
    let is_edit = capture.edit_target.is_some();
    match host
        .save_stage_session(SaveStageSessionRequest {
            edit_target: capture.edit_target,
            stage_id: capture.session.stage_id().to_string(),
            title,
            html,
            lang: lang.to_string(),
            summary,
        })
        .await
    {
        Ok(Some(res)) => {
            let unplanned = |a: &&mut LessonArc| {
                !is_edit && !a.steps.iter().any(|s| s.artifact_id.as_deref() == Some(res.explainer_id.as_str()))
            };
            if let Some(arc_ref) = arc.as_mut().filter(unplanned) {
                if let Some(idx) = arc_ref.next_unmade() {
                    if arc_ref.steps[idx].kind == "board" {
                        if idx > 0 {
                            let prev = &arc_ref.steps[idx - 1];
                            let prev_html = if prev.kind == "lesson" && !prev.passive {
                                match prev.artifact_id.as_deref() {
                                    Some(id) => host.get_explainer(id).await.ok().map(|r| r.html),
                                    None => None,
                                }
                            } else {
                                None
                            };
                            if arc_ref.can_advance_past_passive(idx - 1, prev_html.as_deref()) {
                                arc_ref.complete_passive_step(idx - 1);
                            }
                        }
                        arc_ref.mark_made_with_passive(idx, &res.explainer_id, !gated);
                        host.save_arc(arc_ref).await;
                    }
                }
            }
            let _ = event_tx.send(TutorStreamEvent::ExplainerUpdated {
                conversation_id: conv_id.to_string(),
                explainer_id: res.explainer_id.clone(),
                slug: res.slug,
                version: res.version,
            });
            let _ = event_tx.send(TutorStreamEvent::LibraryChanged {
                conversation_id: conv_id.to_string(),
            });
            Some((res.explainer_id, gated))
        }
        Ok(None) => None,
        Err(err) => {
            warn!(conversation_id = %conv_id, error = %err, "failed to persist live stage session");
            None
        }
    }
}

/// Streaming filter backed by `stage::TagRouter` that passes visible tutor prose straight through,
/// captures `<didactum_tool>` blocks whole, and streams `<stage>` blocks
/// incrementally through `stage::Session` (deduplicating identical consecutive `<stage>` blocks)
/// with zero `<stage>` text leaking into chat.
pub struct ExternalActionFilter {
    /// No tag means anything: a plain chat has no board and no tools.
    off: bool,
    router: stage::TagRouter<ExternalRouteKey>,
    deduper: stage::StageBlockDeduper,
    stage_session: stage::Session,
    prior_stage: Option<(String, String, String)>,
    stage_seeded_ops: usize,
    stage_seeded_from_prior: bool,
    edit_target: Option<String>,
    stage_default_id: String,
    stage_started: bool,
    actions: Vec<ExternalAction>,
    visible: String,
    drafts: crate::sketch::DraftTracker,
    draft_n: u32,
    draft_fed: usize,
    draft_out: Vec<TutorStreamEvent>,
    conversation_id: String,
}

impl std::fmt::Debug for ExternalActionFilter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExternalActionFilter")
            .field("visible_len", &self.visible.len())
            .field("actions", &self.actions.len())
            .field("stage_ops", &self.stage_session.log().len())
            .finish()
    }
}

impl Default for ExternalActionFilter {
    fn default() -> Self {
        Self::new()
    }
}

impl ExternalActionFilter {
    pub fn new() -> Self {
        Self::with_stage_id("stage-live")
    }

    pub fn with_stage_id(stage_id: impl Into<String>) -> Self {
        let sid = stage_id.into();
        Self {
            off: false,
            router: stage::TagRouter::new(EXTERNAL_ROUTES),
            deduper: stage::StageBlockDeduper::new(),
            stage_session: stage::Session::new(sid.clone()),
            prior_stage: None,
            stage_seeded_ops: 0,
            stage_seeded_from_prior: false,
            edit_target: None,
            stage_default_id: sid,
            stage_started: false,
            actions: Vec::new(),
            visible: String::new(),
            drafts: crate::sketch::DraftTracker::new(),
            draft_n: 0,
            draft_fed: 0,
            draft_out: Vec::new(),
            conversation_id: String::new(),
        }
    }

    pub fn with_conversation(mut self, id: &str) -> Self {
        self.conversation_id = id.to_string();
        self
    }

    /// Pass every byte through, tags included.
    pub fn pass_through(mut self, off: bool) -> Self {
        self.off = off;
        self
    }

    /// Route `<didactum_tool>` actions while passing `<stage>` blocks through as ordinary text.
    pub fn without_stage(mut self, without: bool) -> Self {
        if without {
            self.router = stage::TagRouter::new(&EXTERNAL_ROUTES[..1]);
        }
        self
    }

    pub fn take_drafts(&mut self) -> Vec<TutorStreamEvent> {
        std::mem::take(&mut self.draft_out)
    }

    pub fn with_prior_stage(mut self, prior: Option<(String, String, String)>) -> Self {
        self.prior_stage = prior;
        self
    }

    /// Feeds the next streamed text chunk and invokes `emit` with any newly confirmed visible text.
    /// Any `<stage>` block is stripped from visible text without leaking.
    pub fn push(&mut self, chunk: &str, emit: impl FnMut(String)) {
        self.push_with_stage(chunk, emit, |_, _| {});
    }

    /// Feeds the next streamed text chunk, emitting visible chat prose to `emit_text` and live
    /// line-by-line `StageDelta`s (plus `bet_gate` flag) to `emit_stage` before `</stage>` closes.
    pub fn push_with_stage(
        &mut self,
        chunk: &str,
        mut emit_text: impl FnMut(String),
        mut emit_stage: impl FnMut(&stage::StageDelta, bool),
    ) {
        if chunk.is_empty() {
            return;
        }
        if self.off {
            self.visible.push_str(chunk);
            emit_text(chunk.to_string());
            return;
        }
        let mut pieces = Vec::new();
        self.router.push(chunk, &mut pieces);
        self.dispatch_pieces(pieces, &mut emit_text, &mut emit_stage);
        if let Some((key, body)) = self.router.open_body() {
            let spec = match key {
                ExternalRouteKey::DidactumTool => Some(("", 1)),
                ExternalRouteKey::Stage => None,
            };
            if let Some((tool, base)) = spec {
                if let Some(delta) = body.get(self.draft_fed..) {
                    let draft_id = format!("{}-d{}", self.stage_default_id, self.draft_n);
                    if let Some(ev) =
                        self.drafts.push(&self.conversation_id, &draft_id, tool, base, delta)
                    {
                        self.draft_out.push(ev);
                    }
                    self.draft_fed = body.len();
                }
            }
        }
    }

    fn dispatch_pieces(
        &mut self,
        pieces: Vec<stage::Piece<ExternalRouteKey>>,
        emit_text: &mut impl FnMut(String),
        emit_stage: &mut impl FnMut(&stage::StageDelta, bool),
    ) {
        for piece in pieces {
            match piece {
                stage::Piece::Text(t) => {
                    if !t.is_empty() {
                        self.deduper.note_text(&t);
                        self.visible.push_str(&t);
                        emit_text(t);
                    }
                }
                stage::Piece::Open(ExternalRouteKey::Stage, attrs) => {
                    let (edit, explicit_id) = parse_stage_attrs(&attrs);
                    let is_new_stage_id = self.stage_started
                        && explicit_id
                            .as_deref()
                            .is_some_and(|id| id != self.stage_session.stage_id());
                    if !self.stage_started || is_new_stage_id {
                        let sid = explicit_id.unwrap_or_else(|| self.stage_default_id.clone());
                        let mut session = stage::Session::new(sid);
                        let mut seeded = false;
                        if let Some(target) = edit.as_deref() {
                            if let Some((pid, pslug, psrc)) = self.prior_stage.as_ref() {
                                if target == pid || target == pslug {
                                    let _ = session.feed(psrc);
                                    let _ = session.finish();
                                    seeded = true;
                                }
                            }
                        }
                        self.stage_seeded_ops = session.log().len();
                        self.stage_seeded_from_prior = seeded;
                        self.stage_session = session;
                        self.edit_target = edit;
                        self.stage_started = true;
                    }
                    self.deduper.open();
                }
                stage::Piece::Open(ExternalRouteKey::DidactumTool, _) => {
                    self.draft_n = self.draft_n.saturating_add(1);
                    self.draft_fed = 0;
                }
                stage::Piece::Inner(ExternalRouteKey::Stage, body) => {
                    let session = &mut self.stage_session;
                    self.deduper.push(&body, |raw| {
                        let deltas = session.feed(raw);
                        if !deltas.is_empty() {
                            let bet_gate = session_has_bet_gate(session);
                            for delta in &deltas {
                                emit_stage(delta, bet_gate);
                            }
                        }
                    });
                }
                stage::Piece::Inner(..) => {}
                stage::Piece::Close(ExternalRouteKey::DidactumTool, payload) => {
                    if !payload.trim().is_empty() {
                        self.actions.push(ExternalAction::DidactumTool(payload));
                    }
                }
                stage::Piece::Close(ExternalRouteKey::Stage, _) => {
                    let session = &mut self.stage_session;
                    let dup = self.deduper.close(|raw| {
                        let deltas = session.feed(raw);
                        let bet_gate = session_has_bet_gate(session);
                        for delta in &deltas {
                            emit_stage(delta, bet_gate);
                        }
                    });
                    if !dup {
                        let deltas = session.finish();
                        if !deltas.is_empty() {
                            let bet_gate = session_has_bet_gate(session);
                            for delta in &deltas {
                                emit_stage(delta, bet_gate);
                            }
                        }
                    }
                }
                stage::Piece::Unclosed(ExternalRouteKey::DidactumTool, payload) => {
                    warn!(
                        tag = DIDACTUM_TOOL_OPEN_TAG,
                        dropped_bytes = payload.len(),
                        "external CLI stream ended inside an unclosed action block"
                    );
                    let note = if self.visible.trim().is_empty() {
                        TRUNCATED_TOOL_BLOCK_NOTE.to_string()
                    } else {
                        format!("\n\n{TRUNCATED_TOOL_BLOCK_NOTE}")
                    };
                    self.visible.push_str(&note);
                    emit_text(note);
                }
                stage::Piece::Unclosed(ExternalRouteKey::Stage, _) => {
                    if !self.deduper.finish_unclosed() {
                        let deltas = self.stage_session.finish();
                        if !deltas.is_empty() {
                            let bet_gate = session_has_bet_gate(&self.stage_session);
                            for delta in &deltas {
                                emit_stage(delta, bet_gate);
                            }
                        }
                    }
                }
            }
        }
    }

    /// Flushes any trailing buffered visible text once the stream completes.
    pub fn finish(self, emit: impl FnMut(String)) -> (String, Vec<ExternalAction>) {
        let (visible, actions, _) = self.finish_with_stage(emit, |_, _| {});
        (visible, actions)
    }

    /// Flushes trailing visible text AND any unfinished `<stage>` line, returning the finished
    /// `StageCapture` when at least one op was emitted.
    pub(crate) fn finish_with_stage(
        mut self,
        mut emit_text: impl FnMut(String),
        mut emit_stage: impl FnMut(&stage::StageDelta, bool),
    ) -> (String, Vec<ExternalAction>, Option<StageCapture>) {
        let router = std::mem::replace(&mut self.router, stage::TagRouter::new(EXTERNAL_ROUTES));
        let mut pieces = Vec::new();
        router.finish(&mut pieces);
        self.dispatch_pieces(pieces, &mut emit_text, &mut emit_stage);
        let truth_errors = if self.stage_session.log().len() > self.stage_seeded_ops {
            verify_stage_truth(self.stage_session.source())
        } else {
            Vec::new()
        };
        let capture = (self.stage_session.log().len() > self.stage_seeded_ops).then_some(StageCapture {
            edit_target: self.edit_target,
            session: self.stage_session,
            seeded_from_prior: self.stage_seeded_from_prior,
            truth_errors,
        });
        (self.visible, self.actions, capture)
    }

    /// Flush only pending `<stage>` work on mid-turn cancel / error without emitting truncation
    /// notes or raw `<stage>` text into chat.
    pub(crate) fn finish_stage_on_interrupt(
        mut self,
        mut emit_stage: impl FnMut(&stage::StageDelta, bool),
    ) -> Option<StageCapture> {
        let router = std::mem::replace(&mut self.router, stage::TagRouter::new(EXTERNAL_ROUTES));
        let mut pieces = Vec::new();
        router.finish(&mut pieces);
        for piece in pieces {
            match piece {
                stage::Piece::Inner(ExternalRouteKey::Stage, body) => {
                    let session = &mut self.stage_session;
                    self.deduper.push(&body, |raw| {
                        let deltas = session.feed(raw);
                        if !deltas.is_empty() {
                            let bet_gate = session_has_bet_gate(session);
                            for delta in &deltas {
                                emit_stage(delta, bet_gate);
                            }
                        }
                    });
                }
                stage::Piece::Close(ExternalRouteKey::Stage, _) => {
                    let session = &mut self.stage_session;
                    let dup = self.deduper.close(|raw| {
                        let deltas = session.feed(raw);
                        let bet_gate = session_has_bet_gate(session);
                        for delta in &deltas {
                            emit_stage(delta, bet_gate);
                        }
                    });
                    if !dup {
                        let deltas = session.finish();
                        if !deltas.is_empty() {
                            let bet_gate = session_has_bet_gate(session);
                            for delta in &deltas {
                                emit_stage(delta, bet_gate);
                            }
                        }
                    }
                }
                stage::Piece::Unclosed(ExternalRouteKey::Stage, _)
                    if !self.deduper.finish_unclosed() =>
                {
                    let deltas = self.stage_session.finish();
                    if !deltas.is_empty() {
                        let bet_gate = session_has_bet_gate(&self.stage_session);
                        for delta in &deltas {
                            emit_stage(delta, bet_gate);
                        }
                    }
                }
                _ => {}
            }
        }
        let truth_errors = if self.stage_session.log().len() > self.stage_seeded_ops {
            verify_stage_truth(self.stage_session.source())
        } else {
            Vec::new()
        };
        (self.stage_session.log().len() > self.stage_seeded_ops).then_some(StageCapture {
            edit_target: self.edit_target,
            session: self.stage_session,
            seeded_from_prior: self.stage_seeded_from_prior,
            truth_errors,
        })
    }
}

pub(crate) fn parse_external_didactum_tool(raw_block: &str) -> Result<(String, Value), String> {
    let envelope = parse_tool_arguments(raw_block)
        .or_else(|err| {
            // Only a lesson write is worth repairing; a guessed library action is not.
            parse_tool_arguments(&repair_lesson_json(raw_block))
                .ok()
                .filter(|v| v.get("name").and_then(Value::as_str).is_some_and(is_lesson_write))
                .ok_or(err)
        })
        .map_err(|e| format!("Malformed <didactum_tool> JSON: {e}"))?;
    let raw_name = envelope
        .get("name")
        .or_else(|| envelope.get("tool"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "Missing non-empty string field 'name' in <didactum_tool> JSON".to_string())?;

    let explicit_args = envelope
        .get("arguments")
        .or_else(|| envelope.get("args"))
        .or_else(|| envelope.get("input"))
        .or_else(|| envelope.get("parameters"));

    let raw_args = match explicit_args {
        None => {
            // Recover flat tool envelopes like `{"name":"organize_library","action":"delete_item","explainer_id":"..."}`.
            let mut flat = serde_json::Map::new();
            if let Some(obj) = envelope.as_object() {
                for (k, v) in obj {
                    if k != "name" && k != "tool" {
                        flat.insert(k.clone(), v.clone());
                    }
                }
            }
            Value::Object(flat)
        }
        Some(Value::Null) => Value::Object(serde_json::Map::new()),
        Some(Value::Object(obj)) => Value::Object(obj.clone()),
        Some(Value::String(encoded)) => parse_tool_arguments(encoded)
            .map_err(|e| format!("Malformed 'arguments' JSON string for '{raw_name}': {e}"))?,
        Some(_) => {
            return Err(format!(
                "Field 'arguments' for '{raw_name}' must be a JSON object"
            ));
        }
    };

    Ok(normalize_external_tool_invocation(raw_name, raw_args))
}

fn normalize_external_tool_invocation(name: &str, args: Value) -> (String, Value) {
    let trimmed = name.trim();
    if trimmed == "update_explainer" {
        let mut org = args;
        if let Some(obj) = org.as_object_mut() {
            obj.entry("action".to_string())
                .or_insert_with(|| Value::String("update_item".to_string()));
        }
        return (TOOL_ORGANIZE_LIBRARY.to_string(), org);
    }
    (trimmed.to_string(), args)
}

const NOT_OFFERED: &str = "That is not available in this chat.";

/// Whether a chat outside study mode may run this call: `make`, for a kind its producers allow.
fn plain_may_call(style: &ChatStyle, tool: &str, args: &Value) -> bool {
    tool == TOOL_MAKE
        && args
            .get("kind")
            .and_then(Value::as_str)
            .is_some_and(|kind| producer_kinds(&style.producers).contains(&kind.trim()))
}

const PLAIN_TOOL_NOTE: &str = "\n\n\
Call `make` by writing a tag in your reply, never in a code fence:\n\
<didactum_tool>{\"name\":\"make\",\"arguments\":{...}}</didactum_tool>\n\
It runs after your reply ends and nothing comes back, so do not say that it was saved. Every other tool is off.\n\
TOOL (JSON Schema)\n";

const EXTERNAL_TOOL_NAMES: &[&str] = &[
    TOOL_CANCEL_BUILD,
    TOOL_LINK_CONCEPTS,
    TOOL_LOG_MASTERY,
    TOOL_MAKE,
    TOOL_ORGANIZE_LIBRARY,
    TOOL_PLAN,
    TOOL_SAVE_LEARNER_PROFILE,
    TOOL_SHOW,
];

#[allow(clippy::too_many_arguments)]
fn build_external_prompt_parts(
    system_prompt: &str,
    tier2_tail: &str,
    outline: &LibraryOutline,
    history: &[ChatMessage],
    user_text: &str,
    attachments: &[ProcessedAttachment],
    external_mcp_tools: &[&str],
    builds: bool,
    plain: Option<&ChatStyle>,
) -> (String, String) {
    let mut system_out = String::with_capacity(system_prompt.len() + 22_000);
    system_out.push_str(system_prompt);
    if let Some(style) = plain {
        let defs = producer_tool_definitions(&style.producers);
        if let [make] = defs.as_slice() {
            system_out.push_str(PLAIN_TOOL_NOTE);
            system_out.push_str(&serde_json::to_string(&make.function).unwrap_or_default());
        }
    } else {
        let note = external_protocol_note(external_mcp_tools);
        let defs = if builds {
            // The builder has the Study Kit; the chat only briefs it.
            system_out.push_str(&note.replace(
                "The `kit` and `packs` playbooks are printed below",
                "The `packs` playbook is printed below",
            ));
            foreground_tool_definitions()
        } else {
            system_out.push_str(&note);
            tutor_tool_definitions()
        };
        let selected: Vec<_> = defs
            .iter()
            .filter(|d| EXTERNAL_TOOL_NAMES.contains(&d.function.name.as_str()))
            .map(|d| &d.function)
            .collect();
        if let Ok(json_tools) = serde_json::to_string(&selected) {
            system_out.push_str(&json_tools);
        }
        if let Some(kit) = crate::skills::find_skill("kit").filter(|_| !builds) {
            system_out.push_str("\n\nPLAYBOOK kit\n");
            system_out.push_str(kit.instructions);
        }
        if let Some(packs) = crate::skills::find_skill("packs") {
            system_out.push_str("\n\nPLAYBOOK packs\n");
            system_out.push_str(packs.instructions);
        }
    }

    let mut user_out = String::with_capacity(1536);
    let (asker, answerer) = if plain.is_some() { ("User", "Assistant") } else { ("Learner", "Tutor") };

    let history_items: Vec<&ChatMessage> = history
        .iter()
        .filter(|m| match m.role.as_str() {
            "user" => !m.content.trim().is_empty(),
            "assistant" => !assistant_history_text(m).trim().is_empty(),
            _ => false,
        })
        .collect();

    if !history_items.is_empty() {
        user_out.push_str("\n\n## Conversation History\n");
        for msg in history_items {
            let role_label = if msg.role == "user" { asker } else { answerer };
            user_out.push_str(role_label);
            user_out.push_str(": ");
            if msg.role == "user" {
                user_out.push_str(msg.content.trim());
            } else {
                user_out.push_str(assistant_history_text(msg).trim());
            }
            user_out.push_str("\n\n");
        }
    }

    let user_msg = build_user_message(user_text, attachments);
    let mut user_body = match user_msg.content {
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
    let visual_names: Vec<&str> = attachments
        .iter()
        .filter(|att| !att.image_data_uris.is_empty())
        .map(|att| att.filename.as_str())
        .collect();
    if !visual_names.is_empty() {
        if !user_body.is_empty() {
            user_body.push_str("\n\n");
        }
        user_body.push_str(&format!(
            "[Visual attachment(s) provided directly: {} — inspect the actual image(s) for handwriting, diagrams, and equations rather than relying solely on OCR text.]",
            visual_names.join(", ")
        ));
    }

    user_out.push_str(&format!("\n\n## Current {asker} Message\n"));
    user_out.push_str(user_body.trim());
    if !tier2_tail.trim().is_empty() {
        user_out.push('\n');
        user_out.push_str(tier2_tail);
    }
    if plain.is_none() && outline.recent_explainers.len() > 12 {
        user_out.push_str("\n- Additional library items (for direct organize_library actions):\n");
        for item in outline.recent_explainers.iter().skip(12) {
            push_explainer_outline_line(&mut user_out, item);
        }
    }
    (system_out, user_out)
}

/// Executes a tutor turn through an external text-streaming generator (such as Kiosk-safe `agy`),
/// reusing Didactum's syllabus outline, learner profile, locale, streaming `TutorStreamEvent`s,
/// `<didactum_tool>` extraction + canonical syllabus snapping, and inference telemetry.
pub async fn run_external_turn<F, Fut>(
    req: TurnRequest,
    host: &dyn TutorHost,
    event_tx: &mpsc::UnboundedSender<TutorStreamEvent>,
    mut generate: F,
) -> Result<TurnOutput, TutorError>
where
    F: FnMut(String, Box<dyn FnMut(String) + Send>) -> Fut,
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
    mut generate: F,
) -> Result<TurnOutput, TutorError>
where
    F: FnMut(String, String, Box<dyn FnMut(String) + Send>) -> Fut,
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
/// reasoning into [`TurnOutput::reasoning`] alongside extracted `<didactum_tool>` artifacts.
pub async fn run_external_turn_with_callbacks<F, Fut>(
    req: TurnRequest,
    host: &dyn TutorHost,
    event_tx: &mpsc::UnboundedSender<TutorStreamEvent>,
    mut generate: F,
) -> Result<TurnOutput, TutorError>
where
    F: FnMut(String, String, Box<dyn FnMut(ExternalDelta) + Send>) -> Fut,
    Fut: std::future::Future<Output = Result<ExternalTurnResult, TutorError>>,
{
    run_external_turn_multimodal(
        req,
        host,
        event_tx,
        move |system_part, user_part, _images, on_event| generate(system_part, user_part, on_event),
    )
    .await
}

/// Existing app-localised step-failure message (`chat.stepFailed` across all 12 locales),
/// used only when even the text-only recovery pass errors or returns empty text (Ruling 37b).
fn localized_step_failed(locale: Locale) -> &'static str {
    match locale.code {
        "es" => "Ese paso no terminó.",
        "zh-Hans" => "这一步没有完成。",
        "hi" => "यह चरण पूरा नहीं हुआ।",
        "ar" => "لم تكتمل هذه الخطوة.",
        "fr" => "Cette étape a échoué.",
        "pt" => "Essa etapa não terminou.",
        "de" => "Dieser Schritt ist fehlgeschlagen.",
        "ja" => "この操作は完了しませんでした。",
        "ko" => "작업을 마치지 못했어요.",
        "ru" => "Этот шаг не выполнен.",
        "id" => "Langkah itu tidak selesai.",
        _ => "That step didn’t finish.",
    }
}

/// The whole reply when tools ran but left nothing to say, in the learner's language.
fn tools_only_note(locale: Locale) -> &'static str {
    match locale.code {
        "es" => "Listo. Pregúntame sobre cualquier parte.",
        "zh-Hans" => "完成了。其中任何部分都可以问我。",
        "hi" => "हो गया। इसके किसी भी हिस्से के बारे में मुझसे पूछें।",
        "ar" => "تم. اسألني عن أي جزء منه.",
        "fr" => "C’est fait. Posez-moi vos questions sur n’importe quelle partie.",
        "pt" => "Pronto. Pergunte-me sobre qualquer parte.",
        "de" => "Fertig. Frag mich zu jedem Teil davon.",
        "ja" => "できました。どの部分でも聞いてください。",
        "ko" => "완료했어요. 어느 부분이든 물어보세요.",
        "ru" => "Готово. Спросите меня о любой части.",
        "id" => "Selesai. Tanyakan bagian mana pun kepada saya.",
        _ => "Done. Ask me about any part of it.",
    }
}

fn emit_stage_refused_clear(
    event_tx: &mpsc::UnboundedSender<TutorStreamEvent>,
    conv_id: &str,
    stage_id: &str,
) {
    let _ = event_tx.send(TutorStreamEvent::StageOps {
        conversation_id: conv_id.to_string(),
        delta: serde_json::json!({
            "stageId": stage_id,
            "seq": 0,
            "ir": 1,
            "frame": "",
            "ops": [{ "op": "clear" }],
            "refused": true
        }),
        bet_gate: false,
    });
}

/// Take a board off the Stage because this turn builds the real thing. Unlike a refusal, the
/// words around it stay in chat.
fn emit_stage_dropped(
    event_tx: &mpsc::UnboundedSender<TutorStreamEvent>,
    conv_id: &str,
    stage_id: &str,
) {
    let _ = event_tx.send(TutorStreamEvent::StageOps {
        conversation_id: conv_id.to_string(),
        delta: serde_json::json!({
            "stageId": stage_id,
            "seq": 0,
            "ir": 1,
            "frame": "",
            "ops": [{ "op": "clear" }],
            "dropped": true
        }),
        bet_gate: false,
    });
}

struct TextOnlyRecoveryOutput {
    raw_text: String,
    reasoning: String,
    usage: Option<crate::client::StreamUsage>,
    timing: crate::client::StreamTiming,
}

/// Shared recovery helper for both `TutorEngine::run_turn` and `run_external_turn_multimodal`
/// when a `<stage>` board fails verification twice (Ruling 38a).
///
/// Runs a single text-only pass in the learner's language with no tools, records the board step
/// as taught ONLY when that pass yields non-empty text, falls back to `localized_step_failed`
/// when the pass errors or returns empty, and emits the replacement `TextDelta` only after the
/// pass completes so live chat never shows the refused attempts' text while the pass runs.
#[allow(clippy::too_many_arguments)]
async fn recover_after_refused_board<F, Fut>(
    host: &dyn TutorHost,
    event_tx: &mpsc::UnboundedSender<TutorStreamEvent>,
    conv_id: &str,
    locale: Locale,
    arc: &mut Option<LessonArc>,
    emit_live_text: bool,
    accumulated_reasoning: &mut String,
    turns_used: &mut usize,
    stage_id_tag: &str,
    run_pass: F,
) -> Result<String, TutorError>
where
    F: FnOnce(String) -> Fut,
    Fut: std::future::Future<Output = Result<TextOnlyRecoveryOutput, TutorError>>,
{
    let board_step_idx = arc
        .as_ref()
        .and_then(|a| a.next_unmade().filter(|&idx| a.steps[idx].kind == "board"));
    let next_step_note = board_step_idx
        .and_then(|idx| {
            arc.as_ref().and_then(|a| {
                a.steps
                    .iter()
                    .skip(idx + 1)
                    .find(|s| s.artifact_id.is_none() && s.done.is_none())
                    .map(|s| s.title.as_str())
            })
        })
        .or_else(|| {
            if board_step_idx.is_none() {
                arc.as_ref()
                    .and_then(|a| a.next_unmade().map(|idx| a.steps[idx].title.as_str()))
            } else {
                None
            }
        })
        .map(|t| format!(" After teaching the point, invite the learner to move on to \"{t}\"."))
        .unwrap_or_default();

    let instruction = format!(
        "[NO BOARD EXISTS — TEXT-ONLY REPLY REQUIRED]\n\
         Both <stage> board drafts failed verification and were removed from the screen. There is NO board on screen.\n\
         Write a concise, helpful reply in {} (matching the learner's language) that teaches the point directly in chat.\n\
         Emit NO <stage> block and NO <didactum_tool> block, and do NOT mention any board, canvas, stage, or verification error.{next_step_note}",
        locale.native
    );

    *turns_used += 1;
    let mut replacement: Option<String> = None;
    match run_pass(instruction).await {
        Ok(fb) => {
            host.record_inference(InferenceSample {
                usage: fb.usage,
                timing: fb.timing,
                finish_reason: Some("stop".to_string()),
                tool_calls: 0,
            });
            if !fb.reasoning.is_empty() {
                if !accumulated_reasoning.is_empty() {
                    accumulated_reasoning.push('\n');
                }
                accumulated_reasoning.push_str(&fb.reasoning);
            }
            let mut filter =
                ExternalActionFilter::with_stage_id(format!("stage-{conv_id}-{stage_id_tag}"))
                    .with_conversation(conv_id);
            filter.push_with_stage(&fb.raw_text, |_| {}, |_, _| {});
            let (vis, _, _) = filter.finish_with_stage(|_| {}, |_, _| {});
            let cleaned = strip_protocol_artifacts(vis.trim());
            if !cleaned.is_empty() {
                if let (Some(idx), Some(arc_ref)) = (board_step_idx, arc.as_mut()) {
                    if arc_ref.steps.get(idx).is_some_and(|s| s.kind == "board") {
                        arc_ref.steps[idx].done =
                            Some("board unavailable; taught in chat".to_string());
                        host.save_arc(arc_ref).await;
                    }
                }
                replacement = Some(cleaned);
            }
        }
        Err(TutorError::Cancelled) => {
            let _ = event_tx.send(TutorStreamEvent::Error {
                conversation_id: conv_id.to_string(),
                message: TutorError::Cancelled.to_string(),
            });
            return Err(TutorError::Cancelled);
        }
        Err(err) => {
            warn!(
                conversation_id = %conv_id,
                error = %err,
                "text-only recovery pass failed after double board refusal; falling back to localized failure message"
            );
        }
    }

    let final_text = replacement.unwrap_or_else(|| localized_step_failed(locale).to_string());
    if emit_live_text {
        let _ = event_tx.send(TutorStreamEvent::TextDelta {
            conversation_id: conv_id.to_string(),
            delta: final_text.clone(),
        });
    }
    Ok(final_text)
}

/// Executes a multimodal tutor turn through an external CLI provider, passing normalized visual
/// attachments ([`ExternalImage`]) alongside the system/user prompt parts so CLIs like `claude`
/// and `agy` can inspect photos, handwriting, diagrams, and scanned PDFs directly.
pub async fn run_external_turn_multimodal<F, Fut>(
    req: TurnRequest,
    host: &dyn TutorHost,
    event_tx: &mpsc::UnboundedSender<TutorStreamEvent>,
    mut generate: F,
) -> Result<TurnOutput, TutorError>
where
    F: FnMut(String, String, Vec<ExternalImage>, Box<dyn FnMut(ExternalDelta) + Send>) -> Fut,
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
    let plain = !protocol::product::has_mode("study");
    let style = host.chat_style();
    let system_prompt = if plain {
        plain_system_prompt(&style)
    } else {
        let mut prompt = build_system_prompt_for_turn_with_registry(
            &outline,
            req.active_explainer.as_ref(),
            profile.as_ref(),
            &req.user_text,
            &skills,
        );
        push_custom_instructions(&mut prompt, &style);
        prompt
    };
    let external_images = extract_external_images(&req.attachments);
    let active_explainer_read = match req.active_explainer.as_ref() {
        Some(active) => host.get_explainer(&active.id).await.ok(),
        None => None,
    };
    let active_prior_stage = prior_stage_from_read(active_explainer_read.as_ref());
    let guard_ctx = if plain {
        AnswerGuardContext::default()
    } else {
        AnswerGuardContext::extract(
            &req.user_text,
            &req.history,
            &req.attachments,
            ExplainerKeyContext {
                html: active_explainer_read.as_ref().map(|r| r.html.as_str()),
                flashcards: active_explainer_read
                    .as_ref()
                    .map(|r| r.detail.flashcards.as_slice())
                    .unwrap_or(&[]),
                active_misconceptions: &outline.active_misconceptions,
            },
        )
    };
    let mut arc = if plain { None } else { host.load_arc().await };
    if !req.user_text.trim().is_empty() {
        if let Some(arc_ref) = arc.as_mut() {
            if arc_ref.note_learner_message() {
                host.save_arc(arc_ref).await;
            }
        }
    }
    let mut turn_made = turn_state(&req);
    // The CLI is gone by the time its lesson is saved: there is no second attempt to ask for.
    turn_made.richness = Richness::Any;
    let recent_forms = extract_recent_forms(active_prior_stage.as_ref(), &req.history);
    let tier2_tail = build_tier2_context_tail(
        &outline,
        req.active_explainer.as_ref(),
        profile.as_ref(),
        &recent_forms,
        arc.as_ref(),
        &req.trail,
        open_origin(active_explainer_read.as_ref(), &conv_id),
    ) + &builds_block(host).await;
    let (system_part, mut user_part) = build_external_prompt_parts(
        &system_prompt,
        if plain { "" } else { &tier2_tail },
        &outline,
        &req.history,
        &req.user_text,
        &req.attachments,
        host.external_mcp_tools(),
        host.builds().is_some(),
        plain.then_some(&style),
    );
    if let Some(cue) = guard_ctx.turn_ladder_cue() {
        user_part.push_str("\n\n");
        user_part.push_str(&cue);
    }

    let stream_text_live = !guard_ctx.is_active();
    let mut all_tool_records = Vec::new();
    let mut updated_explainer_ids = Vec::new();
    let mut current_user_part = user_part;
    let mut accumulated_reasoning = String::new();
    let mut turns_used = 0usize;
    let mut board_failed_twice = false;

    let (ext_result, visible_text, external_actions, stage_capture) = {
        let mut attempt = 0usize;
        loop {
            turns_used += 1;
            let attempt_stage_id = if attempt == 0 {
                format!("stage-{conv_id}-ext")
            } else {
                format!("stage-{conv_id}-ext-r{attempt}")
            };
            let filter = std::sync::Arc::new(std::sync::Mutex::new(
                ExternalActionFilter::with_stage_id(attempt_stage_id)
                    .with_conversation(&conv_id)
                    .with_prior_stage(active_prior_stage.clone())
                    .pass_through(plain && style.producers.is_empty())
                    .without_stage(plain && !may_draw(&style.producers)),
            ));
            let filter_cb = std::sync::Arc::clone(&filter);
            let drafts = std::sync::Arc::new(std::sync::Mutex::new(crate::sketch::DraftTracker::new()));
            let drafts_cb = std::sync::Arc::clone(&drafts);
            let reasoning = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
            let reasoning_cb = std::sync::Arc::clone(&reasoning);
            let tx_cb = event_tx.clone();
            let conv_cb = conv_id.clone();
            let tx_stage_cb = event_tx.clone();
            let conv_stage_cb = conv_id.clone();

            let on_event: Box<dyn FnMut(ExternalDelta) + Send> = Box::new(move |ev: ExternalDelta| match ev {
                ExternalDelta::Text(chunk) => {
                    if let Ok(mut guard) = filter_cb.lock() {
                        guard.push_with_stage(
                            &chunk,
                            |visible| {
                                if stream_text_live {
                                    let _ = tx_cb.send(TutorStreamEvent::TextDelta {
                                        conversation_id: conv_cb.clone(),
                                        delta: visible,
                                    });
                                }
                            },
                            |stage_delta, bet_gate| {
                                emit_stage_delta(&tx_stage_cb, &conv_stage_cb, stage_delta, bet_gate);
                            },
                        );
                        for ev in guard.take_drafts() {
                            let _ = tx_cb.send(ev);
                        }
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
                ExternalDelta::Draft { key, tool, chunk } => {
                    if let Ok(mut guard) = drafts_cb.lock() {
                        if let Some(ev) = guard.push(
                            &conv_cb,
                            &format!("cl-{key}"),
                            tool.as_deref().unwrap_or(""),
                            0,
                            &chunk,
                        ) {
                            let _ = tx_cb.send(ev);
                        }
                    }
                }
            });

            let ext_res = match generate(
                system_part.clone(),
                current_user_part.clone(),
                external_images.clone(),
                on_event,
            )
            .await
            {
                Ok(res) => res,
                Err(err) => {
                    let taken = match filter.lock() {
                        Ok(mut guard) => std::mem::take(&mut *guard),
                        Err(poisoned) => std::mem::take(&mut *poisoned.into_inner()),
                    };
                    let capture = taken.finish_stage_on_interrupt(|stage_delta, bet_gate| {
                        emit_stage_delta(event_tx, &conv_id, stage_delta, bet_gate);
                    });
                    if let Some(cap) = capture {
                        if cap.truth_errors.is_empty() {
                            let _ = persist_stage_capture(
                                host,
                                event_tx,
                                &conv_id,
                                cap,
                                locale.code,
                                &mut arc,
                            )
                            .await;
                        }
                    }
                    if !matches!(err, TutorError::Cancelled) {
                        host.record_turn_fault(TurnFault::Stream { http_status: None }, attempt);
                    }
                    let _ = event_tx.send(TutorStreamEvent::Error {
                        conversation_id: conv_id,
                        message: err.to_string(),
                    });
                    return Err(err);
                }
            };

            let (vis, actions, stage_cap) = {
                let taken = match filter.lock() {
                    Ok(mut guard) => std::mem::take(&mut *guard),
                    Err(poisoned) => std::mem::take(&mut *poisoned.into_inner()),
                };
                let tx_flush = event_tx.clone();
                let conv_flush = conv_id.clone();
                let tx_stage_flush = event_tx.clone();
                let conv_stage_flush = conv_id.clone();
                taken.finish_with_stage(
                    |tail| {
                        if stream_text_live {
                            let _ = tx_flush.send(TutorStreamEvent::TextDelta {
                                conversation_id: conv_flush.clone(),
                                delta: tail,
                            });
                        }
                    },
                    |stage_delta, bet_gate| {
                        emit_stage_delta(&tx_stage_flush, &conv_stage_flush, stage_delta, bet_gate);
                    },
                )
            };

            let attempt_reasoning = match reasoning.lock() {
                Ok(mut guard) => std::mem::take(&mut *guard),
                Err(poisoned) => std::mem::take(&mut *poisoned.into_inner()),
            };
            if !attempt_reasoning.is_empty() {
                if !accumulated_reasoning.is_empty() {
                    accumulated_reasoning.push('\n');
                }
                accumulated_reasoning.push_str(&attempt_reasoning);
            }

            let makes_now = actions.iter().any(|ExternalAction::DidactumTool(raw)| {
                parse_external_didactum_tool(raw).is_ok_and(|(name, _)| name == TOOL_MAKE)
            });
            // A board refused twice keeps its own path below: its words go with it.
            let stage_cap = stage_cap.filter(|cap| {
                let drop = makes_now && (attempt == 0 || cap.truth_errors.is_empty());
                if drop {
                    emit_stage_dropped(event_tx, &conv_id, cap.session.stage_id());
                }
                !drop
            });

            if let Some(ref cap) = stage_cap {
                if !cap.truth_errors.is_empty() && attempt == 0 && !req.cancel.is_cancelled() {
                    emit_stage_refused_clear(event_tx, &conv_id, cap.session.stage_id());
                    let repair_errors = cap
                        .truth_errors
                        .iter()
                        .map(|f| f.message.as_str())
                        .collect::<Vec<_>>()
                        .join("\n");
                    warn!(
                        conversation_id = %conv_id,
                        errors = cap.truth_errors.len(),
                        "External <stage> block failed Class-B truth verification; retrying once with repair reason"
                    );
                    // Apply any `plan` tag from attempt 0 before retrying so the arc is kept even if the retry only emits the repaired step.
                    for (p_idx, action) in actions.iter().enumerate() {
                        let ExternalAction::DidactumTool(raw_block) = action;
                        if let Ok((name, args_val)) = parse_external_didactum_tool(raw_block) {
                            if name == TOOL_PLAN {
                                let tool_id = format!("ext-plan-{}", p_idx + 1);
                                let _ = event_tx.send(TutorStreamEvent::ToolStarted {
                                    conversation_id: conv_id.clone(),
                                    tool_id: tool_id.clone(),
                                    name: name.clone(),
                                    kind: None,
                                });
                                let outcome = execute_tool(
                                    &tool_id,
                                    &name,
                                    &args_val,
                                    host,
                                    locale,
                                    &req.attachments,
                                    &mut arc,
                                    &mut turn_made,
                                )
                                .await;
                                publish_tool_outcome(
                                    event_tx,
                                    &conv_id,
                                    &outcome,
                                    &mut all_tool_records,
                                    &mut updated_explainer_ids,
                                );
                            }
                        }
                    }
                    current_user_part = format!(
                        "{current_user_part}\n\n[Previous draft was NOT shown to the learner because its <stage> block failed verification]\n\
                         Your <stage> script failed Truth Kernel Class-B verification and was NOT shown to the learner:\n\
                         {repair_errors}\n\n\
                         Fix the cited line(s) and emit a corrected <stage> block, or make this step as another kind with <didactum_tool>. Do not refer to the dropped board."
                    );
                    attempt = 1;
                    continue;
                }
                if !cap.truth_errors.is_empty() {
                    emit_stage_refused_clear(event_tx, &conv_id, cap.session.stage_id());
                    board_failed_twice = true;
                }
            }

            break (ext_res, vis, actions, stage_cap);
        }
    };

    let mut emitted_stage_ops = false;

    let mut saved_stage: Option<(String, bool)> = None;
    let mut board_note = None;
    if let Some(capture) = stage_capture {
        if !capture.truth_errors.is_empty() {
            warn!(
                conversation_id = %conv_id,
                errors = capture.truth_errors.len(),
                "External <stage> block failed Class-B truth verification on retry; withholding persistence"
            );
        } else {
            emitted_stage_ops = true;
            board_note = Some(board_digest(&capture.session));
            saved_stage =
                persist_stage_capture(host, event_tx, &conv_id, capture, locale.code, &mut arc).await;
            updated_explainer_ids.extend(saved_stage.iter().map(|(id, _)| id.clone()));
        }
    }

    for (idx, action) in external_actions.iter().enumerate() {
        if req.cancel.is_cancelled() {
            let _ = event_tx.send(TutorStreamEvent::Error {
                conversation_id: conv_id,
                message: TutorError::Cancelled.to_string(),
            });
            return Err(TutorError::Cancelled);
        }

        let (tool_id, tool_name, parsed_args) = match action {
            ExternalAction::DidactumTool(raw_block) => {
                let tool_id = format!("ext-tool-{}", idx + 1);
                match parse_external_didactum_tool(raw_block) {
                    Ok((name, args)) => (tool_id, name, Ok(args)),
                    Err(err) => {
                        let fallback_name = if raw_block.contains("\"make\"") {
                            TOOL_MAKE.to_string()
                        } else {
                            "didactum_tool".to_string()
                        };
                        (tool_id, fallback_name, Err(err))
                    }
                }
            }
        };

        let kind = if tool_name == TOOL_MAKE {
            parsed_args
                .as_ref()
                .ok()
                .and_then(|v| v.get("kind").and_then(Value::as_str))
                .map(str::to_string)
        } else {
            None
        };
        let _ = event_tx.send(TutorStreamEvent::ToolStarted {
            conversation_id: conv_id.clone(),
            tool_id: tool_id.clone(),
            name: tool_name.clone(),
            kind,
        });

        let outcome = match parsed_args {
            Ok(args_val) if plain && !plain_may_call(&style, &tool_name, &args_val) => {
                tool_error_outcome(&tool_id, &tool_name, NOT_OFFERED)
            }
            Ok(args_val) => {
                execute_tool(
                    &tool_id,
                    &tool_name,
                    &args_val,
                    host,
                    locale,
                    &req.attachments,
                    &mut arc,
                    &mut turn_made,
                )
                .await
            }
            Err(parse_err) => {
                host.record_turn_fault(TurnFault::MalformedToolJson, 0);
                tool_error_outcome(&tool_id, &tool_name, &parse_err)
            }
        };

        if tool_name == TOOL_PLAN && outcome.record.ok {
            if let (Some((board_id, gated)), Some(arc_ref)) = (saved_stage.as_ref(), arc.as_mut()) {
                if let Some(step_idx) = arc_ref.next_unmade() {
                    if arc_ref.steps[step_idx].kind == "board" {
                        arc_ref.mark_made_with_passive(step_idx, board_id, !gated);
                        host.save_arc(arc_ref).await;
                    }
                }
            }
        }

        publish_tool_outcome(event_tx, &conv_id, &outcome, &mut all_tool_records, &mut updated_explainer_ids);
    }

    host.record_inference(InferenceSample {
        usage: ext_result.usage,
        timing: ext_result.timing,
        finish_reason: Some("stop".to_string()),
        tool_calls: all_tool_records.len(),
    });

    let mut content = visible_text.trim().to_string();
    // Both drafts were cleared from the screen, so their text goes from the reply too.
    let board_unavailable = board_failed_twice && saved_stage.is_none();
    if board_unavailable {
        content.clear();
    }
    if board_unavailable && turn_made.new_artifacts == 0 {
        // Stop pressed with nothing left to show is a stop, not an empty reply.
        if req.cancel.is_cancelled() {
            let _ = event_tx.send(TutorStreamEvent::Error {
                conversation_id: conv_id,
                message: TutorError::Cancelled.to_string(),
            });
            return Err(TutorError::Cancelled);
        }
        let sys_fb = system_part.clone();
        let usr_fb = current_user_part.clone();
        let imgs_fb = external_images.clone();
        content = recover_after_refused_board(
            host,
            event_tx,
            &conv_id,
            locale,
            &mut arc,
            stream_text_live,
            &mut accumulated_reasoning,
            &mut turns_used,
            "ext-textonly",
            |instruction| {
                let text_only_prompt = format!("{usr_fb}\n\n{instruction}");
                let raw_buf = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
                let raw_buf_cb = std::sync::Arc::clone(&raw_buf);
                let reasoning_buf = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
                let reasoning_buf_cb = std::sync::Arc::clone(&reasoning_buf);
                let on_fallback_event: Box<dyn FnMut(ExternalDelta) + Send> =
                    Box::new(move |ev: ExternalDelta| match ev {
                        ExternalDelta::Text(chunk) => {
                            if let Ok(mut guard) = raw_buf_cb.lock() {
                                guard.push_str(&chunk);
                            }
                        }
                        ExternalDelta::Thinking(chunk) => {
                            if !chunk.is_empty() {
                                if let Ok(mut guard) = reasoning_buf_cb.lock() {
                                    guard.push_str(&chunk);
                                }
                            }
                        }
                        ExternalDelta::Draft { .. } => {}
                    });
                async move {
                    let fb_res =
                        generate(sys_fb, text_only_prompt, imgs_fb, on_fallback_event).await?;
                    let raw_text = match raw_buf.lock() {
                        Ok(mut guard) => std::mem::take(&mut *guard),
                        Err(poisoned) => std::mem::take(&mut *poisoned.into_inner()),
                    };
                    let reasoning = match reasoning_buf.lock() {
                        Ok(mut guard) => std::mem::take(&mut *guard),
                        Err(poisoned) => std::mem::take(&mut *poisoned.into_inner()),
                    };
                    Ok(TextOnlyRecoveryOutput {
                        raw_text,
                        reasoning,
                        usage: fb_res.usage,
                        timing: fb_res.timing,
                    })
                }
            },
        )
        .await?;
    }
    if let Some(arc_ref) = arc.as_mut() {
        if arc_ref.mark_closed_if_finished() {
            host.save_arc(arc_ref).await;
        }
    }
    if content.is_empty() && !emitted_stage_ops && !all_tool_records.iter().any(is_queued_make) {
        if all_tool_records.is_empty() {
            host.record_turn_fault(TurnFault::Stream { http_status: None }, 0);
            let _ = event_tx.send(TutorStreamEvent::Error {
                conversation_id: conv_id,
                message: TutorError::EmptyReply.to_string(),
            });
            return Err(TutorError::EmptyReply);
        }
        content = tools_only_note(locale).to_string();
        if stream_text_live {
            let _ = event_tx.send(TutorStreamEvent::TextDelta {
                conversation_id: conv_id.clone(),
                delta: content.clone(),
            });
        }
    }

    let planned = all_tool_records.iter().any(|r| r.name == TOOL_PLAN && r.ok);
    if planned && !all_tool_records.iter().any(is_queued_make) && !req.cancel.is_cancelled() {
        ensure_plan_builds(host, event_tx, &conv_id, &mut arc, &mut turn_made, board_note.as_ref(), &mut all_tool_records).await;
    }

    let mut output = finalize_turn(
        Uuid::new_v4().to_string(),
        content,
        accumulated_reasoning,
        all_tool_records,
        turns_used,
        updated_explainer_ids,
    );
    apply_post_stream_guard(&guard_ctx, host, event_tx, &conv_id, &mut output);
    let _ = event_tx.send(TutorStreamEvent::Done {
        conversation_id: conv_id,
        message_id: output.message_id.clone(),
    });

    Ok(output)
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
                // `text<<call:name` also asks for that tool.
                let delta = match content.split_once("<<call:") {
                    Some((text, name)) => json!({"content": text, "tool_calls": [
                        {"index": 0, "id": "call_1", "type": "function", "function": {"name": name, "arguments": "{}"}}
                    ]}),
                    None => json!({"content": content}),
                };
                let event = json!({"choices":[{"delta": delta,"finish_reason": reason}]});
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
        run_as(script, |engine| engine).await
    }

    async fn run_as(
        script: Vec<(&'static str, &'static str)>,
        shape: fn(TutorEngine) -> TutorEngine,
    ) -> (TurnOutput, Vec<String>) {
        let (url, seen) = serve(script).await;
        let engine = shape(TutorEngine::new(InklingClient::new(InklingClientConfig::new(url, "", "m"))));
        let (tx, _rx) = mpsc::unbounded_channel();
        let out = engine
            .run_turn(
                TurnRequest {
                    conversation_id: "c".into(),
                    history: Vec::new(),
                    user_text: "explain".into(),
                    attachments: Vec::new(),
                    active_explainer: None,
                trail: Vec::new(),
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
    async fn plain_chat_sends_no_tutor_persona_tools_or_learner_context() {
        // Markup in the reply is the answer, whatever the tutor would have made of it.
        let reply = "42. <stage>\n<didactum_tool>{}</didactum_tool> <|im_end|>";
        let (out, bodies) = run_as(vec![(reply, "stop")], TutorEngine::plain_chat).await;
        assert_eq!(out.content, reply);
        let sent: Value = serde_json::from_str(&bodies[0]).unwrap();
        assert!(sent["tools"].as_array().is_none_or(Vec::is_empty), "{}", bodies[0]);
        for leak in ["tutor", "[LEARNER PROFILE]", "quiz", "lesson"] {
            assert!(!bodies[0].contains(leak), "{leak}: {}", bodies[0]);
        }
    }

    /// A chat outside study mode, set up by the person, whose host keeps what it makes.
    struct Maker {
        style: ChatStyle,
        made: std::sync::Mutex<Vec<String>>,
    }
    impl TutorHost for Maker {
        fn chat_style(&self) -> ChatStyle {
            self.style.clone()
        }
        fn save_stage_session(&self, req: SaveStageSessionRequest) -> BoxFuture<'_, Result<Option<ExplainerWriteResult>, TutorError>> {
            self.made.lock().unwrap().push(format!("stage {}", req.title));
            Box::pin(async { Ok(None) })
        }
        fn create_explainer(&self, req: CreateExplainerRequest) -> BoxFuture<'_, Result<ExplainerWriteResult, TutorError>> {
            self.made.lock().unwrap().push(req.title);
            unused()
        }
        fn list_library_outline(&self) -> BoxFuture<'_, Result<LibraryOutline, TutorError>> { Quiet.list_library_outline() }
        fn patch_explainer(&self, _: PatchExplainerRequest) -> BoxFuture<'_, Result<ExplainerWriteResult, TutorError>> { unused() }
        fn create_quiz(&self, _: CreateQuizRequest) -> BoxFuture<'_, Result<ExplainerWriteResult, TutorError>> { unused() }
        fn create_flashcards(&self, _: CreateFlashcardsRequest) -> BoxFuture<'_, Result<FlashcardsWriteResult, TutorError>> { unused() }
        fn organize_library(&self, _: OrganizeLibraryRequest) -> BoxFuture<'_, Result<OrganizeLibraryResult, TutorError>> { unused() }
        fn link_concepts(&self, _: LinkConceptsRequest) -> BoxFuture<'_, Result<LinkConceptsResult, TutorError>> { unused() }
        fn search_library(&self, _: SearchQuery) -> BoxFuture<'_, Result<Vec<SearchHit>, TutorError>> { unused() }
        fn get_explainer(&self, _: &str) -> BoxFuture<'_, Result<ExplainerReadResult, TutorError>> { unused() }
        fn log_mastery(&self, _: LogMasteryRequest) -> BoxFuture<'_, Result<LogMasteryResult, TutorError>> { unused() }
    }

    /// The model's reply to a plain chat with these producers on: what was sent and what was made.
    async fn plain_with(producers: &[&str], user_text: &str, reply: &str) -> (TurnOutput, Value, Vec<String>) {
        let reply: &'static str = Box::leak(reply.to_string().into_boxed_str());
        let (url, seen) = serve(vec![(reply, "stop")]).await;
        let engine = TutorEngine::new(InklingClient::new(InklingClientConfig::new(url, "", "m"))).plain_chat();
        let host = Maker {
            style: ChatStyle {
                custom_instructions: Some("  Answer in haiku.\r\n".into()),
                producers: producers.iter().map(|p| p.to_string()).collect(),
            },
            made: std::sync::Mutex::default(),
        };
        let (tx, _rx) = mpsc::unbounded_channel();
        let req = TurnRequest {
            conversation_id: "c".into(),
            history: Vec::new(),
            user_text: user_text.into(),
            attachments: Vec::new(),
            active_explainer: None,
            trail: Vec::new(),
            cancel: CancelToken::new(),
        };
        let out = engine.run_turn(req, &host, &tx).await.unwrap();
        let sent = serde_json::from_str(&seen.lock().unwrap()[0]).unwrap();
        (out, sent, host.made.into_inner().unwrap())
    }

    const DRAWN: &str = "Here it is.\n<stage>\nscene \"Request path\"\n@mermaid\nflowchart LR\n  A --> B\n@end\n</stage>";

    #[tokio::test]
    async fn producers_let_a_plain_chat_draw_and_make_without_the_tutor() {
        let all = ["diagrams", "slides", "cheatsheets", "notebooks", "stage"];
        let (out, sent, made) = plain_with(&all, "draw it", DRAWN).await;
        assert_eq!((out.content.trim(), made), ("Here it is.", vec!["stage Request path".to_string()]));
        let tools = sent["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 1);
        let kinds = &tools[0]["function"]["parameters"]["properties"]["kind"]["enum"];
        assert_eq!(*kinds, json!(["slideshow", "notebook", "cheatsheet"]));
        let text = sent.to_string();
        for leak in ["tutor", "HINT LADDER", "[LEARNER PROFILE]", "[LESSON ARC]", "log_mastery", "flashcards"] {
            assert!(!text.to_lowercase().contains(&leak.to_lowercase()), "{leak}: {text}");
        }

        // Off, the same reply is just text, and the prompt offers nothing.
        let (out, sent, made) = plain_with(&[], "draw it", DRAWN).await;
        assert_eq!((out.content.as_str(), made.len()), (DRAWN, 0));
        assert!(sent["tools"].as_array().is_none_or(Vec::is_empty) && !sent.to_string().contains("mermaid\\nflowchart LR\\n  App"));

        // Non-drawing producers (slides, notebooks) expose `make` without enabling `<stage>` interception.
        let (out, sent, made) = plain_with(&["slides", "notebooks"], "draw it", DRAWN).await;
        assert_eq!((out.content.as_str(), made.len()), (DRAWN, 0));
        let kinds = &sent["tools"][0]["function"]["parameters"]["properties"]["kind"]["enum"];
        assert_eq!(*kinds, json!(["slideshow", "notebook"]));
    }

    #[test]
    fn a_plain_chat_runs_only_the_kinds_that_are_on() {
        let style = ChatStyle { producers: vec!["slides".into()], ..ChatStyle::default() };
        assert!(plain_may_call(&style, TOOL_MAKE, &json!({ "kind": "slideshow" })));
        assert!(!plain_may_call(&style, TOOL_MAKE, &json!({ "kind": "notebook" })));
        assert!(!plain_may_call(&style, TOOL_MAKE, &json!({ "kind": "quiz" })));
        assert!(!plain_may_call(&style, TOOL_PLAN, &json!({})));
    }

    #[tokio::test]
    async fn custom_instructions_keep_the_system_prompt_the_same_bytes_every_turn() {
        let system = |sent: &Value| sent["messages"][0]["content"].as_str().unwrap().to_string();
        let (_, first, _) = plain_with(&["slides"], "one", "ok").await;
        let (_, second, _) = plain_with(&["slides"], "something else entirely", "ok").await;
        assert_eq!(system(&first), system(&second));
        assert!(system(&first).contains("\nAnswer in haiku.\n"), "{}", system(&first));
    }

    #[tokio::test]
    async fn a_reply_cut_at_the_token_limit_is_continued_once_then_flagged() {
        let (out, bodies) = run(vec![("Part one. ", "length"), ("Part two.", "stop")]).await;
        assert_eq!(out.content, "Part one. Part two.");
        assert_eq!(out.turns_used, 2);
        assert!(bodies[1].contains("Continue exactly where you stopped"), "{}", bodies[1]);
        assert!(bodies[0].contains("[LEARNER PROFILE]"), "profile reaches the Tier-2 user tail");
        let parsed: Value = serde_json::from_str(&bodies[0]).unwrap();
        let msgs = parsed["messages"].as_array().unwrap();
        assert_eq!(msgs[0]["role"], "system");
        assert_eq!(
            msgs[0]["content"].as_str().unwrap(),
            crate::prompt::DIDACTUM_STATIC_SYSTEM_PROMPT,
            "Tier-0 system message must stay strictly byte-identical without mutable learner state"
        );
        assert!(
            !msgs[0]["content"].as_str().unwrap().contains("\n[LEARNER PROFILE]\n"),
            "Tier-0 system message must not embed the mutable learner profile block"
        );
        let user_msg = msgs.iter().rfind(|m| m["role"] == "user").unwrap();
        assert!(
            user_msg["content"].as_str().unwrap().contains("[LEARNER PROFILE]"),
            "mutable learner profile must ride in Tier-2 user message tail"
        );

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
            &[],
            &mut None,
            &mut TurnMade::new(),
        )
        .await;
        let v: Value = serde_json::from_str(&ok.compact_json).unwrap();
        assert_eq!((v["ok"].clone(), v["profile"]["location"].clone()), (json!(true), json!("Dallas")));
        assert!(ok.record.ok && !ok.library_changed);

        let missing = execute_tool("t2", TOOL_SAVE_LEARNER_PROFILE, &json!({"who": "nurse"}), &Quiet, protocol::locale::DEFAULT_LOCALE, &[], &mut None, &mut TurnMade::new()).await;
        assert!(!missing.record.ok);
        assert!(missing.compact_json.contains("use_case"), "{}", missing.compact_json);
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
                trail: Vec::new(),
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
                trail: Vec::new(),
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
    async fn external_turn_draft_deltas_emit_drafting_progress() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let out = run_external_turn_with_callbacks(
            TurnRequest {
                conversation_id: "c-ext-draft".into(),
                history: Vec::new(),
                user_text: "Teach me about waves".into(),
                attachments: Vec::new(),
                active_explainer: None,
                trail: Vec::new(),
                cancel: CancelToken::new(),
            },
            &Quiet,
            &tx,
            |_sys, _user, mut emit| async move {
                emit(ExternalDelta::Draft {
                    key: "1".into(),
                    tool: Some("express".into()),
                    chunk: String::new(),
                });
                std::thread::sleep(std::time::Duration::from_millis(260));
                emit(ExternalDelta::Draft {
                    key: "1".into(),
                    tool: Some("express".into()),
                    chunk: r#"{"title":"Standing Waves","html":"<h1>Overview</h1>"}"#.into(),
                });
                emit(ExternalDelta::Text("Done.".into()));
                Ok(ExternalTurnResult::default())
            },
        )
        .await
        .expect("external turn succeeds");

        assert_eq!(out.content, "Done.");
        let mut drafts = Vec::new();
        while let Ok(ev) = rx.try_recv() {
            if let TutorStreamEvent::Drafting {
                draft_id,
                tool,
                title,
                outline,
                ..
            } = ev
            {
                drafts.push((draft_id, tool, title, outline));
            }
        }
        assert_eq!(
            drafts,
            vec![
                ("cl-1".to_string(), "express".to_string(), None, vec![]),
                (
                    "cl-1".to_string(),
                    "express".to_string(),
                    Some("Standing Waves".to_string()),
                    vec!["Overview".to_string()],
                ),
            ]
        );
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
        let listed = execute_tool("t1", TOOL_ORGANIZE_LIBRARY, &json!({"action": "list"}), &OrgHost, locale, &[], &mut None, &mut TurnMade::new()).await;
        assert_eq!(listed.record.summary, "Listed 1 subject and 1 item");
        assert!(!listed.library_changed);
        let listed_json: Value = serde_json::from_str(&listed.compact_json).unwrap();
        assert_eq!((listed_json["ok"].clone(), listed_json["action"].clone()), (json!(true), json!("list")));

        let reclass = execute_tool("t2", TOOL_ORGANIZE_LIBRARY, &json!({"action": "update_item", "explainer_id": "e1", "kind": "lesson"}), &OrgHost, locale, &[], &mut None, &mut TurnMade::new()).await;
        assert_eq!(reclass.record.summary, "Reclassified 'Stoichiometry' as lesson");
        assert!(reclass.library_changed);

        let deleted = execute_tool("t3", TOOL_ORGANIZE_LIBRARY, &json!({"action": "delete_item", "explainer_id": "e1"}), &OrgHost, locale, &[], &mut None, &mut TurnMade::new()).await;
        assert_eq!(deleted.record.summary, "Deleted 'Old Draft'");
        assert!(deleted.library_changed);

        let renamed_sub = execute_tool("t4", TOOL_ORGANIZE_LIBRARY, &json!({"action": "rename_subject", "subject": "Chem", "new_name": "Chemistry"}), &OrgHost, locale, &[], &mut None, &mut TurnMade::new()).await;
        assert_eq!(renamed_sub.record.summary, "Renamed subject 'Chem' -> 'Chemistry'");
        assert!(renamed_sub.library_changed);
    }

    #[test]
    fn external_tool_parser_recovers_flat_and_alias_envelopes_and_image_strip_keeps_non_empty_text() {
        let (name, args) = parse_external_didactum_tool(
            r#"{"name":"organize_library","action":"delete_item","explainer_id":"e42"}"#,
        )
        .expect("flat envelope must recover sibling args");
        assert_eq!(name, TOOL_ORGANIZE_LIBRARY);
        assert_eq!(args["action"], "delete_item");
        assert_eq!(args["explainer_id"], "e42");

        let (name2, args2) = parse_external_didactum_tool(
            r#"{"tool":"search_library","input":{"q":"fourier"}}"#,
        )
        .expect("input alias must parse");
        assert_eq!(name2, TOOL_SEARCH_LIBRARY);
        assert_eq!(args2["q"], "fourier");

        let mut msgs = vec![ChatCompletionMessage::user_multimodal(
            String::new(),
            &["data:image/png;base64,AAAA".to_string()],
        )];
        assert_eq!(strip_image_urls_from_messages(&mut msgs), 1);
        match &msgs[0].content {
            Some(MessageContent::Text(t)) => assert!(!t.trim().is_empty(), "must not become empty text"),
            other => panic!("expected Text after stripping images, got {other:?}"),
        }
    }

    #[test]
    fn protocol_artifact_filter_strips_sanitised_placeholder_across_chunk_boundaries() {
        let polluted = "[System: Empty message content sanitised to satisfy protocol]\n\n\
            [System: Empty message content sanitized to satisfy protocol]\n\
            Done — removed 2 items [1]. [System: custom note]";
        assert_eq!(
            strip_protocol_artifacts(polluted),
            "Done — removed 2 items [1]. [System: custom note]"
        );

        // Stream 3-char chunks to prove split tokens are suppressed without delaying normal text.
        let mut filter = ProtocolArtifactFilter::new();
        let mut streamed = String::new();
        let chars: Vec<char> = polluted.chars().collect();
        for chunk in chars.chunks(3) {
            let part: String = chunk.iter().collect();
            streamed.push_str(&filter.push(&part));
        }
        streamed.push_str(&filter.finish());
        assert_eq!(streamed, "Done — removed 2 items [1]. [System: custom note]");

        // Pure placeholder-only tool-call turn produces empty text.
        assert_eq!(
            strip_protocol_artifacts("[System: Empty message content sanitised to satisfy protocol]"),
            ""
        );
    }

    #[tokio::test]
    async fn malformed_lesson_json_is_repaired_and_a_hopeless_one_leaks_nothing_and_claims_nothing() {
        // Unescaped quotes (including inline kit JSON), a raw newline, LaTeX and a trailing comma.
        let sloppy = "{\"kind\":\"lesson\",\"title\":\"Null space\",\"html\":\"<p class=\"a\">$\\mathbf{x}$</p>\n<script type=\"application/json\">[{\"q\":\"Why?\",\"options\":[\"a\",\"b\"],\"answer\":0}]</script>\",}";
        let args = parse_call_arguments(TOOL_MAKE, sloppy).expect("repairable");
        assert_eq!(
            args["html"],
            "<p class=\"a\">$\\mathbf{x}$</p>\n<script type=\"application/json\">[{\"q\":\"Why?\",\"options\":[\"a\",\"b\"],\"answer\":0}]</script>"
        );
        assert!(parse_call_arguments(TOOL_MAKE, "{\"kind\":\"lesson\",\"title\":\"x\",\"html\":\"<p>cut").is_err());
        assert!(parse_call_arguments(TOOL_ORGANIZE_LIBRARY, "{\"action\":\"delete_item\",}").is_err());

        let (tx, _rx) = mpsc::unbounded_channel();
        let out = run_external_turn_with_callbacks(
            TurnRequest {
                conversation_id: "c".into(),
                history: Vec::new(),
                user_text: "build it".into(),
                attachments: Vec::new(),
                active_explainer: None,
                trail: Vec::new(),
                cancel: CancelToken::new(),
            },
            &Quiet,
            &tx,
            |_sys, _user, mut emit| async move {
                emit(ExternalDelta::Text(
                    "Built a new lab on the canvas. The null space solves Ax = 0.<didactum_tool>{\"name\":\"make\",\"arguments\":{\"kind\":\"lesson\",\"title\" oops</didactum_tool>".into(),
                ));
                Ok(ExternalTurnResult::default())
            },
        )
        .await
        .unwrap();
        assert_eq!(out.content, "The null space solves Ax = 0.");
        assert_eq!((out.tool_calls[0].ok, out.tool_calls[0].summary.as_str()), (false, "Not saved"));
    }

    #[test]
    fn extract_external_images_parses_valid_data_uris_and_numbers_multipage_pdfs() {
        let attachments = vec![
            ProcessedAttachment {
                filename: "IMG_1763.HEIC".into(),
                mime_type: "image/jpeg".into(),
                kind: AttachmentKind::Image,
                sha256: "abc".into(),
                byte_size: 128,
                extracted_text: Some("OCR text".into()),
                page_count: None,
                image_data_uris: vec!["data:image/jpeg;base64,aGVsbG8=".into()],
                normalized_bytes: None,
            },
            ProcessedAttachment {
                filename: "notes.pdf".into(),
                mime_type: "application/pdf".into(),
                kind: AttachmentKind::Pdf,
                sha256: "def".into(),
                byte_size: 256,
                extracted_text: None,
                page_count: Some(2),
                image_data_uris: vec![
                    "data:image/jpeg;base64,cGFnZTE=".into(),
                    "data:image/jpeg;base64,cGFnZTI=".into(),
                ],
                normalized_bytes: None,
            },
        ];
        let imgs = extract_external_images(&attachments);
        assert_eq!(imgs.len(), 3);
        assert_eq!(imgs[0].filename, "IMG_1763.HEIC");
        assert_eq!(imgs[0].media_type, "image/jpeg");
        assert_eq!(imgs[0].base64_data, "aGVsbG8=");
        assert_eq!(imgs[1].filename, "notes.pdf (page 1)");
        assert_eq!(imgs[2].filename, "notes.pdf (page 2)");
    }

    #[test]
    fn stage_truth_preflight_catches_broken_lies_molecules_equations_and_units() {
        // 1. Valid 2 = 1 divide-by-zero proof passes with zero errors.
        let valid_proof = "\
scene \"A proof that 2 = 1\"
write s1 \"$a = b$\"
write s2 \"$a^2 = ab$\" below s1
write s3 \"$a^2 - b^2 = ab - b^2$\" below s2
write s4 \"$(a+b)(a-b) = b(a-b)$\" below s3
write s5 \"$a + b = b$\" below s4
mark s5 lie why:\"Divides by a - b = 0.\"";
        assert!(
            verify_stage_truth(valid_proof).is_empty(),
            "valid 2 = 1 lie proof must pass: {:?}",
            verify_stage_truth(valid_proof)
        );

        // 2. Broken hunt_sqrt_lie (step 1 is ALREADY invalid, or marked lie isn't the real break).
        let broken_lie = "\
scene \"Broken sqrt proof\"
write s1 \"1 = 2\"
write s2 \"2 = 4\"
mark s2 lie why:\"bad\"";
        let lie_errs = verify_stage_truth(broken_lie);
        assert!(!lie_errs.is_empty(), "broken lie proof must be refuted");
        assert!(lie_errs[0].line >= 1);

        // 3. Caffeine missing-methyl SMILES vs formula C8H10N4O2 (`verify_formula_match`).
        let broken_mol = "scene \"Caffeine\"\nformula C8H10N4O2 CN1C=NC2=C1C(=O)N(C(=O)N2)C";
        let mol_errs = verify_stage_truth(broken_mol);
        assert!(!mol_errs.is_empty(), "mismatched caffeine SMILES must be refuted");
        assert_eq!(mol_errs[0].line, 2);

        // 4. Unbalanced chemical equation (`verify_equation_balance`).
        let broken_rxn = "scene \"Water\"\nchem H2 + O2 -> H2O";
        let rxn_errs = verify_stage_truth(broken_rxn);
        assert!(!rxn_errs.is_empty(), "unbalanced H2 + O2 -> H2O must be refuted");
        assert_eq!(rxn_errs[0].line, 2);

        // 5. Mismatched SI unit equation (`verify_equation_units`).
        let broken_unit = "scene \"Force\"\nunit 10 kg * 9.8 m/s = 98 N";
        let unit_errs = verify_stage_truth(broken_unit);
        assert!(!unit_errs.is_empty(), "kg*m/s != N must be refuted");
        assert_eq!(unit_errs[0].line, 2);
    }

    #[test]
    fn strip_stage_say_markers_preserves_plain_brackets_alongside_anchor_markers() {
        assert_eq!(
            strip_stage_say_markers("On [0, 1] the [slope]{s1} rises"),
            "On [0, 1] the slope rises"
        );
        assert_eq!(
            strip_stage_say_markers("[a [b]{x}] stays clean"),
            "[a b] stays clean"
        );
        assert_eq!(
            strip_stage_say_markers("Plain [interval] with no markers"),
            "Plain [interval] with no markers"
        );
    }

    #[test]
    fn a_held_lesson_block_reports_its_title_before_it_closes() {
        let mut filter = ExternalActionFilter::with_stage_id("stage-conv-ext")
            .with_conversation("conv-42");
        let mut visible = String::new();
        filter.push(
            r#"Starting now. <didactum_tool>{"name":"make","arguments":{"kind":"lesson","title":"Standing Waves","html":"<h1>Standing Waves</h1><h2>Nodes &amp; Antinodes</h2>"#,
            |s| visible.push_str(&s),
        );
        assert_eq!(visible, "Starting now. ");
        let drafts = filter.take_drafts();
        assert_eq!(drafts.len(), 1);
        match &drafts[0] {
            TutorStreamEvent::Drafting {
                conversation_id,
                draft_id,
                tool,
                kind,
                title,
                outline,
                items,
                ..
            } => {
                assert_eq!(conversation_id, "conv-42");
                assert_eq!(draft_id, "stage-conv-ext-d1");
                assert_eq!(tool, "make");
                assert_eq!(kind.as_deref(), Some("lesson"));
                assert_eq!(title.as_deref(), Some("Standing Waves"));
                assert_eq!(outline, &vec!["Nodes & Antinodes".to_string()]);
                assert_eq!(*items, 0);
            }
            other => panic!("expected Drafting event, got {other:?}"),
        }

        // Also verify <didactum_tool> quiz reports tool + kind + title + count before closing.
        let mut tool_filter = ExternalActionFilter::with_stage_id("stage-conv-ext")
            .with_conversation("conv-42");
        tool_filter.push(
            r#"<didactum_tool>{"name":"make","arguments":{"kind":"quiz","title":"Wave Quiz","questions":[{"q":"Q1"}]}"#,
            |_| {},
        );
        let tool_drafts = tool_filter.take_drafts();
        assert_eq!(tool_drafts.len(), 1);
        match &tool_drafts[0] {
            TutorStreamEvent::Drafting {
                tool,
                kind,
                title,
                items,
                outline,
                ..
            } => {
                assert_eq!(tool, "make");
                assert_eq!(kind.as_deref(), Some("quiz"));
                assert_eq!(title.as_deref(), Some("Wave Quiz"));
                assert_eq!(*items, 1);
                assert!(outline.is_empty());
            }
            other => panic!("expected Drafting event, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn external_protocol_note_names_six_mcp_tools_for_claude_and_keeps_agy_off() {
        struct McpAwareHost {
            mcp_tools: &'static [&'static str],
        }
        impl TutorHost for McpAwareHost {
            fn list_library_outline(&self) -> BoxFuture<'_, Result<LibraryOutline, TutorError>> {
                Box::pin(async { Ok(LibraryOutline::default()) })
            }
            fn search_library(
                &self,
                _: SearchQuery,
            ) -> BoxFuture<'_, Result<Vec<SearchHit>, TutorError>> {
                Box::pin(async { Ok(Vec::new()) })
            }
            fn get_explainer(
                &self,
                _: &str,
            ) -> BoxFuture<'_, Result<ExplainerReadResult, TutorError>> {
                Box::pin(async { Err(TutorError::Host("unused".into())) })
            }
            fn create_explainer(
                &self,
                _: CreateExplainerRequest,
            ) -> BoxFuture<'_, Result<ExplainerWriteResult, TutorError>> {
                Box::pin(async { Err(TutorError::Host("unused".into())) })
            }
            fn patch_explainer(
                &self,
                _: PatchExplainerRequest,
            ) -> BoxFuture<'_, Result<ExplainerWriteResult, TutorError>> {
                Box::pin(async { Err(TutorError::Host("unused".into())) })
            }
            fn create_quiz(
                &self,
                _: CreateQuizRequest,
            ) -> BoxFuture<'_, Result<ExplainerWriteResult, TutorError>> {
                Box::pin(async { Err(TutorError::Host("unused".into())) })
            }
            fn create_flashcards(
                &self,
                _: CreateFlashcardsRequest,
            ) -> BoxFuture<'_, Result<FlashcardsWriteResult, TutorError>> {
                Box::pin(async { Err(TutorError::Host("unused".into())) })
            }
            fn link_concepts(
                &self,
                _: LinkConceptsRequest,
            ) -> BoxFuture<'_, Result<LinkConceptsResult, TutorError>> {
                Box::pin(async { Err(TutorError::Host("unused".into())) })
            }
            fn log_mastery(
                &self,
                _: LogMasteryRequest,
            ) -> BoxFuture<'_, Result<LogMasteryResult, TutorError>> {
                Box::pin(async { Err(TutorError::Host("unused".into())) })
            }
            fn organize_library(
                &self,
                _: OrganizeLibraryRequest,
            ) -> BoxFuture<'_, Result<OrganizeLibraryResult, TutorError>> {
                Box::pin(async { Err(TutorError::Host("unused".into())) })
            }
            fn external_mcp_tools(&self) -> &'static [&'static str] {
                self.mcp_tools
            }
        }

        let make_req = || TurnRequest {
            conversation_id: "conv-proto".into(),
            history: Vec::new(),
            user_text: "hello".into(),
            attachments: Vec::new(),
            active_explainer: None,
            trail: Vec::new(),
            cancel: CancelToken::new(),
        };

        // Agy (no MCP tools): keeps "MCP tools are off".
        let agy_host = McpAwareHost { mcp_tools: &[] };
        let (tx, _rx) = mpsc::unbounded_channel();
        let captured_agy = Arc::new(Mutex::new(String::new()));
        let cap_a = Arc::clone(&captured_agy);
        let _ = run_external_turn_multimodal(
            make_req(),
            &agy_host,
            &tx,
            move |sys, _usr, _imgs, mut on_ev| {
                let cap_a = Arc::clone(&cap_a);
                async move {
                    *cap_a.lock().unwrap() = sys;
                    on_ev(ExternalDelta::Text("OK".into()));
                    Ok(ExternalTurnResult::default())
                }
            },
        )
        .await
        .expect("agy turn");
        let agy_sys = captured_agy.lock().unwrap().clone();
        assert!(
            agy_sys.contains("MCP tools are off"),
            "agy system prompt must still say MCP tools are off"
        );

        // Claude (6 in-app MCP tools): names all 6 and does NOT say "MCP tools are off".
        let claude_host = McpAwareHost {
            mcp_tools: &["find", "look", "read", "see", "show", "wait"],
        };
        let (tx2, _rx2) = mpsc::unbounded_channel();
        let captured_claude = Arc::new(Mutex::new(String::new()));
        let cap_c = Arc::clone(&captured_claude);
        let _ = run_external_turn_multimodal(
            make_req(),
            &claude_host,
            &tx2,
            move |sys, _usr, _imgs, mut on_ev| {
                let cap_c = Arc::clone(&cap_c);
                async move {
                    *cap_c.lock().unwrap() = sys;
                    on_ev(ExternalDelta::Text("OK".into()));
                    Ok(ExternalTurnResult::default())
                }
            },
        )
        .await
        .expect("claude turn");
        let claude_sys = captured_claude.lock().unwrap().clone();
        assert!(
            !claude_sys.contains("MCP tools are off"),
            "Claude system prompt must not say MCP tools are off"
        );
        for name in ["find", "look", "read", "see", "show", "wait"] {
            assert!(
                claude_sys.contains(name),
                "Claude system prompt must name live MCP tool `{name}`"
            );
        }
    }

    #[test]
    fn verify_stage_truth_allows_non_math_lie_boards_and_still_catches_math_lies() {
        let bio_board = r#"scene "Photosynthesis claims"
write s1 "Plants take in CO2 through stomata"
write s2 "Chlorophyll absorbs mainly green light" below s1
write s3 "Light reactions split water and release O2" below s2
mark s2 lie why:"Chlorophyll reflects green light and absorbs red and blue."
beat wait:lie"#;
        let bio_errs = verify_stage_truth(bio_board);
        assert!(
            bio_errs.is_empty(),
            "non-math biology lie board must stand, got errors: {bio_errs:?}"
        );

        let physics_put_board = r#"scene "Falling objects"
put c1 "A 10 kg bowling ball falls faster than a feather in vacuum"
put c2 "Air resistance slows the feather on Earth" below c1
mark c1 lie why:"In vacuum all objects accelerate at g."
beat wait:lie"#;
        let phys_errs = verify_stage_truth(physics_put_board);
        assert!(
            phys_errs.is_empty(),
            "non-math put lie board must stand, got errors: {phys_errs:?}"
        );

        let bad_math_board = r#"scene "Broken math lie"
write s1 "$2x = 10$"
write s2 "$x = 5$" below s1
mark s2 lie why:"Actually valid!""#;
        assert!(
            !verify_stage_truth(bad_math_board).is_empty(),
            "marking a valid math step as a lie must still be refuted"
        );

        let annotated_true_lie_board = r#"scene "Arithmetic"
write s1 "$3 \times 4 = 12$"
write s2 "$12 + 5 = 17$ (add five)" below s1
write s3 "$17 - 9 = 8$" below s2
mark s1 lie why:"valid"
beat wait:lie"#;
        assert!(
            !verify_stage_truth(annotated_true_lie_board).is_empty(),
            "true math step marked as lie must still be refuted when a sibling step carries annotations"
        );

        let single_math_beside_prose = r#"scene "Mixed"
write s1 "$3 \times 4 = 12$"
write s2 "Water boils at 100 degrees Celsius" below s1
mark s1 lie why:"valid"
beat wait:lie"#;
        assert!(
            !verify_stage_truth(single_math_beside_prose).is_empty(),
            "true math step marked as lie beside prose must still be refuted"
        );
    }

    #[tokio::test]
    async fn external_turn_retries_failed_board_once_and_recovers_on_double_failure() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        struct RecordingBoardHost {
            language: String,
            saved_boards: Mutex<Vec<String>>,
            saved_arc: Mutex<Option<crate::arc::Arc>>,
        }
        impl RecordingBoardHost {
            fn new() -> Self {
                Self::with_language("en")
            }
            fn with_language(lang: &str) -> Self {
                Self {
                    language: lang.to_string(),
                    saved_boards: Mutex::new(Vec::new()),
                    saved_arc: Mutex::new(None),
                }
            }
        }
        impl TutorHost for RecordingBoardHost {
            fn get_learner_profile(
                &self,
            ) -> BoxFuture<'_, Result<Option<protocol::types::LearnerProfile>, String>> {
                let profile = protocol::types::LearnerProfile {
                    language: self.language.clone(),
                    ..Default::default()
                };
                Box::pin(async move { Ok(Some(profile)) })
            }
            fn list_library_outline(&self) -> BoxFuture<'_, Result<LibraryOutline, TutorError>> {
                Box::pin(async { Ok(LibraryOutline::default()) })
            }
            fn search_library(
                &self,
                _: SearchQuery,
            ) -> BoxFuture<'_, Result<Vec<SearchHit>, TutorError>> {
                Box::pin(async { Ok(Vec::new()) })
            }
            fn get_explainer(
                &self,
                _: &str,
            ) -> BoxFuture<'_, Result<ExplainerReadResult, TutorError>> {
                Box::pin(async { Err(TutorError::Host("unused".into())) })
            }
            fn create_explainer(
                &self,
                req: CreateExplainerRequest,
            ) -> BoxFuture<'_, Result<ExplainerWriteResult, TutorError>> {
                Box::pin(async move {
                    Ok(ExplainerWriteResult {
                        explainer_id: "page-1".into(),
                        slug: "page-1".into(),
                        title: req.title,
                        version: 1,
                        subject_name: None,
                        topic_name: None,
                        rerouted: None,
                        rendered: None,
                    })
                })
            }
            fn patch_explainer(
                &self,
                _: PatchExplainerRequest,
            ) -> BoxFuture<'_, Result<ExplainerWriteResult, TutorError>> {
                Box::pin(async { Err(TutorError::Host("unused".into())) })
            }
            fn create_quiz(
                &self,
                _: CreateQuizRequest,
            ) -> BoxFuture<'_, Result<ExplainerWriteResult, TutorError>> {
                Box::pin(async { Err(TutorError::Host("unused".into())) })
            }
            fn create_flashcards(
                &self,
                _: CreateFlashcardsRequest,
            ) -> BoxFuture<'_, Result<FlashcardsWriteResult, TutorError>> {
                Box::pin(async { Err(TutorError::Host("unused".into())) })
            }
            fn link_concepts(
                &self,
                _: LinkConceptsRequest,
            ) -> BoxFuture<'_, Result<LinkConceptsResult, TutorError>> {
                Box::pin(async { Err(TutorError::Host("unused".into())) })
            }
            fn log_mastery(
                &self,
                _: LogMasteryRequest,
            ) -> BoxFuture<'_, Result<LogMasteryResult, TutorError>> {
                Box::pin(async { Err(TutorError::Host("unused".into())) })
            }
            fn organize_library(
                &self,
                _: OrganizeLibraryRequest,
            ) -> BoxFuture<'_, Result<OrganizeLibraryResult, TutorError>> {
                Box::pin(async { Err(TutorError::Host("unused".into())) })
            }
            fn save_stage_session(
                &self,
                req: SaveStageSessionRequest,
            ) -> BoxFuture<'_, Result<Option<ExplainerWriteResult>, TutorError>> {
                let id = format!("board-{}", self.saved_boards.lock().unwrap().len() + 1);
                let title = req.title.clone();
                self.saved_boards.lock().unwrap().push(req.title);
                Box::pin(async move {
                    Ok(Some(ExplainerWriteResult {
                        explainer_id: id.clone(),
                        slug: id,
                        title,
                        version: 1,
                        subject_name: None,
                        topic_name: None,
                        rerouted: None,
                        rendered: None,
                    }))
                })
            }
            fn load_arc(&self) -> BoxFuture<'_, Option<crate::arc::Arc>> {
                let arc = self.saved_arc.lock().unwrap().clone();
                Box::pin(async move { arc })
            }
            fn save_arc(&self, arc: &crate::arc::Arc) -> BoxFuture<'_, ()> {
                *self.saved_arc.lock().unwrap() = Some(arc.clone());
                Box::pin(async {})
            }
        }

        let plan_tag = r#"<didactum_tool>{"name":"plan","arguments":{"goal":"Divide by zero","steps":[{"purpose":"explore","kind":"board","title":"Spot the bad step"},{"purpose":"explain","kind":"notebook","title":"Why it fails"},{"purpose":"practise","kind":"quiz","title":"Quick check"}]}}</didactum_tool>"#;
        let broken_stage = "<stage>\nscene \"Bad math lie\"\nwrite s1 \"$2x = 10$\"\nwrite s2 \"$x = 5$\" below s1\nmark s2 lie why:\"Valid step\"\n</stage>\nTap the lie on the board.";
        let fixed_stage = "<stage>\nscene \"Proof 2 = 1\"\nwrite s1 \"$a = b$\"\nwrite s2 \"$a^2 = ab$\" below s1\nwrite s3 \"$a^2 - b^2 = ab - b^2$\" below s2\nwrite s4 \"$(a+b)(a-b) = b(a-b)$\" below s3\nwrite s5 \"$a + b = b$\" below s4\nmark s5 lie why:\"Divides by a - b = 0\"\n</stage>\nFind the illegal step on the board.";

        // Case 1: first attempt fails truth check, retry succeeds with corrected board.
        let host1 = RecordingBoardHost::new();
        let (tx1, mut rx1) = mpsc::unbounded_channel();
        let calls1 = Arc::new(AtomicUsize::new(0));
        let retry_prompts1 = Arc::new(Mutex::new(Vec::<String>::new()));
        let calls1_cb = Arc::clone(&calls1);
        let prompts1_cb = Arc::clone(&retry_prompts1);
        let req1 = TurnRequest {
            conversation_id: "conv-retry-ok".into(),
            history: Vec::new(),
            user_text: "teach me why you can't divide by zero".into(),
            attachments: Vec::new(),
            active_explainer: None,
            trail: Vec::new(),
            cancel: CancelToken::new(),
        };
        let out1 = run_external_turn_multimodal(
            req1,
            &host1,
            &tx1,
            move |_sys, usr, _imgs, mut on_ev| {
                let n = calls1_cb.fetch_add(1, Ordering::SeqCst);
                prompts1_cb.lock().unwrap().push(usr);
                let reply = if n == 0 {
                    format!("{plan_tag}\n{broken_stage}")
                } else {
                    fixed_stage.to_string()
                };
                async move {
                    on_ev(ExternalDelta::Text(reply));
                    Ok(ExternalTurnResult::default())
                }
            },
        )
        .await
        .expect("retry turn succeeds");
        assert_eq!(calls1.load(Ordering::SeqCst), 2, "must retry once when board fails verification");
        assert!(
            retry_prompts1.lock().unwrap()[1].contains("Truth Kernel"),
            "retry prompt must explain the board failure reason"
        );
        assert_eq!(host1.saved_boards.lock().unwrap().len(), 1, "repaired board must be persisted");
        assert!(out1.content.contains("Find the illegal step on the board."));
        let arc1 = host1.saved_arc.lock().unwrap().clone().expect("arc saved");
        assert!(arc1.steps[0].artifact_id.is_some(), "repaired board must mark step 1 made");
        let mut seen_stage_ids: Vec<String> = Vec::new();
        let mut saw_refused_clear = false;
        while let Ok(ev) = rx1.try_recv() {
            if let TutorStreamEvent::StageOps { delta, .. } = ev {
                if delta.get("refused").and_then(Value::as_bool) == Some(true) {
                    saw_refused_clear = true;
                }
                if let Some(sid) = delta.get("stageId").and_then(Value::as_str) {
                    if !seen_stage_ids.iter().any(|s| s == sid) {
                        seen_stage_ids.push(sid.to_string());
                    }
                }
            }
        }
        assert!(
            saw_refused_clear,
            "refused first attempt must emit a refused clear delta so its board leaves the screen"
        );
        assert!(
            seen_stage_ids.len() >= 2,
            "repaired retry must stream under a fresh stage_id so live <didactum-stage> does not dedup it, saw: {seen_stage_ids:?}"
        );

        // Case 2: both attempts fail board verification -> refused clear emitted, arc advances,
        // and one text-only pass on the same engine in the learner's language replaces the reply.
        let host2 = RecordingBoardHost::new();
        let (tx2, mut rx2) = mpsc::unbounded_channel();
        let calls2 = Arc::new(AtomicUsize::new(0));
        let prompts2 = Arc::new(Mutex::new(Vec::<String>::new()));
        let calls2_cb = Arc::clone(&calls2);
        let prompts2_cb = Arc::clone(&prompts2);
        let req2 = TurnRequest {
            conversation_id: "conv-retry-fail".into(),
            history: Vec::new(),
            user_text: "teach me why you can't divide by zero".into(),
            attachments: Vec::new(),
            active_explainer: None,
            trail: Vec::new(),
            cancel: CancelToken::new(),
        };
        let out2 = run_external_turn_multimodal(
            req2,
            &host2,
            &tx2,
            move |_sys, usr, _imgs, mut on_ev| {
                let n = calls2_cb.fetch_add(1, Ordering::SeqCst);
                prompts2_cb.lock().unwrap().push(usr);
                let reply = match n {
                    0 => format!("{plan_tag}\n{broken_stage}"),
                    1 => broken_stage.to_string(),
                    _ => "Dividing by zero breaks arithmetic because multiplying by zero erases every number. Ready for \"Why it fails\"?".to_string(),
                };
                async move {
                    on_ev(ExternalDelta::Text(reply));
                    Ok(ExternalTurnResult::default())
                }
            },
        )
        .await
        .expect("double-failed board turn recovers cleanly");
        assert_eq!(calls2.load(Ordering::SeqCst), 3, "must run attempt 0, retry 1, then text-only pass");
        assert!(host2.saved_boards.lock().unwrap().is_empty(), "broken board must not be persisted");
        assert!(
            prompts2.lock().unwrap()[2].contains("NO BOARD EXISTS"),
            "text-only pass must be told that no board exists"
        );
        assert!(
            !out2.content.to_ascii_lowercase().contains("board"),
            "chat must not point at a missing board, got: {}",
            out2.content
        );
        assert!(out2.content.contains("Dividing by zero breaks arithmetic"));
        let mut refused_clears2 = 0usize;
        while let Ok(ev) = rx2.try_recv() {
            if let TutorStreamEvent::StageOps { delta, .. } = ev {
                if delta.get("refused").and_then(Value::as_bool) == Some(true) {
                    refused_clears2 += 1;
                }
            }
        }
        assert!(refused_clears2 >= 2, "both refused attempts must clear the screen");
        let arc2 = host2.saved_arc.lock().unwrap().clone().expect("arc saved");
        assert_eq!(
            arc2.next_unmade(),
            Some(1),
            "arc must continue past the unbuildable board step"
        );

        // Case 3: non-English (Spanish, Japanese) and unlisted English phrasings on double failure
        // all get replaced by the text-only pass in the learner's language (no phrase lists).
        for (lang, native_name, trailing_chat, text_only_reply, forbidden) in [
            (
                "es",
                "Español",
                "Toca la mentira en el tablero.",
                "Dividir entre cero no tiene inverso único. Cuando quieras seguimos con «Why it fails».",
                "tablero",
            ),
            (
                "ja",
                "日本語",
                "ボードの間違いをタップしてください。",
                "ゼロで割ると元の数が決まらなくなります。準備ができたら次へ進みましょう。",
                "ボード",
            ),
            (
                "en",
                "English",
                "Which of these steps is wrong?",
                "Zero has no multiplicative inverse, so division by zero is undefined.",
                "which of these steps",
            ),
        ] {
            let host_l = RecordingBoardHost::with_language(lang);
            let (tx_l, _rx_l) = mpsc::unbounded_channel();
            let calls_l = Arc::new(AtomicUsize::new(0));
            let prompts_l = Arc::new(Mutex::new(Vec::<String>::new()));
            let calls_l_cb = Arc::clone(&calls_l);
            let prompts_l_cb = Arc::clone(&prompts_l);
            let bad_local = format!(
                "<stage>\nscene \"Bad math lie\"\nwrite s1 \"$2x = 10$\"\nwrite s2 \"$x = 5$\" below s1\nmark s2 lie why:\"Valid step\"\n</stage>\n{trailing_chat}"
            );
            let fb_reply = text_only_reply.to_string();
            let out_l = run_external_turn_multimodal(
                TurnRequest {
                    conversation_id: format!("conv-retry-fail-{lang}"),
                    history: Vec::new(),
                    user_text: "teach me".into(),
                    attachments: Vec::new(),
                    active_explainer: None,
                    trail: Vec::new(),
                    cancel: CancelToken::new(),
                },
                &host_l,
                &tx_l,
                move |_sys, usr, _imgs, mut on_ev| {
                    let n = calls_l_cb.fetch_add(1, Ordering::SeqCst);
                    prompts_l_cb.lock().unwrap().push(usr);
                    let reply = match n {
                        0 => format!("{plan_tag}\n{bad_local}"),
                        1 => bad_local.clone(),
                        _ => fb_reply.clone(),
                    };
                    async move {
                        on_ev(ExternalDelta::Text(reply));
                        Ok(ExternalTurnResult::default())
                    }
                },
            )
            .await
            .expect("localized double-failed turn recovers cleanly");
            assert_eq!(calls_l.load(Ordering::SeqCst), 3);
            assert!(
                prompts_l.lock().unwrap()[2].contains(native_name),
                "locale={lang}: text-only pass prompt must name learner language `{native_name}`"
            );
            assert!(
                !out_l.content.to_lowercase().contains(forbidden),
                "locale={lang}: dropped-board prompt leaked `{forbidden}` in: {}",
                out_l.content
            );
            assert_eq!(out_l.content, text_only_reply);
        }

        // Case 4 (Ruling 37b + 38a): if the text-only fallback pass also errors, reply is the app's
        // existing localised failure message (`chat.stepFailed`), never the original text, and the
        // arc step is NOT recorded as taught.
        for (lang, expected_msg) in [
            ("en", "That step didn’t finish."),
            ("es", "Ese paso no terminó."),
        ] {
            let host_err = RecordingBoardHost::with_language(lang);
            let seed_arc = LessonArc::from_plan(
                &json!({
                    "goal": "Spot invalid division",
                    "steps": [
                        { "purpose": "explore", "kind": "board", "title": "Division trap" },
                        { "purpose": "practise", "kind": "quiz", "title": "Quick check" }
                    ]
                }),
                None,
            )
            .unwrap();
            *host_err.saved_arc.lock().unwrap() = Some(seed_arc);
            let (tx_err, _rx_err) = mpsc::unbounded_channel();
            let calls_err = Arc::new(AtomicUsize::new(0));
            let calls_err_cb = Arc::clone(&calls_err);
            let bad_src = "<stage>\nscene \"Bad\"\nwrite s1 \"$2x = 10$\"\nwrite s2 \"$x = 5$\" below s1\nmark s2 lie why:\"Valid\"\n</stage>\nTap the board to find the lie.";
            let out_err = run_external_turn_multimodal(
                TurnRequest {
                    conversation_id: format!("conv-retry-err-{lang}"),
                    history: Vec::new(),
                    user_text: "teach me".into(),
                    attachments: Vec::new(),
                    active_explainer: None,
                    trail: Vec::new(),
                    cancel: CancelToken::new(),
                },
                &host_err,
                &tx_err,
                move |_sys, _usr, _imgs, mut on_ev| {
                    let n = calls_err_cb.fetch_add(1, Ordering::SeqCst);
                    let reply = bad_src.to_string();
                    async move {
                        if n < 2 {
                            on_ev(ExternalDelta::Text(reply));
                            Ok(ExternalTurnResult::default())
                        } else {
                            Err(TutorError::EmptyReply)
                        }
                    }
                },
            )
            .await
            .expect("error in text-only fallback still returns localized failure message");
            assert_eq!(calls_err.load(Ordering::SeqCst), 3);
            assert_eq!(out_err.content, expected_msg);
            assert!(!out_err.content.contains("Tap the board"));
            let saved_arc = host_err.saved_arc.lock().unwrap().clone().unwrap();
            assert_eq!(
                saved_arc.steps[0].done, None,
                "locale={lang}: failed text-only recovery must not mark the board step as taught"
            );
        }

        // Case 5: both boards refused but the retry also made a page. The refused text goes and the
        // localised note is all that is said, live and saved.
        let host_made = RecordingBoardHost::with_language("es");
        let (tx_made, mut rx_made) = mpsc::unbounded_channel();
        let calls_made = Arc::new(AtomicUsize::new(0));
        let out_made = run_external_turn_multimodal(
            TurnRequest {
                conversation_id: "conv-retry-made".into(),
                history: Vec::new(),
                user_text: "teach me".into(),
                attachments: Vec::new(),
                active_explainer: None,
                trail: Vec::new(),
                cancel: CancelToken::new(),
            },
            &host_made,
            &tx_made,
            move |_sys, _usr, _imgs, mut on_ev| {
                let page = r#"<didactum_tool>{"name":"make","arguments":{"kind":"explainer","title":"Division","html":"<h1>Division</h1><p>Why zero has no inverse.</p><svg></svg>"}}</didactum_tool>"#;
                let reply = match calls_made.fetch_add(1, Ordering::SeqCst) {
                    0 => broken_stage.to_string(),
                    _ => format!("{broken_stage}\n{page}"),
                };
                async move {
                    on_ev(ExternalDelta::Text(reply));
                    Ok(ExternalTurnResult::default())
                }
            },
        )
        .await
        .expect("double refusal with a new artifact");
        let mut live_made = String::new();
        while let Ok(ev) = rx_made.try_recv() {
            match ev {
                TutorStreamEvent::StageOps { delta, .. }
                    if delta.get("refused").and_then(Value::as_bool) == Some(true) =>
                {
                    live_made.clear();
                }
                TutorStreamEvent::TextDelta { delta, .. } => live_made.push_str(&delta),
                _ => {}
            }
        }
        assert!(out_made.tool_calls.iter().any(|tc| tc.ok), "{:?}", out_made.tool_calls);
        assert_eq!(out_made.content, "Listo. Pregúntame sobre cualquier parte.");
        assert_eq!(live_made, out_made.content);

        // Case 6: a sound board beside a `make` is taken down unsaved, and its words stay.
        let host_beside = RecordingBoardHost::new();
        let (tx_beside, mut rx_beside) = mpsc::unbounded_channel();
        let out_beside = run_external_turn_multimodal(
            TurnRequest {
                conversation_id: "conv-board-beside-make".into(),
                history: Vec::new(),
                user_text: "build me a lesson".into(),
                attachments: Vec::new(),
                active_explainer: None,
                trail: Vec::new(),
                cancel: CancelToken::new(),
            },
            &host_beside,
            &tx_beside,
            move |_sys, _usr, _imgs, mut on_ev| async move {
                on_ev(ExternalDelta::Text(
                    r#"<stage>
scene "Zero"
put z "Zero"
beat wait:guess
</stage>
What undoes times zero?
<didactum_tool>{"name":"make","arguments":{"kind":"explainer","title":"Division","html":"<h1>Division</h1><p>Why zero has no inverse.</p>"}}</didactum_tool>"#
                        .into(),
                ));
                Ok(ExternalTurnResult::default())
            },
        )
        .await
        .expect("board beside make");
        assert!(host_beside.saved_boards.lock().unwrap().is_empty());
        assert_eq!(out_beside.content, "What undoes times zero?");
        let last_stage = std::iter::from_fn(|| rx_beside.try_recv().ok())
            .filter_map(|ev| match ev {
                TutorStreamEvent::StageOps { delta, .. } => Some(delta),
                _ => None,
            })
            .last()
            .expect("the board had started to draw");
        assert_eq!(last_stage["dropped"], json!(true));
    }

    #[test]
    fn verify_stage_truth_decides_dollar_math_on_annotated_marked_line() {
        let src = "scene \"Arithmetic\"\nwrite s1 \"$3 * 4 = 12$\"\nwrite s2 \"$12 + 5 = 17$ (add five)\" below s1\nmark s2 lie why:\"valid\"\n";
        let findings = verify_stage_truth(src);
        assert!(
            !findings.is_empty(),
            "true $12 + 5 = 17$ with (add five) on marked line must be refuted by verify_stage_truth"
        );
    }

    #[tokio::test]
    async fn persist_stage_capture_keeps_all_beats_of_two_scene_board() {
        #[derive(Default)]
        struct CaptureHtmlHost {
            saved_html: Mutex<Option<String>>,
        }
        impl TutorHost for CaptureHtmlHost {
            fn list_library_outline(&self) -> BoxFuture<'_, Result<LibraryOutline, TutorError>> { unused() }
            fn create_explainer(&self, _: CreateExplainerRequest) -> BoxFuture<'_, Result<ExplainerWriteResult, TutorError>> { unused() }
            fn patch_explainer(&self, _: PatchExplainerRequest) -> BoxFuture<'_, Result<ExplainerWriteResult, TutorError>> { unused() }
            fn create_quiz(&self, _: CreateQuizRequest) -> BoxFuture<'_, Result<ExplainerWriteResult, TutorError>> { unused() }
            fn create_flashcards(&self, _: CreateFlashcardsRequest) -> BoxFuture<'_, Result<FlashcardsWriteResult, TutorError>> { unused() }
            fn organize_library(&self, _: OrganizeLibraryRequest) -> BoxFuture<'_, Result<OrganizeLibraryResult, TutorError>> { unused() }
            fn link_concepts(&self, _: LinkConceptsRequest) -> BoxFuture<'_, Result<LinkConceptsResult, TutorError>> { unused() }
            fn search_library(&self, _: SearchQuery) -> BoxFuture<'_, Result<Vec<SearchHit>, TutorError>> { unused() }
            fn get_explainer(&self, _: &str) -> BoxFuture<'_, Result<ExplainerReadResult, TutorError>> { unused() }
            fn log_mastery(&self, _: LogMasteryRequest) -> BoxFuture<'_, Result<LogMasteryResult, TutorError>> { unused() }
            fn save_stage_session(
                &self,
                req: SaveStageSessionRequest,
            ) -> BoxFuture<'_, Result<Option<ExplainerWriteResult>, TutorError>> {
                *self.saved_html.lock().unwrap() = Some(req.html);
                Box::pin(async {
                    Ok(Some(ExplainerWriteResult {
                        explainer_id: "board-two-scene".into(),
                        slug: "two-scene".into(),
                        title: req.title,
                        version: 1,
                        subject_name: None,
                        topic_name: None,
                        rerouted: None,
                        rendered: None,
                    }))
                })
            }
        }

        let mut filter = ExternalActionFilter::with_stage_id("stage-two-scene");
        let chunk = "<stage>\nscene \"Part 1\"\nput h \"Hydrogen\"\nbeat\nscene \"Part 2\"\nput na \"Sodium\"\nbeat\n</stage>";
        filter.push_with_stage(chunk, |_| {}, |_, _| {});
        let (_, _, capture) = filter.finish_with_stage(|_| {}, |_, _| {});
        let capture = capture.expect("two-scene stage must produce capture");
        let host = CaptureHtmlHost::default();
        let (tx, _rx) = mpsc::unbounded_channel();
        let mut arc = None;
        let saved = persist_stage_capture(&host, &tx, "conv-two", capture, "en", &mut arc).await;
        assert_eq!(saved, Some(("board-two-scene".to_string(), false)));
        let html = host.saved_html.lock().unwrap().clone().expect("html saved");
        assert!(html.contains("\"title\":\"Part 1\""), "saved page must retain scene 1");
        assert!(html.contains("\"title\":\"Part 2\""), "saved page must retain scene 2");
        assert!(html.contains("\"label\":\"Hydrogen\""), "saved page must retain scene 1 nodes");
        assert!(html.contains("\"label\":\"Sodium\""), "saved page must retain scene 2 nodes");
    }

    #[tokio::test]
    async fn run_turn_counts_board_as_made_step_when_stage_and_plan_arrive_together() {
        #[derive(Default)]
        struct BoardPlanHost {
            created_ids: Mutex<Vec<String>>,
            arc: Mutex<Option<LessonArc>>,
        }

        impl TutorHost for BoardPlanHost {
            fn list_library_outline(&self) -> BoxFuture<'_, Result<LibraryOutline, TutorError>> {
                Box::pin(async { Ok(LibraryOutline::default()) })
            }
            fn save_stage_session(
                &self,
                req: SaveStageSessionRequest,
            ) -> BoxFuture<'_, Result<Option<ExplainerWriteResult>, TutorError>> {
                let mut ids = self.created_ids.lock().unwrap();
                let id = format!("board-{}", ids.len() + 1);
                ids.push(id.clone());
                let title = req.title;
                Box::pin(async move {
                    Ok(Some(ExplainerWriteResult {
                        explainer_id: id,
                        slug: "wave-setup".into(),
                        title,
                        version: 1,
                        subject_name: None,
                        topic_name: None,
                        rerouted: None,
                        rendered: None,
                    }))
                })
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
            fn load_arc(&self) -> BoxFuture<'_, Option<LessonArc>> {
                let current = self.arc.lock().unwrap().clone();
                Box::pin(async move { current })
            }
            fn save_arc(&self, arc: &LessonArc) -> BoxFuture<'_, ()> {
                *self.arc.lock().unwrap() = Some(arc.clone());
                Box::pin(async {})
            }
        }

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            let plan_args = json!({
                "goal": "Understand wave speed",
                "steps": [
                    { "purpose": "explore", "kind": "board", "title": "Wave Setup" },
                    { "purpose": "check", "kind": "quiz", "title": "Wave Check" }
                ]
            })
            .to_string();
            let events = [
                json!({
                    "choices": [{
                        "delta": {
                            "content": "<stage>\nscene \"Wave Setup\"\nwrite s1 \"$v = f\\\\lambda$\"\n</stage>\n",
                            "tool_calls": [{
                                "index": 0,
                                "id": "call_plan_1",
                                "type": "function",
                                "function": {
                                    "name": TOOL_PLAN,
                                    "arguments": plan_args
                                }
                            }]
                        },
                        "finish_reason": "tool_calls"
                    }]
                }),
                json!({
                    "choices": [{
                        "delta": { "content": "Board is up." },
                        "finish_reason": "stop"
                    }]
                }),
            ];
            for event in events {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = [0u8; 8192];
                let _ = sock.read(&mut buf).await;
                let reply = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\ndata: {event}\n\ndata: [DONE]\n\n"
                );
                sock.write_all(reply.as_bytes()).await.unwrap();
            }
        });

        let host = BoardPlanHost::default();
        let engine = TutorEngine::new(InklingClient::new(InklingClientConfig::new(url, "", "m")));
        let (tx, _rx) = mpsc::unbounded_channel();
        let out = engine
            .run_turn(
                TurnRequest {
                    conversation_id: "c-stage-plan".into(),
                    history: Vec::new(),
                    user_text: "teach me wave speed".into(),
                    attachments: Vec::new(),
                    active_explainer: None,
                    trail: Vec::new(),
                    cancel: CancelToken::new(),
                },
                &host,
                &tx,
            )
            .await
            .unwrap();

        let created = host.created_ids.lock().unwrap().clone();
        assert_eq!(created, vec!["board-1".to_string()], "stage capture must save one board");
        assert!(out.tool_calls.iter().any(|tc| tc.name == TOOL_PLAN && tc.ok));
        let saved_arc = host.arc.lock().unwrap().clone().expect("plan must save an arc");
        assert_eq!(saved_arc.steps[0].kind, "board");
        assert_eq!(
            saved_arc.steps[0].artifact_id.as_deref(),
            Some("board-1"),
            "board saved in the same completion as `plan` must mark step 1 made"
        );
        assert_eq!(saved_arc.steps[1].artifact_id, None);
    }

    #[tokio::test]
    async fn run_turn_double_refused_board_clears_live_chat_and_recovers_without_tools() {
        struct BuiltinRecoveryHost {
            lang: String,
            arc: Mutex<Option<LessonArc>>,
        }
        impl BuiltinRecoveryHost {
            fn new(lang: &str) -> Self {
                let arc = LessonArc::from_plan(
                    &json!({
                        "goal": "Understand division by zero",
                        "steps": [
                            { "purpose": "explore", "kind": "board", "title": "Division trap" },
                            { "purpose": "practise", "kind": "quiz", "title": "Quick check" }
                        ]
                    }),
                    None,
                )
                .unwrap();
                Self {
                    lang: lang.to_string(),
                    arc: Mutex::new(Some(arc)),
                }
            }
        }
        impl TutorHost for BuiltinRecoveryHost {
            fn list_library_outline(&self) -> BoxFuture<'_, Result<LibraryOutline, TutorError>> {
                Box::pin(async { Ok(LibraryOutline::default()) })
            }
            fn get_learner_profile(&self) -> BoxFuture<'_, Result<Option<protocol::types::LearnerProfile>, String>> {
                let lang = self.lang.clone();
                Box::pin(async move {
                    Ok(Some(protocol::types::LearnerProfile {
                        language: lang,
                        ..Default::default()
                    }))
                })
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
            fn load_arc(&self) -> BoxFuture<'_, Option<LessonArc>> {
                let cur = self.arc.lock().unwrap().clone();
                Box::pin(async move { cur })
            }
            fn save_arc(&self, arc: &LessonArc) -> BoxFuture<'_, ()> {
                *self.arc.lock().unwrap() = Some(arc.clone());
                Box::pin(async {})
            }
        }

        // Case 1: two refused boards -> refused clear emitted for both, both attempts' text dropped,
        // 3rd pass runs with NO tools in the learner's language, and marks board step taught.
        let (url, seen) = serve(vec![
            (
                "<stage>\nscene \"Bad 1\"\nwrite s1 \"$2x = 10$\"\nwrite s2 \"$x = 5$\" below s1\nmark s2 lie why:\"Valid\"\n</stage>\nFirst refused board prompt.",
                "stop",
            ),
            (
                "<stage>\nscene \"Bad 2\"\nwrite s1 \"$3x = 9$\"\nwrite s2 \"$x = 3$\" below s1\nmark s2 lie why:\"Valid\"\n</stage>\nSecond refused board prompt.",
                "stop",
            ),
            (
                "Dividir entre cero no tiene un resultado único. Cuando quieras seguimos con Quick check.",
                "stop",
            ),
        ])
        .await;
        let host = BuiltinRecoveryHost::new("es");
        let engine = TutorEngine::new(InklingClient::new(InklingClientConfig::new(url, "", "m")));
        let (tx, mut rx) = mpsc::unbounded_channel();
        let out = engine
            .run_turn(
                TurnRequest {
                    conversation_id: "c-builtin-rec".into(),
                    history: Vec::new(),
                    user_text: "enséñame".into(),
                    attachments: Vec::new(),
                    active_explainer: None,
                    trail: Vec::new(),
                    cancel: CancelToken::new(),
                },
                &host,
                &tx,
            )
            .await
            .expect("built-in double-refused turn recovers via text-only pass");

        let mut refused_clears = 0usize;
        let mut live_text = String::new();
        while let Ok(ev) = rx.try_recv() {
            match ev {
                TutorStreamEvent::StageOps { delta, .. }
                    if delta.get("refused").and_then(Value::as_bool) == Some(true) =>
                {
                    refused_clears += 1;
                    live_text.clear();
                }
                TutorStreamEvent::TextDelta { delta, .. } => live_text.push_str(&delta),
                _ => {}
            }
        }
        assert_eq!(
            refused_clears, 2,
            "built-in engine must emit refused clear for both failed board attempts"
        );
        assert_eq!(
            out.content,
            "Dividir entre cero no tiene un resultado único. Cuando quieras seguimos con Quick check."
        );
        assert!(!out.content.contains("First refused"));
        assert!(!out.content.contains("Second refused"));
        assert_eq!(
            live_text, out.content,
            "live stream after refused clears must contain only the replacement text"
        );

        let bodies = seen.lock().unwrap().clone();
        assert_eq!(bodies.len(), 3);
        let third_req: Value = serde_json::from_str(&bodies[2]).unwrap();
        assert!(
            third_req.get("tools").is_none(),
            "text-only recovery pass must send no tools, got: {}",
            bodies[2]
        );
        assert!(
            bodies[2].contains("Español") && bodies[2].contains("NO BOARD EXISTS"),
            "text-only recovery pass must request learner language with no-board instruction"
        );
        let saved_arc = host.arc.lock().unwrap().clone().unwrap();
        assert_eq!(
            saved_arc.steps[0].done.as_deref(),
            Some("board unavailable; taught in chat")
        );

        // Case 2: text-only pass returns empty -> falls back to localized_step_failed and does NOT
        // record the board step as taught.
        let (url_empty, _) = serve(vec![
            (
                "<stage>\nscene \"Bad 1\"\nwrite s1 \"$2x = 10$\"\nwrite s2 \"$x = 5$\" below s1\nmark s2 lie why:\"Valid\"\n</stage>\nTap the board.",
                "stop",
            ),
            (
                "<stage>\nscene \"Bad 2\"\nwrite s1 \"$3x = 9$\"\nwrite s2 \"$x = 3$\" below s1\nmark s2 lie why:\"Valid\"\n</stage>\nTap the board again.",
                "stop",
            ),
            ("", "stop"),
        ])
        .await;
        let host_empty = BuiltinRecoveryHost::new("es");
        let engine_empty = TutorEngine::new(InklingClient::new(InklingClientConfig::new(
            url_empty, "", "m",
        )));
        let (tx2, mut rx2) = mpsc::unbounded_channel();
        let out_empty = engine_empty
            .run_turn(
                TurnRequest {
                    conversation_id: "c-builtin-empty".into(),
                    history: Vec::new(),
                    user_text: "enséñame".into(),
                    attachments: Vec::new(),
                    active_explainer: None,
                    trail: Vec::new(),
                    cancel: CancelToken::new(),
                },
                &host_empty,
                &tx2,
            )
            .await
            .expect("empty recovery pass falls back cleanly");
        let mut live_text2 = String::new();
        while let Ok(ev) = rx2.try_recv() {
            match ev {
                TutorStreamEvent::StageOps { delta, .. }
                    if delta.get("refused").and_then(Value::as_bool) == Some(true) =>
                {
                    live_text2.clear();
                }
                TutorStreamEvent::TextDelta { delta, .. } => live_text2.push_str(&delta),
                _ => {}
            }
        }
        assert_eq!(out_empty.content, "Ese paso no terminó.");
        assert_eq!(live_text2, "Ese paso no terminó.");
        let saved_arc2 = host_empty.arc.lock().unwrap().clone().unwrap();
        assert_eq!(
            saved_arc2.steps[0].done, None,
            "failed/empty recovery pass must NOT record the board step as taught"
        );

        // Case 3: refused beside a tool call, twice. The tools run, the model is asked again, and
        // the live chat keeps matching the saved reply.
        let (url_tool, seen_tool) = serve(vec![
            ("Primero busco.<<call:search_library", "tool_calls"),
            (
                "<stage>\nwrite s1 \"$2x = 10$\"\nwrite s2 \"$x = 5$\" below s1\nmark s2 lie why:\"Valid\"\n</stage>\nFirst refused.<<call:search_library",
                "tool_calls",
            ),
            (
                "<stage>\nwrite s1 \"$3x = 9$\"\nwrite s2 \"$x = 3$\" below s1\nmark s2 lie why:\"Valid\"\n</stage>\nSecond refused.<<call:search_library",
                "tool_calls",
            ),
            ("Cero no tiene inverso.", "stop"),
        ])
        .await;
        let engine_tool = TutorEngine::new(InklingClient::new(InklingClientConfig::new(url_tool, "", "m")));
        let (tx3, mut rx3) = mpsc::unbounded_channel();
        let out_tool = engine_tool
            .run_turn(
                TurnRequest {
                    conversation_id: "c-builtin-tool".into(),
                    history: Vec::new(),
                    user_text: "enséñame".into(),
                    attachments: Vec::new(),
                    active_explainer: None,
                    trail: Vec::new(),
                    cancel: CancelToken::new(),
                },
                &BuiltinRecoveryHost::new("es"),
                &tx3,
            )
            .await
            .expect("refused board beside a tool call is repaired or dropped");
        let mut live_text3 = String::new();
        while let Ok(ev) = rx3.try_recv() {
            match ev {
                TutorStreamEvent::StageOps { delta, .. }
                    if delta.get("refused").and_then(Value::as_bool) == Some(true) =>
                {
                    live_text3.clear();
                }
                TutorStreamEvent::TextDelta { delta, .. } => live_text3.push_str(&delta),
                _ => {}
            }
        }
        assert_eq!(out_tool.content, "Primero busco.\n\nCero no tiene inverso.");
        assert_eq!(live_text3, out_tool.content);
        let bodies = seen_tool.lock().unwrap().clone();
        assert!(bodies[2].contains("Fix the cited line"), "first refusal asks for a repair");
        assert!(bodies[3].contains("No board is on screen"), "second refusal gives up the board");
    }

    #[tokio::test]
    async fn persist_stage_capture_completes_preceding_passive_step_before_marking_board_made() {
        #[derive(Default)]
        struct PassiveBoardHost {
            saved_arc: Mutex<Option<LessonArc>>,
        }
        impl TutorHost for PassiveBoardHost {
            fn list_library_outline(&self) -> BoxFuture<'_, Result<LibraryOutline, TutorError>> { unused() }
            fn create_explainer(&self, _: CreateExplainerRequest) -> BoxFuture<'_, Result<ExplainerWriteResult, TutorError>> { unused() }
            fn patch_explainer(&self, _: PatchExplainerRequest) -> BoxFuture<'_, Result<ExplainerWriteResult, TutorError>> { unused() }
            fn create_quiz(&self, _: CreateQuizRequest) -> BoxFuture<'_, Result<ExplainerWriteResult, TutorError>> { unused() }
            fn create_flashcards(&self, _: CreateFlashcardsRequest) -> BoxFuture<'_, Result<FlashcardsWriteResult, TutorError>> { unused() }
            fn organize_library(&self, _: OrganizeLibraryRequest) -> BoxFuture<'_, Result<OrganizeLibraryResult, TutorError>> { unused() }
            fn link_concepts(&self, _: LinkConceptsRequest) -> BoxFuture<'_, Result<LinkConceptsResult, TutorError>> { unused() }
            fn search_library(&self, _: SearchQuery) -> BoxFuture<'_, Result<Vec<SearchHit>, TutorError>> { unused() }
            fn get_explainer(&self, _: &str) -> BoxFuture<'_, Result<ExplainerReadResult, TutorError>> { unused() }
            fn log_mastery(&self, _: LogMasteryRequest) -> BoxFuture<'_, Result<LogMasteryResult, TutorError>> { unused() }
            fn save_arc(&self, arc: &LessonArc) -> BoxFuture<'_, ()> {
                *self.saved_arc.lock().unwrap() = Some(arc.clone());
                Box::pin(async {})
            }
            fn save_stage_session(
                &self,
                req: SaveStageSessionRequest,
            ) -> BoxFuture<'_, Result<Option<ExplainerWriteResult>, TutorError>> {
                let title = req.title;
                Box::pin(async move {
                    Ok(Some(ExplainerWriteResult {
                        explainer_id: "board-step-2".into(),
                        slug: "group-patterns".into(),
                        title,
                        version: 1,
                        subject_name: None,
                        topic_name: None,
                        rerouted: None,
                        rendered: None,
                    }))
                })
            }
        }

        let mut arc = LessonArc::from_plan(
            &json!({
                "goal": "Periodic table trends",
                "steps": [
                    { "purpose": "keep", "kind": "cheatsheet", "title": "First 20 elements" },
                    { "purpose": "explore", "kind": "board", "title": "Group patterns" }
                ]
            }),
            None,
        )
        .unwrap();
        arc.mark_made(0, "cs-1");
        assert!(arc.note_learner_message());

        let mut filter = ExternalActionFilter::with_stage_id("stage-after-passive");
        filter.push_with_stage("<stage>\nscene \"Group patterns\"\nput li \"Lithium\"\n</stage>", |_| {}, |_, _| {});
        let (_, _, capture) = filter.finish_with_stage(|_| {}, |_, _| {});
        let capture = capture.expect("stage capture");

        let host = PassiveBoardHost::default();
        let (tx, _rx) = mpsc::unbounded_channel();
        let mut arc_opt = Some(arc);
        let saved_id = persist_stage_capture(&host, &tx, "conv-passive-board", capture, "en", &mut arc_opt).await;
        assert_eq!(saved_id, Some(("board-step-2".to_string(), false)));

        let persisted = host.saved_arc.lock().unwrap().clone().expect("arc saved");
        assert_eq!(
            persisted.steps[0].done.as_deref(),
            Some("learner moved on"),
            "preceding passive step must be completed when the following board is persisted"
        );
        assert_eq!(persisted.steps[1].artifact_id.as_deref(), Some("board-step-2"));

        // A plain last board is finished by the next message; a gated one waits for the learner.
        for (stage, waits) in [
            ("<stage>\nput li \"Lithium\"\n</stage>", false),
            ("<stage>\nput li \"Lithium\"\nbeat wait:bet\n</stage>", true),
        ] {
            let plan = json!({ "goal": "Trends", "steps": [
                { "purpose": "explore", "kind": "cheatsheet", "title": "Elements" },
                { "purpose": "check", "kind": "board", "title": "Guess the next one" }
            ] });
            let mut arc = LessonArc::from_plan(&plan, None).unwrap();
            arc.mark_made(0, "cs-1");
            arc.complete_passive_step(0);
            let mut filter = ExternalActionFilter::with_stage_id("stage-last");
            filter.push_with_stage(stage, |_| {}, |_, _| {});
            let (_, _, capture) = filter.finish_with_stage(|_| {}, |_, _| {});
            let mut arc_opt = Some(arc);
            persist_stage_capture(&host, &tx, "conv-last", capture.unwrap(), "en", &mut arc_opt).await;
            let mut arc = arc_opt.unwrap();
            arc.note_learner_message();
            assert_eq!(arc.is_finished(), !waits, "{stage}");
            assert_eq!(arc.mark_board_done("gate passed"), waits, "{stage}");
            assert!(arc.is_finished(), "{stage}");
        }
    }

    #[test]
    fn without_stage_routes_tool_calls_while_passing_stage_as_text() {
        let mut filter = ExternalActionFilter::with_stage_id("stage-plain-doc")
            .without_stage(true);
        let input = r#"Here is <stage>raw board</stage> and <didactum_tool>{"name":"make","arguments":{"kind":"slides","title":"Deck"}}</didactum_tool> done."#;
        let mut streamed = String::new();
        let mut stage_events = 0usize;
        filter.push_with_stage(input, |s| streamed.push_str(&s), |_, _| stage_events += 1);
        let (visible, actions, capture) = filter.finish_with_stage(|s| streamed.push_str(&s), |_, _| stage_events += 1);
        assert!(visible.contains("<stage>raw board</stage>"), "stage must pass through verbatim: {visible}");
        assert!(!visible.contains("<didactum_tool>"), "tool tag must be intercepted: {visible}");
        assert_eq!(stage_events, 0);
        assert!(capture.is_none());
        assert_eq!(actions.len(), 1);
        match &actions[0] {
            ExternalAction::DidactumTool(raw) => assert!(raw.contains(r#""name":"make""#), "unexpected payload: {raw}"),
        }
    }
}
